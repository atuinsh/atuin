#![cfg(all(unix, feature = "ai"))]
//! Integration tests for daemon-native Atuin Interrupt:
//! - Full gRPC over Unix socket round-trips (`IngestEvent`, `Drain`, `Control`, `Prepare`, `RecordVerdict`)
//! - Real in-process `DaemonRetriever` over SQLite `AiSessionDatabase` + `HistoryDatabase`
//! - Subprocess judge isolation (recursion guard `ATUIN_INTERRUPT_EVALUATOR=1`, Codex `--disable hooks`,
//!   and timeout isolation so a hung judge never blocks daemon RPCs).

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use atuin_client::ai_session::{
    AiSessionDatabase, HarnessKind, HarnessSession, Message, NativeSessionId, SourceId,
};
use atuin_client::database::Sqlite as HistoryDatabase;
use atuin_client::history::History;
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::settings::Settings;
use atuin_common::harnesstools::session::{Content, Role};
use atuin_common::utils::uuid_v7;
use atuin_daemon::Daemon;
use atuin_daemon::client::InterruptClient;
use atuin_daemon::grpc::InterruptService;
use atuin_daemon::grpc::ai::interrupt::pb::interrupt_server::InterruptServer;
use atuin_daemon::grpc::ai::interrupt::pb::{
    ControlAction, DeliveryKind, EventKind, IngestEventRequest, PrepareRequest, TriggerKind,
    VerdictRequest,
};
use atuin_daemon::grpc::request::RequestSpanLayer;
use atuin_daemon::interrupt::InterruptEngine;
use atuin_daemon::interrupt::context::RecentContext;
use atuin_daemon::interrupt::evaluator::{CandidateBundle, CandidateThread, InspectTool};
use atuin_daemon::interrupt::judge::{
    BackendKind, CliJudgeBackend, CliJudgeConfig, JudgeBackend, JudgeResult,
};
use atuin_daemon::interrupt::retrieve::{
    CandidateRetriever, DaemonRetriever, RetrievalOutcome, RetrieverStatus,
};
use atuin_daemon::interrupt::state::{EngineConfig, HarnessName};
use atuin_daemon::server::STRICT_VERSION_LAYER;
use atuin_daemon::service::address::DaemonAddress;
use atuin_domain::record::CmdOrigin;
use atuin_kv::database::Database as KvDatabase;
use atuin_scripts::database::Database as ScriptsDatabase;
use eyre::Result;
use jiff::Timestamp;
use parking_lot::Mutex;
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::sync::oneshot;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::transport::Server;

struct StaticRetriever {
    outcome: Mutex<RetrievalOutcome>,
}

impl StaticRetriever {
    fn new(outcome: RetrievalOutcome) -> Arc<Self> {
        Arc::new(Self {
            outcome: Mutex::new(outcome),
        })
    }
}

impl CandidateRetriever for StaticRetriever {
    fn retrieve<'a>(
        &'a self,
        _context: &'a RecentContext,
        _session_id: Option<&'a str>,
        _harness: HarnessName,
        _seen_thread_ids: &'a HashSet<String>,
    ) -> Pin<Box<dyn Future<Output = RetrievalOutcome> + Send + 'a>> {
        Box::pin(async move { self.outcome.lock().clone() })
    }

    fn status(&self) -> Pin<Box<dyn Future<Output = RetrieverStatus> + Send + '_>> {
        Box::pin(async move {
            RetrieverStatus {
                mode: "local".to_owned(),
                org_slugs: vec!["atuin".to_owned()],
            }
        })
    }
}

struct ScriptedJudge {
    reply: Mutex<String>,
    calls: AtomicUsize,
}

impl ScriptedJudge {
    fn new(reply: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            reply: Mutex::new(reply.into()),
            calls: AtomicUsize::new(0),
        })
    }
}

impl JudgeBackend for ScriptedJudge {
    fn name(&self) -> &'static str {
        "scripted"
    }

    fn judge<'a>(
        &'a self,
        _prompt: &'a str,
        _harness: HarnessName,
    ) -> Pin<Box<dyn Future<Output = Result<JudgeResult>> + Send + 'a>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(JudgeResult {
                text: self.reply.lock().clone(),
                input_tokens: 250,
                output_tokens: 24,
                latency_ms: 4,
                ..JudgeResult::default()
            })
        })
    }
}

async fn spawn_interrupt_server(
    engine: Arc<InterruptEngine>,
) -> (TempDir, InterruptClient, oneshot::Sender<()>) {
    let tmp = tempfile::tempdir().unwrap();
    let sock_path = tmp.path().join("interrupt-test.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let incoming = UnixListenerStream::new(listener);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let svc = InterruptServer::new(InterruptService::new(engine));
    tokio::spawn(async move {
        let _ = Server::builder()
            .layer(STRICT_VERSION_LAYER)
            .layer(RequestSpanLayer)
            .add_service(svc)
            .serve_with_incoming_shutdown(incoming, async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let client = InterruptClient::new(DaemonAddress::from(sock_path)).await.unwrap();
    (tmp, client, shutdown_tx)
}

fn candidate_outcome(thread_id: &str) -> RetrievalOutcome {
    RetrievalOutcome {
        bundle: CandidateBundle {
            queries: vec!["wal_checkpoint".to_owned()],
            threads: vec![CandidateThread {
                thread_id: thread_id.to_owned(),
                native_session_id: Some(format!("native-{thread_id}")),
                matched_session_id: None,
                parent_session_id: None,
                harness: "claude-code".to_owned(),
                timestamp: "2026-10-05T10:00:00Z".to_owned(),
                title: Some("Fix SQLITE_BUSY on wal_checkpoint".to_owned()),
                author: Some("ellie".to_owned()),
                org_slug: Some("atuin".to_owned()),
                cwd: Some("/repo".to_owned()),
                snippet: "Use busy_timeout(5000ms) before wal_checkpoint".to_owned(),
                tail_excerpt: Some("[assistant] Resolved by setting busy_timeout".to_owned()),
                inspect_tool: Some(InspectTool::GetThread),
            }],
            history: vec![],
        },
        used_octavo_tools: true,
        org_slugs: vec!["atuin".to_owned()],
    }
}

#[rstest::rstest]
#[tokio::test]
async fn grpc_round_trip_ingest_drain_control_and_prepare_verdict() {
    let retriever = StaticRetriever::new(candidate_outcome("thread-hub-42"));
    let judge = ScriptedJudge::new(
        r#"{"action":"interrupt","threadId":"thread-hub-42","author":"ellie","orgSlug":"atuin","harness":"claude-code","timestamp":"2026-10-05","summary":"Set busy_timeout before wal_checkpoint","inspectTool":"get_thread"}"#,
    );
    let engine = InterruptEngine::with_backends(
        false, // Disabled by default!
        EngineConfig::default(),
        retriever,
        judge.clone(),
        Arc::new(|| 1_000_000),
    );
    let (_tmp, mut client, shutdown) = spawn_interrupt_server(engine).await;

    // 1. Starts disabled by default.
    let status = client.control(ControlAction::Status, None).await.unwrap();
    assert!(!status.enabled);
    assert_eq!(status.atuin_mode, "local");
    assert_eq!(status.judge_backend, "scripted");

    // 2. Runtime ON enables evaluation.
    let on = client.control(ControlAction::On, None).await.unwrap();
    assert!(on.enabled);

    // 3. Ingest SessionStart + Prompt over gRPC -> immediate return + async background eval.
    let ack = client
        .ingest_event(IngestEventRequest {
            session_id: "codex-sess-1".to_owned(),
            harness: "codex".to_owned(),
            kind: EventKind::Prompt as i32,
            cwd: Some("/repo".to_owned()),
            text: Some("Debugging SQLITE_BUSY during wal_checkpoint".to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(ack.enabled);
    assert!(ack.queued_evaluation);

    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(judge.calls.load(Ordering::SeqCst), 1);

    // 4. Drain returns the formatted grounded interrupt pointer, then empties the queue.
    let deliveries = client.drain("codex-sess-1", false).await.unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].kind, DeliveryKind::Interrupt as i32);
    assert!(deliveries[0].text.contains("[ATUIN INTERRUPT]"));
    assert!(deliveries[0].text.contains("thread-hub-42"));
    assert!(deliveries[0].text.contains(r#"get_thread(thread_id="thread-hub-42")"#));
    assert!(client.drain("codex-sess-1", false).await.unwrap().is_empty());

    // 5. External-judge Prepare + RecordVerdict round-trip (OpenCode flow).
    let oc_ack = client
        .ingest_event(IngestEventRequest {
            session_id: "opencode-sess-9".to_owned(),
            harness: "opencode".to_owned(),
            kind: EventKind::Prompt as i32,
            cwd: Some("/repo".to_owned()),
            text: Some("Check wal_checkpoint lock".to_owned()),
            external_judge: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!oc_ack.queued_evaluation);

    let prep = client
        .prepare(PrepareRequest {
            session_id: "opencode-sess-9".to_owned(),
            harness: "opencode".to_owned(),
            trigger: TriggerKind::TurnComplete as i32,
            cwd: Some("/repo".to_owned()),
        })
        .await
        .unwrap();
    assert!(prep.should_judge);
    assert!(prep.used_octavo_tools);
    assert_eq!(prep.candidate_threads, 1);
    assert!(prep.judge_prompt.as_deref().unwrap().contains("thread-hub-42"));

    let verdict = client
        .record_verdict(VerdictRequest {
            evaluation_id: prep.evaluation_id,
            session_id: "opencode-sess-9".to_owned(),
            raw_output: r#"{"action":"toast","threadId":"thread-hub-42","harness":"claude-code","timestamp":"2026-10-05","summary":"Related checkpoint note"}"#.to_owned(),
            used_octavo_tools: true,
        })
        .await
        .unwrap();
    let toast = verdict.delivery.expect("expected toast delivery");
    assert_eq!(toast.kind, DeliveryKind::Toast as i32);
    assert!(toast.text.contains("thread-hub-42"));

    // 6. Kill switch turns off globally.
    let off = client.control(ControlAction::Off, None).await.unwrap();
    assert!(!off.enabled);

    let _ = shutdown.send(());
}

#[rstest::rstest]
#[tokio::test]
async fn in_process_daemon_retriever_searches_local_threads_and_history_with_tail_and_self_exclusion()
 {
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.db_path = atuin_client::settings::DbLocation::File(
        atuin_common::path::AbsPathBuf::new(tmp.path().join("history.db")).unwrap(),
    );
    settings.record_store_path = atuin_client::settings::DbLocation::File(
        atuin_common::path::AbsPathBuf::new(tmp.path().join("records.db")).unwrap(),
    );
    settings.key_path = atuin_common::path::AbsPathBuf::new(tmp.path().join("key")).unwrap();
    settings.kv.db_path = atuin_client::settings::DbLocation::File(
        atuin_common::path::AbsPathBuf::new(tmp.path().join("kv.db")).unwrap(),
    );
    settings.scripts.db_path = atuin_client::settings::DbLocation::File(
        atuin_common::path::AbsPathBuf::new(tmp.path().join("scripts.db")).unwrap(),
    );

    let history_db = HistoryDatabase::new(&settings.db_path, Duration::from_secs(5)).await.unwrap();
    let store =
        SqliteStore::new(&settings.record_store_path, Duration::from_secs(5)).await.unwrap();
    let kv_db = KvDatabase::new(&settings.kv.db_path, Duration::from_secs(5)).await.unwrap();
    let scripts_db =
        ScriptsDatabase::new(&settings.scripts.db_path, Duration::from_secs(5)).await.unwrap();

    let daemon = Daemon::builder(Arc::new(settings))
        .store(store)
        .history_db(history_db.clone())
        .kv_db(kv_db)
        .scripts_db(scripts_db)
        .build()
        .unwrap();

    let ai_db = AiSessionDatabase::in_memory().await.unwrap();
    let now = Timestamp::now();

    // Seed a prior substantive local thread (4 messages) about `wal_checkpoint_starvation`.
    let prior_handle = HarnessSession {
        harness: HarnessKind::ClaudeCode,
        session: NativeSessionId::from("prior-thread-9999".to_owned()),
    };
    for (idx, (role, text)) in [
        (Role::User, "Investigate wal_checkpoint_starvation on threads.db"),
        (Role::Assistant, "Checking reader pool busy_timeout settings."),
        (Role::User, "Did setting busy_timeout fix wal_checkpoint_starvation?"),
        (
            Role::Assistant,
            "Yes: switching wal_autocheckpoint=1000 fixed wal_checkpoint_starvation permanently.",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let msg = Message::builder()
            .id(uuid_v7().into())
            .session(prior_handle.clone())
            .source_id(SourceId::from(format!("m-{idx}")))
            .timestamp(
                now.checked_add(jiff::Span::new().seconds(i64::try_from(idx).unwrap())).unwrap(),
            )
            .role(role)
            .content(vec![Content::Text(text.to_owned())])
            .cwd(Some(std::path::PathBuf::from("/repo")))
            .build();
        ai_db.append(&msg).await.unwrap();
    }

    // Seed an active self-session with the exact same keyword (must be excluded!).
    let self_handle = HarnessSession {
        harness: HarnessKind::Codex,
        session: NativeSessionId::from("active-self-123456".to_owned()),
    };
    let self_msg = Message::builder()
        .id(uuid_v7().into())
        .session(self_handle)
        .source_id(SourceId::from("self-0".to_owned()))
        .timestamp(now)
        .role(Role::User)
        .content(vec![Content::Text(
            "Currently debugging wal_checkpoint_starvation in this session".to_owned(),
        )])
        .build();
    ai_db.append(&self_msg).await.unwrap();

    // Seed a matching shell history command.
    let hist: History = History::daemon()
        .timestamp(now)
        .command("sqlite3 threads.db 'PRAGMA wal_checkpoint_starvation'")
        .cwd("/repo")
        .session(uuid_v7().as_simple().to_string())
        .cmd_origin(CmdOrigin::try_from("host:user").unwrap())
        .shell("zsh")
        .author("user")
        .build()
        .into();
    history_db.save(&hist).await.unwrap();

    let retriever = DaemonRetriever::local_only(Some(ai_db), history_db, daemon.handle());

    let mut ctx = RecentContext::new("/repo", 1_000);
    ctx.record_prompt("Hit wal_checkpoint_starvation while testing", 1_000);
    let seen = HashSet::new();

    let out = retriever.retrieve(&ctx, Some("active-self-123456"), HarnessName::Codex, &seen).await;
    assert_eq!(out.bundle.threads.len(), 1, "should include prior thread and exclude self");
    assert_eq!(out.bundle.threads[0].thread_id, "prior-thread-9999");
    assert_eq!(out.bundle.threads[0].inspect_tool, Some(InspectTool::AtuinThreadsRead));
    assert!(
        out.bundle.threads[0]
            .tail_excerpt
            .as_deref()
            .unwrap_or("")
            .contains("wal_autocheckpoint=1000"),
        "tail excerpt should contain the thread's resolution: {:?}",
        out.bundle.threads[0].tail_excerpt
    );
    assert_eq!(out.bundle.history.len(), 1);
    assert!(out.bundle.history[0].command.contains("wal_checkpoint_starvation"));

    // Unrelated query -> 0 unseen candidates (0-token skip gate!).
    let mut unrelated = RecentContext::new("/repo", 2_000);
    unrelated.record_prompt("zxqv_totally_unseen_symbol_98765", 2_000);
    let empty_out =
        retriever.retrieve(&unrelated, Some("active-self-123456"), HarnessName::Codex, &seen).await;
    assert!(empty_out.bundle.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn subprocess_judge_enforces_recursion_guard_codex_disable_hooks_and_timeout() {
    use std::os::unix::fs::PermissionsExt;

    // Place mock scripts next to the test binary rather than in `TMPDIR`, because CI mounts
    // `TEST_TMPDIR=/dev/shm` as `noexec`.
    let exe = std::env::current_exe().unwrap();
    let tmp = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();

    // 1. Mock `codex` script verifying ATUIN_INTERRUPT_EVALUATOR=1, `--disable hooks`, isolated
    //    `atuin-judge-thread` cwd, and prompt passed on stdin with `[atuin-judge-thread]` marker.
    let mock_codex = tmp.path().join("mock-codex.sh");
    std::fs::write(
        &mock_codex,
        r#"#!/bin/sh
if [ "$ATUIN_INTERRUPT_EVALUATOR" != "1" ]; then
  echo "missing guard" >&2
  exit 2
fi
case "$*" in
  *"--disable hooks"*) ;;
  *) echo "missing --disable hooks: $*" >&2; exit 3 ;;
esac
stdin_data=$(cat)
case "$stdin_data" in
  *"[atuin-judge-thread]"*) ;;
  *) echo "missing judge thread marker on stdin" >&2; exit 4 ;;
esac
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"{\"action\":\"interrupt\",\"threadId\":\"t-sub-1\",\"harness\":\"codex\",\"timestamp\":\"2026-10-05\",\"summary\":\"Verified via isolated codex\"}"}}'
printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":120,"cached_input_tokens":60,"output_tokens":15}}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(&mock_codex, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg = CliJudgeConfig {
        backend: BackendKind::Codex,
        agy_bin: "agy".to_owned(),
        agy_model: "gemini-4-hydrogen-low".to_owned(),
        claude_bin: "claude".to_owned(),
        claude_model: "haiku".to_owned(),
        opencode_bin: "opencode".to_owned(),
        opencode_model: "haiku".to_owned(),
        codex_bin: mock_codex.to_string_lossy().into_owned(),
        codex_model: "gpt-6-luna".to_owned(),
        timeout: Duration::from_secs(3),
    };
    let judge = Arc::new(CliJudgeBackend::new(cfg));
    let engine = InterruptEngine::with_backends(
        true,
        EngineConfig::default(),
        StaticRetriever::new(candidate_outcome("t-sub-1")),
        judge,
        Arc::new(|| 50_000),
    );
    let (_sock_tmp, mut client, shutdown) = spawn_interrupt_server(engine).await;

    client
        .ingest_event(IngestEventRequest {
            session_id: "codex-real-sub".to_owned(),
            harness: "codex".to_owned(),
            kind: EventKind::Prompt as i32,
            cwd: Some("/repo".to_owned()),
            text: Some("Check recursion guard".to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut delivered = Vec::new();
    while Instant::now() < deadline {
        delivered = client.drain("codex-real-sub", false).await.unwrap();
        if !delivered.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(delivered.len(), 1);
    assert!(delivered[0].text.contains("Verified via isolated codex"));
    let _ = shutdown.send(());

    // 2. Hung judge script is killed on timeout and never blocks RPCs.
    let hung_script = tmp.path().join("hung-judge.sh");
    std::fs::write(&hung_script, "#!/bin/sh\nsleep 30\n").unwrap();
    std::fs::set_permissions(&hung_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let hung_cfg = CliJudgeConfig {
        backend: BackendKind::Claude,
        agy_bin: "agy".to_owned(),
        agy_model: "gemini-4-hydrogen-low".to_owned(),
        claude_bin: hung_script.to_string_lossy().into_owned(),
        claude_model: "haiku".to_owned(),
        opencode_bin: "opencode".to_owned(),
        opencode_model: "haiku".to_owned(),
        codex_bin: "codex".to_owned(),
        codex_model: "gpt-6-luna".to_owned(),
        timeout: Duration::from_millis(120),
    };
    let hung_engine = InterruptEngine::with_backends(
        true,
        EngineConfig::default(),
        StaticRetriever::new(candidate_outcome("t-hung")),
        Arc::new(CliJudgeBackend::new(hung_cfg)),
        Arc::new(|| 60_000),
    );
    let (_sock_tmp2, mut client2, shutdown2) = spawn_interrupt_server(hung_engine).await;

    let t0 = Instant::now();
    client2
        .ingest_event(IngestEventRequest {
            session_id: "hung-sess".to_owned(),
            harness: "claude-code".to_owned(),
            kind: EventKind::Prompt as i32,
            text: Some("trigger hung judge".to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    // RPC returned immediately without waiting for the hung judge!
    assert!(t0.elapsed() < Duration::from_millis(200));

    // Status RPC stays responsive while judge runs and after it times out.
    let st = client2.control(ControlAction::Status, Some("hung-sess".to_owned())).await.unwrap();
    assert!(st.enabled);
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert!(client2.drain("hung-sess", false).await.unwrap().is_empty());

    let _ = shutdown2.send(());
}
