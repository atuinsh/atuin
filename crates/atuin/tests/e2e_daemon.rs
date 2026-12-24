//! Daemon startup, persistence, and restart tests.

#![cfg(all(unix, feature = "daemon"))]

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use atuin_common::path::PathBufExt as _;
use atuin_daemon::client::HistoryClient;
use common::{FreshEnv, Process, SESSION, TIMEOUT, marker, messages, output, wait_until};
use rstest::{fixture, rstest};

struct Daemon {
    foreground: Option<Process>,
    env: FreshEnv,
}

#[fixture]
fn daemon() -> Daemon {
    Daemon {
        foreground: None,
        env: FreshEnv::new(),
    }
}

impl Daemon {
    /// Start the daemon in the foreground, and wait until it is healthy.
    async fn start_foreground(&mut self) {
        self.foreground = Some(Process::spawn(self.env.atuin(&["daemon", "start", "--show-logs"])));
        tokio::time::timeout(TIMEOUT, async {
            loop {
                let process = self.foreground.as_mut().unwrap();
                assert!(
                    process.child.try_wait().unwrap().is_none(),
                    "daemon exited during startup: {}",
                    process.logs()
                );
                if let Ok(mut client) = HistoryClient::new(self.env.socket()).await
                    && let Ok(status) = client.status().await
                    && status.healthy
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("daemon never became healthy");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = Process::spawn(self.env.atuin(&["daemon", "stop"])).try_wait();
    }
}

#[rstest]
#[case::foreground(false)]
#[case::autostart(true)]
#[tokio::test]
async fn fresh_daemon_serves_history(mut daemon: Daemon, #[case] autostart: bool) {
    daemon.env.write_config(&format!("[daemon]\nenabled = true\nautostart = {autostart}\n"));
    assert!(!daemon.env.data_dir().joined("key").exists());
    assert!(!daemon.env.data_dir().joined("history.db").exists());
    assert!(!daemon.env.socket().exists());

    // Check socket and startup-lock reuse after shutdown.
    for _ in 0..2 {
        if !autostart {
            daemon.start_foreground().await;
        }

        // Spawn all writers first to exercise concurrent autostart.
        let commands: Vec<_> = (0..4).map(|_| format!("echo {}", marker())).collect();
        let processes: Vec<_> = commands
            .iter()
            .map(|command| {
                let mut start = daemon.env.atuin(&["history", "start", "--", command]);
                start.env("ATUIN_SESSION", SESSION);
                Process::spawn(start)
            })
            .collect();
        let mut ids = Vec::new();
        for process in processes {
            let out = process.wait();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let id = String::from_utf8(out.stdout).unwrap().trim().to_owned();
            assert!(
                id.parse::<atuin_client::history::HistoryId>().is_ok(),
                "invalid history ID: {id:?}"
            );
            daemon.env.run(&["history", "end", "--exit", "7", &id]);
            ids.push(id);
        }

        let mut client = tokio::time::timeout(TIMEOUT, HistoryClient::new(daemon.env.socket()))
            .await
            .unwrap()
            .unwrap();
        let status = tokio::time::timeout(TIMEOUT, client.status()).await.unwrap().unwrap();
        assert!(status.healthy);
        assert_eq!(status.version, env!("CARGO_PKG_VERSION"));
        let pidfile =
            std::fs::read_to_string(daemon.env.data_dir().joined("atuin-daemon.pid")).unwrap();
        assert_eq!(pidfile.lines().next().unwrap(), status.pid.to_string());
        if let Some(process) = &daemon.foreground {
            assert_eq!(process.child.id(), status.pid);
        }
        assert!(daemon.env.data_dir().joined("key").is_file());

        let expected: Vec<_> =
            ids.iter().zip(&commands).map(|(id, command)| format!("{id}\t7\t{command}")).collect();
        wait_until("daemon history persisted", || {
            let mut list =
                daemon.env.atuin(&["history", "list", "--format", "{uuid}\t{exit}\t{command}"]);
            list.env("ATUIN_SESSION", SESSION);
            let history = output(list);
            expected.iter().all(|row| history.lines().any(|line| line == row))
        });
        assert_eq!(
            tokio::time::timeout(TIMEOUT, client.status()).await.unwrap().unwrap().pid,
            status.pid
        );
        assert!(messages(daemon.env.atuin(&["daemon", "stop"])).contains("Daemon stopped"));
        wait_until("daemon socket removed", || !daemon.env.socket().exists());
    }
}

/// Hold the first migration open until history has served a command. A fast machine
/// with an empty database would otherwise finish before the first status probe.
#[cfg(feature = "ai")]
#[rstest]
#[tokio::test]
async fn services_remain_available_while_threads_migrate(mut daemon: Daemon) {
    use atuin_daemon::grpc::ai::interrupt::pb::ControlAction;

    daemon.env.write_config("[daemon]\nenabled = true\nautostart = false\n");
    std::fs::create_dir_all(daemon.env.data_dir()).unwrap();
    let db = rusqlite::Connection::open(daemon.env.data_dir().joined("threads.db")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;").unwrap();
    daemon.start_foreground().await;

    let mut history = HistoryClient::new(daemon.env.socket()).await.unwrap();
    let (before, starting) = history.status_with_threads().await.unwrap();
    assert!(starting);
    assert!(output(daemon.env.atuin(&["daemon", "status"])).contains("migrating database"));
    let mut ai = atuin_daemon::AiClient::new(daemon.env.socket()).await.unwrap();
    assert_eq!(ai.rebuild_status().await.unwrap(), Some((0, 0)));

    let mut interrupt = atuin_daemon::InterruptClient::new(daemon.env.socket()).await.unwrap();
    let mode = interrupt.control(ControlAction::Status, None).await.unwrap().atuin_mode;
    assert_eq!(mode, "history-only");

    #[cfg(feature = "octavo")]
    {
        use atuin_client::ai_session::{HarnessKind, HarnessSession};

        let thread = HarnessSession {
            harness: HarnessKind::Amp,
            session: "T-1".to_owned().into(),
        };
        let mut threads = atuin_daemon::ThreadsClient::new(daemon.env.socket()).await.unwrap();
        threads.thread_started(thread, daemon.env.home()).await.unwrap();
    }

    let project = ai.project_synced();
    tokio::pin!(project);
    assert!(tokio::time::timeout(Duration::from_millis(50), &mut project).await.is_err());
    let mut start = daemon.env.atuin(&["history", "start", "--", "echo during migration"]);
    start.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn(start).wait();
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id = String::from_utf8(out.stdout).unwrap();
    daemon.env.run(&["history", "end", "--exit", "0", id.trim()]);

    wait_until("history persisted during migration", || {
        let mut list = daemon.env.atuin(&["history", "list", "--format", "{uuid}"]);
        list.env("ATUIN_SESSION", SESSION);
        output(list).lines().any(|row| row == id.trim())
    });
    assert!(history.status_with_threads().await.unwrap().1);
    db.execute_batch("COMMIT;").unwrap();
    tokio::time::timeout(TIMEOUT, project).await.unwrap().unwrap();
    let (after, starting) = history.status_with_threads().await.unwrap();
    assert!(!starting);
    assert_eq!(before.pid, after.pid);
    let mode = interrupt.control(ControlAction::Status, None).await.unwrap().atuin_mode;
    assert_eq!(mode, "local");
}

/// Ending a command must not autostart the daemon: a fresh daemon has no record of a command it
/// didn't see start, and a daemon spawned while systemd tears down the terminal's scope would miss
/// the SIGTERM sweep and stall shutdown until SIGKILL (#4225).
#[rstest]
#[case::end(0)]
#[case::cancel(1)]
#[tokio::test]
async fn history_end_does_not_autostart_daemon(daemon: Daemon, #[case] exit: i64) {
    daemon.env.write_config("store_failed = false\n[daemon]\nenabled = true\nautostart = true\n");

    let mut start = daemon.env.atuin(&["history", "start", "--", &format!("echo {}", marker())]);
    start.env("ATUIN_SESSION", SESSION);
    let id = output(start).trim().to_owned();
    assert!(daemon.env.socket().exists(), "history start should autostart the daemon");

    assert!(messages(daemon.env.atuin(&["daemon", "stop"])).contains("Daemon stopped"));
    wait_until("daemon socket removed", || !daemon.env.socket().exists());

    let end = daemon.env.atuin(&["history", "end", "--exit", &exit.to_string(), "--", &id]);
    let _ = Process::spawn(end).wait();

    assert!(!daemon.env.socket().exists(), "history end autostarted the daemon");
    assert!(daemon.env.run(&["daemon", "status"]).contains("Daemon is not running"));
}

/// A daemon started in the foreground listens on the socket a crashed one left behind, which
/// nothing answers on.
#[rstest]
#[tokio::test]
async fn foreground_daemon_replaces_a_stale_socket(mut daemon: Daemon) {
    daemon.env.write_config("local_timeout = 15\n[daemon]\nenabled = true\nautostart = false\n");
    // Bound and closed without being removed, as a crash leaves it.
    drop(std::os::unix::net::UnixListener::bind(daemon.env.socket()).unwrap());
    assert!(daemon.env.socket().exists());

    daemon.start_foreground().await;
}

/// `desktop-capture login --in-desktop-session`, as the autostart entry calls it, tells a running
/// daemon that a desktop session started. A login file's call of `login` doesn't.
///
/// Only Linux has the autostart entry. The daemon on macOS ignores reported sessions, because its
/// watch knows whether the user is at the screen.
#[cfg(all(feature = "desktop-capture", not(target_os = "macos")))]
#[rstest]
#[case::autostart_entry(&["desktop-capture", "login", "--in-desktop-session"], true)]
#[case::login_file(&["desktop-capture", "login", "--shell", "sh"], false)]
#[tokio::test]
async fn login_reports_the_session_to_a_running_daemon(
    mut daemon: Daemon,
    #[case] login: &[&str],
    #[case] reports: bool,
) {
    use std::os::unix::fs::PermissionsExt as _;

    let starts = daemon.env.home().join("helper-starts");
    // A helper that finds no desktop session, which `CaptureExit::NoDesktop` reports as 4.
    let helper = daemon.env.home().join("fake-helper");
    let script = format!("#!/bin/sh\necho started >> '{}'\nexit 4\n", starts.display());
    std::fs::write(&helper, script).unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    daemon.env.write_config(&format!(
        "[daemon]\nenabled = true\nautostart = false\n\n[desktop_capture]\nenabled = true\napps = \
         \"all\"\nhelper_path = \"{}\"\n",
        helper.display()
    ));
    daemon.start_foreground().await;
    wait_until("the first helper", || starts.exists());
    let heard =
        || daemon.foreground.as_ref().unwrap().logs().contains("a desktop session was reported");
    assert!(!heard());

    output(daemon.env.atuin(login));

    if reports {
        wait_until("the daemon heard of the session", heard);
    } else {
        // The login returns once a report would have reached the daemon.
        std::thread::sleep(Duration::from_millis(500));
        assert!(!heard());
    }
}

/// `desktop-capture start` prints the outcome of the helper that it starts, rather than the state
/// from before the start, and names the setting that keeps capture off.
#[cfg(feature = "desktop-capture")]
#[rstest]
#[case::no_desktop("\"all\"", "Desktop capture: waiting for a desktop session to start")]
#[case::no_apps("[]", "Desktop capture can't start because the `apps` setting")]
#[tokio::test]
async fn start_prints_its_outcome(mut daemon: Daemon, #[case] apps: &str, #[case] printed: &str) {
    use std::os::unix::fs::PermissionsExt as _;

    // A helper that finds no desktop session a second after its start, which
    // `CaptureExit::NoDesktop` reports as 4.
    let helper = daemon.env.home().join("fake-helper");
    std::fs::write(&helper, "#!/bin/sh\nsleep 1\nexit 4\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    daemon.env.write_config(&format!(
        "[daemon]\nenabled = true\nautostart = false\n\n[desktop_capture]\nenabled = true\napps = \
         {apps}\nhelper_path = \"{}\"\n",
        helper.display()
    ));
    daemon.start_foreground().await;

    let started = output(daemon.env.atuin(&["desktop-capture", "start"]));

    assert!(started.starts_with(printed), "{started}");
}

/// With the daemon enabled but not running (and not allowed to start), history is saved locally
/// instead of being dropped (#3866). The fallback warns, unless `--hook` silences logging.
#[rstest]
#[tokio::test]
async fn history_falls_back_to_local_when_daemon_not_running(
    daemon: Daemon,
    #[values(false, true)] hook: bool,
) {
    daemon.env.write_config("[daemon]\nenabled = true\nautostart = false\n");
    let command = format!("echo {}", marker());
    let hook_arg: &[&str] = if hook {
        &["--hook"]
    } else {
        &[]
    };

    let mut start =
        daemon.env.atuin(&[&["history", "start"], hook_arg, &["--", &command]].concat());
    start.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn(start).wait();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let start_stderr = String::from_utf8(out.stderr).unwrap();
    let id = String::from_utf8(out.stdout).unwrap().trim().to_owned();

    let end =
        daemon.env.atuin(&[&["history", "end", "--exit", "7"], hook_arg, &["--", &id]].concat());
    let out = Process::spawn(end).wait();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let end_stderr = String::from_utf8(out.stderr).unwrap();

    assert!(!daemon.env.socket().exists(), "the daemon should not have been started");
    for (stderr, verb) in [(start_stderr, "start"), (end_stderr, "end")] {
        let warned = stderr.contains(&format!("failed to {verb} history via the daemon"));
        assert_eq!(warned, !hook, "unexpected `history {verb}` stderr: {stderr}");
    }

    let mut list = daemon.env.atuin(&["history", "list", "--format", "{uuid}\t{exit}\t{command}"]);
    list.env("ATUIN_SESSION", SESSION);
    let expected = format!("{id}\t7\t{command}");
    assert!(output(list).lines().any(|line| line == expected), "history was not saved locally");
}

/// The AI session index with one session no record backs, as a purge leaves it: a replay only
/// adds, so only a rebuild takes it out.
async fn stale_ai_session_index(env: &FreshEnv) -> PathBuf {
    use atuin_client::ai_session::{
        AiSessionDatabase, HarnessKind, HarnessSession, Message, NativeSessionId, SourceId,
    };
    use atuin_common::harnesstools::session::{Content, Role};

    std::fs::create_dir_all(env.data_dir()).unwrap();
    let path = env.data_dir().joined("threads.db");
    let db = AiSessionDatabase::open(&path).await.unwrap();
    let msg = Message::builder()
        .id(atuin_domain::record::RecordId(atuin_common::utils::uuid_v7()))
        .session(HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from("stale".to_owned()),
        })
        .source_id(SourceId::from("stale-1".to_owned()))
        .timestamp(jiff::Timestamp::now())
        .role(Role::User)
        .content(vec![Content::Text("purged long ago".to_owned())])
        .build();
    db.append(&msg).await.unwrap();
    path
}

/// How many sessions the AI session index at `path` lists.
async fn indexed_sessions(path: &Path) -> usize {
    let db = atuin_client::ai_session::AiSessionDatabase::open_read_only(path).await.unwrap();
    let filter = atuin_client::ai_session::SessionFilter::default();
    db.list_sessions(&filter).await.unwrap().len()
}

/// `atuin store rebuild ai-session` has the daemon rebuild the index, starting it as other AI
/// session commands do: the session no record backs leaves it.
#[rstest]
#[tokio::test]
async fn ai_session_rebuild_goes_through_the_daemon(daemon: Daemon) {
    daemon.env.write_config("[daemon]\nenabled = true\nautostart = true\n");
    let index = stale_ai_session_index(&daemon.env).await;

    let shown = messages(daemon.env.atuin(&["store", "rebuild", "ai-session"]));
    assert!(shown.contains("The daemon is rebuilding"), "{shown}");
    assert!(daemon.env.socket().exists(), "the daemon was started for it");
    let deadline = Instant::now() + TIMEOUT;
    while indexed_sessions(&index).await != 0 {
        assert!(Instant::now() < deadline, "the stale session stayed in the index");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// With the daemon disabled, or enabled but not running and not to be started, nothing may
/// delete the index (a daemon could be using it): the rebuild fails, and so does a purge that
/// has already deleted records, saying the index is stale and how to fix it. The index is left
/// as it was.
#[rstest]
#[tokio::test]
async fn ai_session_rebuild_without_the_daemon_fails_and_touches_nothing(
    daemon: Daemon,
    #[values(false, true)] enabled: bool,
    #[values(false, true)] purge: bool,
) {
    daemon.env.write_config(&format!("[daemon]\nenabled = {enabled}\nautostart = false\n"));
    let index = stale_ai_session_index(&daemon.env).await;
    atuin_common::encryption::paseto_v4::Key::generate()
        .try_write_path(&daemon.env.data_dir().joined("key"))
        .unwrap();

    let args: &[&str] = if purge {
        &["store", "purge"]
    } else {
        &["store", "rebuild", "ai-session"]
    };
    let out = Process::spawn(daemon.env.atuin(args)).wait();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    if !enabled {
        assert!(stderr.contains("Threads need the daemon"), "{stderr}");
    }
    if purge {
        assert!(stderr.contains("atuin store rebuild threads"), "{stderr}");
    }
    assert!(!daemon.env.socket().exists(), "the daemon should not have been started");
    assert_eq!(indexed_sessions(&index).await, 1, "the index was touched");
}

#[cfg(feature = "ai")]
mod mcp {
    use std::process::Stdio;

    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
    use tokio::process::{Child, ChildStdout, Command};

    use super::*;

    struct Mcp {
        server: Child,
        output: Lines<BufReader<ChildStdout>>,
        id: u32,
    }

    impl Mcp {
        async fn start(command: std::process::Command, name: &str) -> Self {
            let mut server = Command::from(command)
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let output = BufReader::new(server.stdout.take().unwrap()).lines();
            let mut client = Self {
                server,
                output,
                id: 0,
            };
            let init = client
                .request(
                    "initialize",
                    json!({
                        "protocolVersion":"2025-06-18", "capabilities":{},
                        "clientInfo":{"name":name, "version":"1"}
                    }),
                )
                .await;
            assert!(init["serverInfo"].is_object(), "{init}");
            client
                .server
                .stdin
                .as_mut()
                .unwrap()
                .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
                .await
                .unwrap();
            client
        }

        async fn request(&mut self, method: &str, params: Value) -> Value {
            self.id += 1;
            let message = json!({"jsonrpc":"2.0", "id":self.id, "method":method, "params":params});
            self.server
                .stdin
                .as_mut()
                .unwrap()
                .write_all(format!("{message}\n").as_bytes())
                .await
                .unwrap();
            let line = tokio::time::timeout(TIMEOUT, self.output.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["id"], self.id, "{response}");
            assert!(response["result"].is_object(), "{response}");
            response["result"].clone()
        }

        async fn call(&mut self, name: &str, args: Value, meta: &Value) -> Result<String, String> {
            let result = self
                .request("tools/call", json!({"name":name,"arguments":args,"_meta":meta}))
                .await;
            let text = result["content"][0]["text"].as_str().unwrap().to_owned();
            if result["isError"] == true {
                Err(text)
            } else {
                Ok(text)
            }
        }
    }

    #[rstest]
    #[tokio::test]
    async fn mcp_starts_the_daemon_only_for_daemon_tools(
        daemon: Daemon,
        #[values(false, true)] replacement: bool,
        #[values(true, false)] autostart: bool,
    ) {
        daemon.env.write_config(&format!("[daemon]\nenabled = true\nautostart = {autostart}\n"));
        let args: &[&str] = if replacement {
            &["mcp", "serve-local", "2026-01-01T00:00:00Z"]
        } else {
            &["mcp"]
        };
        let mut client = Mcp::start(daemon.env.atuin(args), "test").await;
        client.call("atuin_history", json!({"query":"xyz"}), &json!({})).await.unwrap();
        assert!(!daemon.env.socket().exists());

        let result = client
            .call(
                "atuin_output",
                json!({"history_id":"00000000000000000000000000000001"}),
                &json!({}),
            )
            .await;
        assert_eq!(daemon.env.socket().exists(), autostart, "{result:?}");
        assert_eq!(result.is_ok(), autostart, "{result:?}");
    }

    async fn hook(env: &FreshEnv, harness: &str, id: &str, mut event: Value) -> Value {
        event["session_id"] = json!(id);
        event["cwd"] = json!(env.home());
        let stdout = with_input(env.atuin(&["hook", harness]), event).await;
        serde_json::from_slice(&stdout).unwrap()
    }

    async fn with_input(command: std::process::Command, event: Value) -> Vec<u8> {
        let mut process = Command::from(command)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        process.stdin.take().unwrap().write_all(event.to_string().as_bytes()).await.unwrap();
        let output =
            tokio::time::timeout(TIMEOUT, process.wait_with_output()).await.unwrap().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        output.stdout
    }

    #[rstest]
    #[tokio::test]
    async fn live_threads_exchange_messages_through_hooks(
        mut daemon: Daemon,
        #[values(false, true)] capture: bool,
    ) {
        daemon.env.write_config(&format!(
            "[daemon]\nenabled = true\nautostart = false\n[threads]\nmessaging = true\nenabled = \
             {capture}\n",
        ));
        daemon.start_foreground().await;
        let env = &daemon.env;
        let mut codex = Mcp::start(env.atuin(&["mcp"]), "codex-mcp-client").await;
        let mut command = env.atuin(&["mcp"]);
        command.env("CLAUDE_CODE_SESSION_ID", "migration");
        let mut claude = Mcp::start(command, "claude-code").await;
        let meta = json!({"threadId":"api", "sessionId":"other"});

        for (harness, id, prompt) in
            [("codex", "api", "Update the API"), ("claude-code", "migration", "Write a migration")]
        {
            hook(env, harness, id, json!({"hook_event_name":"UserPromptSubmit","prompt":prompt}))
                .await;
            if capture {
                let command =
                    env.atuin(&["threads", "push", "--harness", harness, "--session", id]);
                let message = json!({
                    "v":1, "id":"m1", "role":"user", "cwd":env.home(),
                    "content":[{"type":"text", "text":prompt}]
                });
                with_input(command, message).await;
            }
        }
        let listed = codex.request("tools/list", json!({})).await;
        let tools = listed["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "atuin_threads_send"));
        assert!(
            codex.call("atuin_threads_live", json!({}), &json!({"sessionId":"api"})).await.is_err()
        );
        let result = codex.call("atuin_threads_live", json!({}), &meta).await.unwrap();
        let list: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(list["threads"].as_array().unwrap().len(), 1);
        let target = &list["threads"][0];
        assert_eq!(target["harness"], "claude-code");
        assert_eq!(target["preview"], "Write a migration");
        assert_eq!(target["session_id"].is_string(), capture, "{target}");
        if capture {
            let read = json!({"session_id":target["session_id"]});
            let text = codex.call("atuin_threads_read", read, &meta).await.unwrap();
            assert!(text.contains("Write a migration"), "{text}");
        }
        let message = json!({"live_id":target["live_id"], "message":"Which table?"});
        codex.call("atuin_threads_send", message, &meta).await.unwrap();

        let child = json!({"hook_event_name":"PreToolUse","tool_name":"Edit","agent_id":"child"});
        assert_eq!(hook(env, "claude-code", "migration", child).await, json!({}));
        let edit = json!({"hook_event_name":"PreToolUse","tool_name":"Edit"});
        let answer = hook(env, "claude-code", "migration", edit).await;
        let context = answer["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(context.contains("Which table?"), "{context}");
        let after = json!({"hook_event_name":"PostToolUse","tool_name":"Edit"});
        assert_eq!(hook(env, "claude-code", "migration", after).await, json!({}));

        let result = claude.call("atuin_threads_live", json!({}), &json!({})).await.unwrap();
        let list: Value = serde_json::from_str(&result).unwrap();
        let sender = list["threads"][0]["live_id"].as_str().unwrap();
        assert!(context.contains(sender), "{context}");
        assert_eq!(context.contains("session_id="), capture, "{context}");
        let from = &list["threads"][0]["session_id"];
        if capture {
            assert!(context.contains(from.as_str().unwrap()), "{context}");
            assert_ne!(from, &target["session_id"]);
        }
        let reply = json!({"live_id":sender,"message":"The records table."});
        claude.call("atuin_threads_send", reply.clone(), &json!({})).await.unwrap();
        let stop = hook(env, "codex", "api", json!({"hook_event_name":"Stop"})).await;
        assert_eq!(stop["decision"], "block", "{stop}");
        let reason = stop["reason"].as_str().unwrap();
        assert!(reason.contains("The records table."), "{reason}");
        assert!(reason.contains(target["live_id"].as_str().unwrap()), "{reason}");
        let end = json!({"hook_event_name":"Stop","stop_hook_active":true});
        assert_eq!(hook(env, "codex", "api", end).await, json!({}));
        assert!(claude.call("atuin_threads_send", reply, &json!({})).await.is_err());
        if capture {
            let read = json!({"session_id":from});
            let text = claude.call("atuin_threads_read", read, &json!({})).await.unwrap();
            assert!(text.contains("Update the API"), "{text}");
        }
    }
}
