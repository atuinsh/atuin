use std::num::NonZeroUsize;
use std::path::PathBuf;

use futures::TryStreamExt;
use rstest::rstest;
use serde_json::{Value, json};

use super::*;
use crate::harnesstools::antigravity::Antigravity;
use crate::harnesstools::antigravity::session::AntigravitySession;
use crate::harnesstools::ccode::Ccode;
use crate::harnesstools::ccode::session::{CcodeMessage, CcodeSession};
use crate::harnesstools::codex::Codex;
use crate::harnesstools::codex::session::CodexSession;
use crate::harnesstools::copilot::Copilot;
use crate::harnesstools::copilot::session::CopilotSession;
use crate::harnesstools::grok::Grok;
use crate::harnesstools::grok::session::GrokSession;
use crate::harnesstools::hermes::Hermes;
use crate::harnesstools::hermes::session::HermesSession;
use crate::harnesstools::kimi::Kimi;
use crate::harnesstools::kimi::session::KimiSession;
use crate::harnesstools::kiro::Kiro;
use crate::harnesstools::kiro::session::KiroSession;
use crate::harnesstools::opencode::Opencode;
use crate::harnesstools::pi::Pi;
use crate::harnesstools::pi::session::PiSession;
use crate::harnesstools::rehydrate::testing;
use crate::harnesstools::session::{Session, SessionId, ToolCallId, ToolResult, ToolUse};
use crate::harnesstools::vibe::Vibe;
use crate::harnesstools::vibe::session::VibeSession;
use crate::harnesstools::{
    antigravity, ccode, codex, copilot, grok, hermes, kiro, opencode, pi, vibe,
};
use crate::path::PathBufExt as _;
use crate::sync::BlockingPool;

pub const ANTIGRAVITY: AnyHarness = AnyHarness::Antigravity(Antigravity);
pub const CLAUDE: AnyHarness = AnyHarness::ClaudeCode(Ccode);
pub const CODEX: AnyHarness = AnyHarness::Codex(Codex);
pub const COPILOT: AnyHarness = AnyHarness::Copilot(Copilot);
pub const GROK: AnyHarness = AnyHarness::Grok(Grok);
pub const HERMES: AnyHarness = AnyHarness::Hermes(Hermes);
pub const KIMI: AnyHarness = AnyHarness::Kimi(Kimi);
pub const KIRO: AnyHarness = AnyHarness::Kiro(Kiro);
pub const OPENCODE: AnyHarness = AnyHarness::Opencode(Opencode);
pub const PI: AnyHarness = AnyHarness::Pi(Pi::PI);
pub const VIBE: AnyHarness = AnyHarness::Vibe(Vibe);
/// The original's atuin id, as the picker passes it.
const ATUIN_ID: &str = "01a0d147e7457ae280000123456789ab";

fn fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).joined("tests/fixtures").joined(path)
}

pub fn pool() -> BlockingPool {
    BlockingPool::new(NonZeroUsize::MIN)
}

/// A captured row of `m`, keyed on its own id (or its place, for a line without one).
fn row_of<M: Message>(n: usize, m: &M) -> RehydrateMessage {
    RehydrateMessage {
        source_id: m.id().map_or_else(|| format!("line-{n}"), String::from),
        parent_source_id: m.parent_id().map(String::from),
        timestamp: m.timestamp().unwrap_or(Timestamp::UNIX_EPOCH),
        role: m.role(),
        content: m.content(),
        model: m.model(),
        provider: None,
        usage: m.usage(),
        stop_reason: m.stop_reason(),
        turn_id: m.turn_id(),
        cwd: m.cwd(),
        git_branch: m.git_branch(),
    }
}

pub fn rows_of<M: Message>(messages: &[M]) -> Vec<RehydrateMessage> {
    messages.iter().enumerate().map(|(n, m)| row_of(n, m)).collect()
}

fn session_of(id: &str, messages: Vec<RehydrateMessage>) -> RehydrateSession {
    RehydrateSession {
        id: id.to_owned(),
        title: Some("fix the flaky test".to_owned()),
        cwd: std::env::temp_dir(),
        original_cwd: Some(PathBuf::from("/work/proj")),
        git_branch: Some("main".to_owned()),
        model: Some("some-model".to_owned()),
        started_at: messages.iter().map(|m| m.timestamp).min().unwrap_or(Timestamp::UNIX_EPOCH),
        messages,
        fork_of: None,
    }
}

/// A real session recorded by `source`, as capture holds it (with `threads.capture_tools` on).
pub async fn recorded(source: AnyHarness) -> RehydrateSession {
    let mut session = read(source).await;
    session.messages = testing::synced_as(session.messages, true);
    session
}

/// A real session recorded by `source`, as its harness wrote it.
async fn read(source: AnyHarness) -> RehydrateSession {
    match source {
        AnyHarness::Amp(_) => unreachable!("Amp keeps no transcript to read"),
        AnyHarness::Antigravity(_) => {
            let id = "c5efc5c4-6406-4ebd-9d32-2f4e90314063";
            let lines: Vec<_> = AntigravitySession::open(
                SessionId::from(id.to_owned()),
                fixture(&format!(
                    "antigravity/brain/{id}/.system_generated/logs/transcript_full.jsonl"
                )),
                pool(),
            )
            .read()
            .try_collect()
            .await
            .unwrap();
            session_of(id, rows_of(&lines))
        }
        AnyHarness::Kimi(_) => {
            let id = "session_5c1d2e3f-4a5b-4c6d-8e7f-0a1b2c3d4e5f";
            let path = fixture("kimi/wire.jsonl");
            let session = KimiSession::open(SessionId::from(id.to_owned()), path, pool());
            let lines: Vec<_> = session.read().try_collect().await.unwrap();
            session_of(id, rows_of(&lines))
        }
        AnyHarness::Vibe(_) => {
            let root = vibe::session::tests::fixture_root();
            let dir = root.join("unified").joined(vibe::session::tests::FIXTURE_ID);
            let session = VibeSession::open(&root, dir, pool()).unwrap();
            let lines: Vec<_> = session.read().try_collect().await.unwrap();
            session_of(vibe::session::tests::FIXTURE_ID, rows_of(&lines))
        }
        AnyHarness::Hermes(_) => {
            let dir = tempfile::tempdir().unwrap();
            let db = hermes::session::tests::probe_store(dir.path()).await;
            let id = hermes::session::tests::TOOL_ERROR;
            let lines: Vec<_> = HermesSession::open(SessionId::from(id.to_owned()), &db)
                .read()
                .try_collect()
                .await
                .unwrap();
            session_of(id, rows_of(&lines))
        }
        AnyHarness::Kiro(_) => {
            let id = "sess_7c362b91-6e72-4c10-be1f-76a31a8d5f48";
            let lines: Vec<_> = KiroSession::open(
                SessionId::from(id.to_owned()),
                fixture("kiro/resumed.jsonl"),
                pool(),
            )
            .read()
            .try_collect()
            .await
            .unwrap();
            session_of(id, rows_of(&lines))
        }
        AnyHarness::Copilot(_) => {
            let id = "8623b9dc-b2aa-40dc-a8ce-1f3738d4d4db";
            let lines: Vec<_> = CopilotSession::open(
                SessionId::from(id.to_owned()),
                fixture("copilot/task-and-edit.jsonl"),
                pool(),
            )
            .read()
            .try_collect()
            .await
            .unwrap();
            session_of(id, rows_of(&lines))
        }
        AnyHarness::ClaudeCode(_) => {
            let text = std::fs::read_to_string(fixture("ccode/session1.jsonl")).unwrap();
            let lines: Vec<CcodeMessage> =
                text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
            session_of("4bd6b5bd-7d34-4a39-a2d6-2e6f6a6c0b1d", rows_of(&lines))
        }
        AnyHarness::Codex(_) => {
            let id = "019a0d14-f276-77d3-b955-89d5b0151306";
            let lines: Vec<_> = CodexSession::open(
                SessionId::from(id.to_owned()),
                fixture("codex/session1.jsonl"),
                pool(),
            )
            .read()
            .try_collect()
            .await
            .unwrap();
            session_of(id, rows_of(&lines))
        }
        AnyHarness::Opencode(_) => {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("opencode.db");
            let id = opencode::rehydrate::tests::load_projection(&db).await;
            let mut rows = opencode::rehydrate::tests::captured(&db).await;
            // The fixture calls no tools: add calls as capture reads opencode's tool parts, a
            // call with its result, into its first answer.
            let at = rows.iter().position(|r| r.role == Role::Assistant).unwrap();
            for (n, (tool, input)) in [
                ("bash", json!({"command": "bun test", "description": "Run the tests"})),
                ("read", json!({"filePath": "/work/proj/src/index.ts"})),
            ]
            .into_iter()
            .enumerate()
            {
                let mut call = rows[at].clone();
                call.source_id = format!("prt_tool{n}");
                call.content = vec![
                    Content::ToolUse(ToolUse {
                        id: ToolCallId::from(format!("toolu_{n}")),
                        name: tool.to_owned(),
                        input,
                    }),
                    Content::ToolResult(ToolResult {
                        call: ToolCallId::from(format!("toolu_{n}")),
                        output: json!("12 pass"),
                        error: false,
                    }),
                ];
                rows.insert(at + 1 + n, call);
            }
            session_of(&id, rows)
        }
        AnyHarness::Pi(_) => {
            let id = "372bddb6-5d16-1553-fe79-3ffc84a47b20";
            let lines: Vec<_> = PiSession::open(
                SessionId::from(id.to_owned()),
                fixture("pi/session1.jsonl"),
                pool(),
            )
            .read()
            .try_collect()
            .await
            .unwrap();
            session_of(id, rows_of(&lines))
        }
        AnyHarness::Grok(_) => {
            let id = "01a18a39-82d5-7fc1-ae65-177c81cb02ff";
            let lines: Vec<_> = GrokSession::open(
                SessionId::from(id.to_owned()),
                fixture("grok/01a18a39-82d5-7fc1-ae65-177c81cb02ff/chat_history.jsonl"),
                pool(),
            )
            .read()
            .try_collect()
            .await
            .unwrap();
            session_of(id, rows_of(&lines))
        }
    }
}

/// The session id, and every row id, is one the target's writer takes, in the target's format.
fn assert_ids(target: AnyHarness, session: &RehydrateSession) {
    let id = &session.id;
    let uuid = |s: &str| Uuid::parse_str(s).is_ok();
    match target {
        AnyHarness::Amp(_) | AnyHarness::Kimi(_) => unreachable!("atuin writes no such sessions"),
        // `YYYYMMDD_HHMMSS_<6 hex>`, as Hermes names a session it starts.
        AnyHarness::Hermes(_) => {
            let parts: Vec<&str> = id.split('_').collect();
            let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
            assert!(
                parts.len() == 3
                    && digits(parts[0], 8)
                    && digits(parts[1], 6)
                    && parts[2].len() == 6
                    && parts[2].bytes().all(|b| b.is_ascii_hexdigit()),
                "{id}"
            );
        }
        AnyHarness::Kiro(_) => assert!(uuid(id.strip_prefix("sess_").unwrap_or(id)), "{id}"),
        AnyHarness::Antigravity(_)
        | AnyHarness::ClaudeCode(_)
        | AnyHarness::Copilot(_)
        | AnyHarness::Vibe(_) => {
            assert!(uuid(id), "{id}");
        }
        AnyHarness::Codex(_) | AnyHarness::Grok(_) => {
            assert_eq!(Uuid::parse_str(id).unwrap().get_version_num(), 7);
        }
        AnyHarness::Pi(_) => assert_eq!(Uuid::parse_str(id).unwrap().get_version_num(), 7),
        AnyHarness::Opencode(_) => {
            let rest = id.strip_prefix("ses_").unwrap();
            assert_eq!(rest.len(), 26, "{id}");
            assert!(rest[..12].chars().all(|c| c.is_ascii_hexdigit()));
            assert!(rest[12..].chars().all(|c| c.is_ascii_alphanumeric()));
        }
    }
    let mut seen = HashSet::new();
    for m in &session.messages {
        let id = m.source_id.as_str();
        assert!(seen.insert(id), "{id} is used twice");
        match target {
            AnyHarness::Amp(_) | AnyHarness::Kimi(_) => {
                unreachable!("atuin writes no such sessions")
            }
            AnyHarness::Hermes(_) => {
                assert!(id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()), "{id}");
            }
            AnyHarness::Antigravity(_)
            | AnyHarness::ClaudeCode(_)
            | AnyHarness::Copilot(_)
            | AnyHarness::Grok(_)
            | AnyHarness::Kiro(_)
            | AnyHarness::Vibe(_) => assert!(uuid(id), "{id}"),
            AnyHarness::Codex(_) => assert!(id.starts_with("syn-"), "{id}"),
            AnyHarness::Opencode(_) => {
                assert!(id.starts_with("prt_") && id.len() == 30, "{id}");
            }
            AnyHarness::Pi(_) => {
                assert!(id.len() == 8 && id.chars().all(|c| c.is_ascii_hexdigit()), "{id}");
            }
        }
    }
    // Rows sort by id in time order where the target orders by id.
    if matches!(target, AnyHarness::Opencode(_)) {
        let ids: Vec<&str> = session.messages.iter().map(|m| m.source_id.as_str()).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(ids, sorted);
    }
}

/// A tool name or call id every model API takes.
fn api_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The marker first, then user and assistant turns in turn, user first and assistant last; the
/// user's turns text, the assistant's text and calls, each call answered by its result in the
/// rows the target writes them in; nothing reasoning.
fn assert_shape(target: AnyHarness, source: AnyHarness, original: &str, s: &RehydrateSession) {
    // A line of the harness's own, or the first block of pi's and Hermes's first prompt.
    let (marker, rows) = match target {
        AnyHarness::Pi(_) | AnyHarness::Hermes(_) => (&s.messages[0], s.messages.as_slice()),
        _ => s.messages.split_first().expect("a marker"),
    };
    let [Content::Text(text), ..] = marker.content.as_slice() else {
        panic!("the marker is text: {marker:?}");
    };
    assert!(text.lines().next().unwrap().contains(ATUIN_ID), "{text}");
    let (harness, id) = continued_from(text).unwrap();
    assert_eq!((harness.name(), id), (source.name(), original));
    let linked = continued_from_row(marker);
    assert_eq!(linked, Some((source.name(), original.to_owned())));
    if !matches!(target, AnyHarness::Pi(_) | AnyHarness::Hermes(_)) {
        assert_eq!(marker.role, Role::System);
    }

    // The user's turns and the assistant's (its calls' results included) alternate.
    let mut sides: Vec<Role> = rows
        .iter()
        .map(|m| match m.role {
            Role::User => Role::User,
            Role::Assistant | Role::Tool => Role::Assistant,
            ref other => panic!("a {other:?} row: {m:?}"),
        })
        .collect();
    sides.dedup();
    assert!(
        sides.len() >= 2 && sides.len().is_multiple_of(2),
        "user first, assistant last: {sides:?}"
    );
    assert!(sides.iter().step_by(2).all(|r| *r == Role::User), "{sides:?}");

    let mut calls = HashSet::new();
    let mut patched = Vec::new();
    for (n, m) in rows.iter().enumerate() {
        assert!(!m.content.is_empty(), "row {n} is empty");
        assert!(m.usage.is_none() && m.model.is_none());
        // opencode's rows name their step, so each is a message of its own.
        let step = m.turn_id.as_deref().is_some_and(|t| t.starts_with("step-"));
        let opencode = matches!(target, AnyHarness::Opencode(_)) && m.role == Role::Assistant;
        assert!(
            if opencode {
                step
            } else {
                m.turn_id.is_none()
            },
            "row {n}: {:?}",
            m.turn_id
        );
        for c in &m.content {
            match c {
                Content::Text(t) => assert!(!t.trim().is_empty(), "row {n}"),
                Content::ToolUse(call) => {
                    assert_eq!(m.role, Role::Assistant);
                    assert!(api_name(&call.name) && api_name(call.id.as_ref()), "{call:?}");
                    assert!(calls.insert(call.id.as_ref()), "{} is called twice", call.id);
                }
                Content::ToolResult(_) => {}
                Content::Patch(patch) => patched.push(patch.call.to_string()),
                other => panic!("row {n} holds {other:?}"),
            }
        }
        if m.role == Role::User {
            assert!(m.content.iter().all(|c| matches!(c, Content::Text(_))), "{m:?}");
        }
    }
    // Each call is answered where the target's API wants its result.
    let ids = |m: &RehydrateMessage, results: bool| -> Vec<String> {
        m.content
            .iter()
            .filter_map(|c| match c {
                Content::ToolUse(u) if !results => Some(u.id.to_string()),
                Content::ToolResult(r) if results => Some(r.call.to_string()),
                _ => None,
            })
            .collect()
    };
    for (n, m) in rows.iter().enumerate() {
        let called = ids(m, false);
        if called.is_empty() {
            continue;
        }
        let answered: Vec<String> = match target {
            AnyHarness::Amp(_) | AnyHarness::Kimi(_) => {
                unreachable!("atuin writes no such sessions")
            }
            // A message of calls, then one of their results.
            AnyHarness::ClaudeCode(_) => ids(&rows[n + 1], true),
            // A message of calls, then a result each.
            AnyHarness::Antigravity(_)
            | AnyHarness::Grok(_)
            | AnyHarness::Hermes(_)
            | AnyHarness::Pi(_)
            | AnyHarness::Copilot(_)
            | AnyHarness::Vibe(_) => rows[n + 1..=n + called.len()]
                .iter()
                .flat_map(|r| {
                    assert_eq!(r.role, Role::Tool);
                    ids(r, true)
                })
                .collect(),
            // A row per call, then its result's.
            AnyHarness::Codex(_) | AnyHarness::Kiro(_) => {
                assert_eq!(m.content.len(), 1, "{m:?}");
                ids(&rows[n + 1], true)
            }
            // A part per call, holding its result.
            AnyHarness::Opencode(_) => ids(m, true),
        };
        assert_eq!(answered, called, "row {n}'s calls are answered");
    }
    let results: usize = rows.iter().map(|m| ids(m, true).len()).sum();
    assert_eq!(results, calls.len(), "every result answers a call");
    // A carried call's changes go with it, but to Kiro and Hermes, which keep none.
    let answered: HashSet<String> = rows.iter().flat_map(|m| ids(m, true)).collect();
    assert!(patched.iter().all(|call| answered.contains(call)), "{patched:?}");
    assert!(!matches!(target, AnyHarness::Kiro(_) | AnyHarness::Hermes(_)) || patched.is_empty());

    let times: Vec<_> = s.messages.iter().map(|m| m.timestamp).collect();
    assert!(times.windows(2).all(|w| w[0] < w[1]), "every row after the one before");
    assert_eq!(s.model, None);
}

/// Every source into every other target: fresh ids in the target's format, calls carried over
/// as calls (or notes, those it can't carry), and a conversation of the shape every API takes.
#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_pair_continues_in_the_targets_shape(
    #[values(ANTIGRAVITY, CLAUDE, CODEX, COPILOT, GROK, HERMES, KIMI, KIRO, OPENCODE, PI, VIBE)]
    source: AnyHarness,
    #[values(ANTIGRAVITY, CLAUDE, CODEX, COPILOT, GROK, HERMES, KIRO, OPENCODE, PI, VIBE)]
    target: AnyHarness,
) {
    if source.name() == target.name() {
        return;
    }
    let original = recorded(source).await;
    let count = |s: &RehydrateSession| {
        s.messages
            .iter()
            .flat_map(|m| &m.content)
            .filter(|c| matches!(c, Content::ToolUse(_)))
            .count()
    };
    let calls = count(&original);
    assert!(calls > 0, "the {} fixture calls tools", source.name());

    let continued =
        continue_in(source, &original, Some(ATUIN_ID), target, DEFAULT_MAX_BYTES).unwrap();
    assert_ids(target, &continued.session);
    assert_shape(target, source, &original.id, &continued.session);
    assert_ne!(continued.session.id, original.id);
    let carried = count(&continued.session);
    assert!(carried > 0, "the {} fixture's calls are carried", source.name());
    let patches = |s: &RehydrateSession| {
        s.messages
            .iter()
            .flat_map(|m| &m.content)
            .filter(|c| matches!(c, Content::Patch(_)))
            .count()
    };
    if patches(&original) > 0 && !matches!(target, AnyHarness::Kiro(_) | AnyHarness::Hermes(_)) {
        assert!(
            patches(&continued.session) > 0,
            "the {} fixture's patches are carried",
            source.name()
        );
    }
    assert_eq!(carried + continued.flattened.tool_calls, calls);
    let notes: usize = continued
        .session
        .messages
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .flat_map(|m| &m.content)
        .map(|c| match c {
            // A note repeated is written once, counted (` ×3`).
            Content::Text(t) => t
                .lines()
                .filter(|l| l.starts_with('['))
                .map(|l| l.rsplit_once(" ×").map_or(1, |(_, n)| n.parse::<usize>().unwrap()))
                .sum(),
            _ => 0,
        })
        .sum();
    let flattened = continued.flattened.tool_calls;
    assert!(notes >= flattened, "each call not carried is a note ({notes} < {flattened})");
}

/// The rows a continuation's transcript reads back as, through the target's own reader (the
/// one capture uses), and the session id it is filed under.
async fn written(target: AnyHarness, session: &RehydrateSession) -> Vec<RehydrateMessage> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let id = SessionId::from(session.id.clone());
    match target {
        AnyHarness::Antigravity(_) => {
            let lines = antigravity::rehydrate::tests::written(root, session).await;
            // The title row is the session's, no row of the continuation.
            rows_of(&lines)
                .into_iter()
                .filter(|r| r.role != Role::Other("atuin-title".into()))
                .collect()
        }
        AnyHarness::Amp(_) | AnyHarness::Kimi(_) => unreachable!("atuin writes no such sessions"),
        // Vibe imports the folder atuin writes, and the reader takes the rows atuin wrote to it
        // for the imported session's (see `vibe::rehydrate`).
        AnyHarness::Vibe(_) => {
            let folder = vibe::rehydrate::rehydrate(root, session).await.unwrap();
            assert_eq!(vibe::session::locate(root, &session.id), Some(folder.clone()));
            let transcript = std::fs::read_to_string(folder.join("messages.jsonl")).unwrap();
            let messages: Vec<Value> =
                transcript.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
            vibe::rehydrate::tests::assert_the_api_takes(&messages);
            let rows = vibe::session::read_written(&folder).unwrap();
            rows.into_iter().map(RehydrateMessage::from).collect()
        }
        AnyHarness::Hermes(_) => {
            let lines = hermes::rehydrate::tests::written(root, session).await;
            assert_eq!(
                hermes::session::locate(root, &session.id).await,
                Some(root.join("state.db"))
            );
            // The title row is the session's, no row of the continuation.
            rows_of(&lines)
                .into_iter()
                .filter(|r| r.role != Role::Other("atuin-title".into()))
                .collect()
        }
        AnyHarness::Kiro(_) => {
            let path = kiro::rehydrate::rehydrate_into(root, session).unwrap();
            let sessions = root.join("sessions");
            assert_eq!(kiro::session::locate(&sessions, &session.id), Some(path.clone()));
            let lines: Vec<_> =
                KiroSession::open(id, path, pool()).read().try_collect().await.unwrap();
            // The header's title row is the session's, no row of the continuation.
            rows_of(&lines).into_iter().filter(|r| !r.source_id.starts_with("syn-")).collect()
        }
        AnyHarness::Copilot(_) => {
            let path = copilot::rehydrate::rehydrate_into(root, session).unwrap();
            assert_eq!(copilot::session::locate(root, &session.id), Some(path.clone()));
            let lines: Vec<_> =
                CopilotSession::open(id, path, pool()).read().try_collect().await.unwrap();
            // The sidecar's title row is the session's, no row of the continuation.
            rows_of(&lines).into_iter().filter(|r| !r.source_id.starts_with("atuin-")).collect()
        }
        AnyHarness::ClaudeCode(_) => {
            let path = ccode::rehydrate::rehydrate_into(root, session).unwrap();
            assert_eq!(ccode::session::locate(root, &session.id), Some(path.clone()));
            ccode::rehydrate::tests::assert_the_api_takes(&ccode::rehydrate::tests::lines(&path));
            let lines: Vec<_> =
                CcodeSession::open(id, path, pool()).read().try_collect().await.unwrap();
            rows_of(&lines)
        }
        AnyHarness::Codex(_) => {
            let path = codex::rehydrate::write(root, session).unwrap();
            assert_eq!(codex::session::locate(root, &session.id), Some(path.clone()));
            let lines: Vec<_> =
                CodexSession::open(id, path, pool()).read().try_collect().await.unwrap();
            rows_of(&lines)
        }
        AnyHarness::Pi(_) => {
            let path = pi::rehydrate::rehydrate_into(
                pi::Flavour::Pi,
                root,
                &root.join("sessions"),
                session,
                None,
            )
            .unwrap();
            assert_eq!(pi::session::locate(root, &session.id), Some(path.clone()));
            let lines: Vec<_> =
                PiSession::open(id, path, pool()).read().try_collect().await.unwrap();
            rows_of(&lines)
        }
        AnyHarness::Opencode(_) => {
            use opencode::rehydrate::tests::{captured, database, opencode_import};
            let db = root.join("opencode.db");
            let mut conn = database(&db).await;
            let export = opencode::rehydrate::export(session);
            opencode_import(&mut conn, &export, "/here").await;
            sqlx::Connection::close(conn).await.unwrap();
            let rows = captured(&db).await;
            assert!(
                rows.iter().any(|r| r.source_id.starts_with(&format!("{}:", session.id))),
                "the session is opencode's under its id"
            );
            rows
        }
        AnyHarness::Grok(_) => {
            let sessions_dir = root.join("sessions");
            let path = grok::rehydrate::rehydrate_into(&sessions_dir, root, session).unwrap();
            assert_eq!(grok::session::locate(&sessions_dir, &session.id), Some(path.clone()));
            let lines: Vec<_> =
                GrokSession::open(id, path, pool()).read().try_collect().await.unwrap();
            rows_of(&lines)
        }
    }
}

/// What a transcript says and does, in order: role and text, merged where one role speaks
/// twice in a row (the marker is the user's turn, as every target sends it); each call, by its
/// id, name and input; each result, by the call it answers and its output; and the files each
/// call changed.
fn conversation(rows: &[RehydrateMessage]) -> Vec<(Role, String)> {
    let mut out: Vec<(Role, String)> = Vec::new();
    for r in rows {
        let role = match r.role {
            Role::Assistant => Role::Assistant,
            Role::Tool => Role::Tool,
            Role::User | Role::System | Role::Other(_) => Role::User,
        };
        for c in &r.content {
            match c {
                Content::Text(t) if !t.trim().is_empty() => match out.last_mut() {
                    Some((last, text)) if *last == role => {
                        text.push('\n');
                        text.push_str(t);
                    }
                    _ => out.push((role.clone(), t.clone())),
                },
                Content::Text(_) => {}
                Content::ToolUse(call) => {
                    let input = tools::object(&call.input)
                        .map_or_else(|| call.input.clone(), Value::Object);
                    out.push((Role::Assistant, format!("{} {}({input})", call.id, call.name)));
                }
                Content::ToolResult(result) => {
                    let output = tools::output_text(result);
                    out.push((Role::Tool, format!("{} -> {output}", result.call)));
                }
                Content::Patch(patch) => {
                    let files: Vec<&str> = patch.files.iter().map(|f| f.path.as_str()).collect();
                    out.push((Role::Tool, format!("{} changed {files:?}", patch.call)));
                }
                other => panic!("only text, calls and their changes are written: {other:?}"),
            }
        }
    }
    out
}

/// A continuation, written by the target's writer and read back by the target's reader (the
/// one live capture uses), is the new session, holds the same conversation, and its marker is
/// what capture links to the session it continues.
#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_target_reads_back_the_conversation_and_its_parent(
    // Kimi Code contributes a compaction summary and an undone turn.
    // Antigravity and Vibe bring reads, edits and commands. Codex brings calls that take text as
    // their input.
    #[values(ANTIGRAVITY, CODEX, KIMI, VIBE)] source: AnyHarness,
    #[values(ANTIGRAVITY, CLAUDE, CODEX, COPILOT, GROK, HERMES, KIRO, OPENCODE, PI, VIBE)]
    target: AnyHarness,
) {
    if source.name() == target.name() {
        return;
    }
    let original = recorded(source).await;
    let continued =
        continue_in(source, &original, Some(ATUIN_ID), target, DEFAULT_MAX_BYTES).unwrap().session;
    let rows = written(target, &continued).await;

    let expected = conversation(&continued.messages);
    let again = conversation(&rows);
    pretty_assertions::assert_eq!(again, expected);

    let parents: Vec<_> = rows.iter().filter_map(|r| continued_from_row(r)).collect();
    assert_eq!(parents, vec![(source.name(), original.id.clone())]);
}

/// [`continued_from_message`] over a read-back row.
fn continued_from_row(r: &RehydrateMessage) -> Option<(&'static str, String)> {
    struct Row(RehydrateMessage);
    impl Message for Row {
        fn id(&self) -> Option<crate::harnesstools::session::MessageId> {
            None
        }
        fn role(&self) -> Role {
            self.0.role.clone()
        }
        fn timestamp(&self) -> Option<Timestamp> {
            None
        }
        fn content(&self) -> Vec<Content> {
            self.0.content.clone()
        }
    }
    continued_from_message(&Row(r.clone())).map(|(h, id)| (h.name(), id))
}

fn msg(role: Role, content: Vec<Content>, at: i64) -> RehydrateMessage {
    RehydrateMessage {
        source_id: format!("r{at}"),
        parent_source_id: None,
        timestamp: Timestamp::from_second(at).unwrap(),
        role,
        content,
        model: Some("claude-opus-5".to_owned()),
        provider: None,
        usage: None,
        stop_reason: None,
        turn_id: None,
        cwd: None,
        git_branch: None,
    }
}

fn call(name: &str, input: Value) -> Content {
    Content::ToolUse(ToolUse {
        id: ToolCallId::from(format!("call-{name}")),
        name: name.to_owned(),
        input,
    })
}

fn result(output: &str) -> Content {
    Content::ToolResult(ToolResult {
        call: ToolCallId::from("c".to_owned()),
        output: json!(output),
        error: false,
    })
}

fn text(t: &str) -> Content {
    Content::Text(t.to_owned())
}

/// Tool rows go, calls become notes of their input and never their output, reasoning goes, and
/// what is left of one role in a row is one turn.
/// Claude Code's away recap is for the user coming back: no turn of the conversation.
#[rstest]
fn an_away_recap_is_not_carried_over() {
    let recap = Role::Other("away_summary".into());
    let original = session_of("orig", vec![
        msg(Role::User, vec![text("fix the flaky test")], 1),
        msg(Role::Assistant, vec![text("Fixed.")], 2),
        msg(recap, vec![Content::Summary("You fixed the flaky test.".into())], 3),
    ]);
    let c = continue_at(CLAUDE, &original, None, CODEX, DEFAULT_MAX_BYTES, Timestamp::UNIX_EPOCH)
        .unwrap();
    let said: Vec<(Role, Vec<Content>)> =
        c.session.messages[1..].iter().map(|m| (m.role.clone(), m.content.clone())).collect();
    assert_eq!(said, vec![
        (Role::User, vec![text("fix the flaky test")]),
        (Role::Assistant, vec![text("Fixed.")]),
    ]);
}

#[rstest]
fn calls_become_notes_and_turns_merge() {
    let original = session_of("orig", vec![
        msg(Role::System, vec![text("<environment_context>cwd</environment_context>")], 1),
        msg(Role::User, vec![text("fix the flaky test")], 2),
        msg(Role::Assistant, vec![Content::ReasoningSummary { tokens: Some(40) }], 3),
        msg(
            Role::Assistant,
            vec![
                text("Looking."),
                call(
                    "Bash",
                    json!({"command": "cargo test -p atuin-client", "description": "run"}),
                ),
            ],
            4,
        ),
        msg(Role::Tool, vec![result("SECRET OUTPUT: 3 passed")], 5),
        msg(
            Role::Assistant,
            vec![call(
                "Edit",
                json!({"file_path": "src/store.rs", "old_string": "a", "new_string": "b"}),
            )],
            6,
        ),
        msg(Role::Tool, vec![result("SECRET OUTPUT: edited")], 7),
        msg(Role::User, vec![result("SECRET OUTPUT: rejected"), text("no, the other one")], 8),
        msg(Role::User, vec![text("and hurry")], 9),
        msg(Role::Assistant, vec![Content::Error("overloaded_error: Overloaded".into())], 10),
        msg(Role::System, vec![Content::Summary("We fixed the store.".into())], 11),
    ]);
    let c = continue_at(CLAUDE, &original, None, CODEX, DEFAULT_MAX_BYTES, Timestamp::UNIX_EPOCH)
        .unwrap();
    assert_eq!(c.flattened, Flattened {
        tool_calls: 2,
        tool_results: 3,
    });
    assert_eq!(c.flattened.summary(), "2 tool calls become notes");
    let turns: Vec<(Role, String)> = c.session.messages[1..]
        .iter()
        .map(|m| match m.content.as_slice() {
            [Content::Text(t)] => (m.role.clone(), t.clone()),
            other => panic!("{other:?}"),
        })
        .collect();
    pretty_assertions::assert_eq!(turns, vec![
        (Role::User, "fix the flaky test".to_owned()),
        (
            Role::Assistant,
            "Looking.\n\n[ran `cargo test -p atuin-client`]\n[edited `src/store.rs`]".to_owned()
        ),
        (Role::User, "no, the other one\n\nand hurry".to_owned()),
        (Role::Assistant, "[error: overloaded_error: Overloaded]".to_owned()),
        (Role::User, "[Summary of the earlier conversation]\nWe fixed the store.".to_owned()),
        (Role::Assistant, "[the original session ended before a reply to this]".to_owned()),
    ]);
    let everything = format!("{:?}", c.session);
    assert!(!everything.contains("SECRET OUTPUT"), "no tool output is carried over");
    assert!(!everything.contains("environment_context"), "nor the source's own context");
}

/// The continuation's turns past its marker, each one text.
fn texts(c: &Continuation) -> Vec<(Role, String)> {
    c.session.messages[1..]
        .iter()
        .map(|m| match m.content.as_slice() {
            [Content::Text(t)] => (m.role.clone(), t.clone()),
            other => panic!("{other:?}"),
        })
        .collect()
}

/// A compaction whose summary couldn't be read (Codex's, compacted by the API) left the model
/// only what came after it: the continuation starts there, saying so, with the prompts before
/// it, as Codex goes on. An empty summary of another kind (opencode's, of a compaction that
/// stopped) is no such cut.
#[rstest]
fn an_unreadable_compaction_starts_the_conversation() {
    let original = session_of("orig", vec![
        msg(Role::User, vec![text("first, a long task")], 1),
        msg(Role::Assistant, vec![call("exec_command", Value::Null)], 2),
        msg(Role::System, vec![Content::Summary(UNREADABLE_SUMMARY.to_owned())], 3),
        msg(Role::User, vec![text("then this")], 4),
        msg(Role::System, vec![Content::Summary(UNREADABLE_SUMMARY.to_owned())], 5),
        msg(Role::User, vec![text("and now this")], 6),
        msg(Role::System, vec![Content::Summary(String::new())], 7),
        msg(Role::Assistant, vec![text("Done.")], 8),
    ]);
    let c = continue_at(CODEX, &original, None, CLAUDE, DEFAULT_MAX_BYTES, Timestamp::UNIX_EPOCH)
        .unwrap();
    assert_eq!(c.flattened, Flattened::default());
    pretty_assertions::assert_eq!(texts(&c), vec![
        (Role::User, format!("{COMPACTED}\n\nfirst, a long task\n\nthen this\n\nand now this")),
        (Role::Assistant, "Done.".to_owned()),
    ]);
}

/// The prompts carried over a cut leave out an earlier pi continuation's marker too.
#[rstest]
fn the_prompts_before_a_cut_leave_out_a_marker() {
    let old = marker_text(CLAUDE, "4bd6b5bd-7d34-4a39-a2d6-2e6f6a6c0b1d", Some(ATUIN_ID));
    let original = session_of("orig", vec![
        msg(Role::User, vec![text(&old), text("first, a long task")], 1),
        msg(Role::System, vec![Content::Summary(UNREADABLE_SUMMARY.to_owned())], 2),
        msg(Role::User, vec![text("and now this")], 3),
        msg(Role::Assistant, vec![text("Done.")], 4),
    ]);
    let c =
        continue_at(PI, &original, None, CLAUDE, DEFAULT_MAX_BYTES, Timestamp::UNIX_EPOCH).unwrap();
    pretty_assertions::assert_eq!(texts(&c), vec![
        (Role::User, format!("{COMPACTED}\n\nfirst, a long task\n\nand now this")),
        (Role::Assistant, "Done.".to_owned()),
    ]);
}

/// A conversation that says more than a continuation carries starts at the prompt its last part
/// does, saying so, with the last summary and the latest prompts before it.
#[rstest]
#[case::no_summary(None, None, "")]
#[case::before_the_cut(Some(2), None, "[Summary of the earlier conversation]\nsummary at 2\n\n")]
#[case::the_last_one(Some(1), Some(3), "[Summary of the earlier conversation]\nsummary at 3\n\n")]
#[case::a_later_one_stands_for_it(Some(2), Some(5), "")]
fn a_long_conversation_starts_where_it_fits(
    #[case] first: Option<i64>,
    #[case] second: Option<i64>,
    #[case] carried: &str,
) {
    let big = "x".repeat(DEFAULT_MAX_BYTES / 2 / 3);
    let mut rows = Vec::new();
    for n in 0..6 {
        if first == Some(n) || second == Some(n) {
            let summary = Content::Summary(format!("summary at {n}"));
            rows.push(msg(Role::System, vec![summary], 3 * n));
        }
        rows.push(msg(Role::User, vec![text(&format!("prompt {n}"))], 3 * n + 1));
        rows.push(msg(Role::Assistant, vec![text(&big)], 3 * n + 2));
    }
    let original = session_of("orig", rows);
    let c = continue_at(CODEX, &original, None, CLAUDE, DEFAULT_MAX_BYTES, Timestamp::UNIX_EPOCH)
        .unwrap();
    let turns = texts(&c);
    // The last two turns fit; the third from last would not.
    assert_eq!(turns.len(), 4, "{turns:.200?}");
    assert_eq!(
        turns[0].1,
        format!("{TOO_LONG}\n\n{carried}prompt 0\n\nprompt 1\n\nprompt 2\n\nprompt 3\n\nprompt 4")
    );
    assert!(turns[2].1.ends_with("prompt 5"));
}

/// A limit above the conversation's size, or none (zero), carries all of it.
#[rstest]
#[case::raised(DEFAULT_MAX_BYTES * 3)]
#[case::unbounded(0)]
fn a_larger_limit_carries_the_whole_conversation(#[case] max_bytes: usize) {
    let big = "x".repeat(DEFAULT_MAX_BYTES / 2 / 3);
    let mut rows = Vec::new();
    for n in 0..6 {
        rows.push(msg(Role::User, vec![text(&format!("prompt {n}"))], 2 * n));
        rows.push(msg(Role::Assistant, vec![text(&big)], 2 * n + 1));
    }
    let original = session_of("orig", rows);
    let c = continue_in(CODEX, &original, None, CLAUDE, max_bytes).unwrap();
    assert_eq!(texts(&c), conversation(&original.messages));
}

/// Calls whose results don't fit become notes, the oldest first, even within one turn: all that
/// was said is carried over, and the continuation stays within what it carries.
#[rstest]
fn the_oldest_calls_of_a_long_session_become_notes() {
    let mut rows = vec![msg(Role::User, vec![text("a long task")], 0)];
    for n in 0..8 {
        let id = ToolCallId::from(format!("c{n}"));
        let call = Content::ToolUse(ToolUse {
            id: id.clone(),
            name: "Bash".to_owned(),
            input: json!({"command": format!("step {n}")}),
        });
        let result = Content::ToolResult(ToolResult {
            call: id,
            output: json!("x".repeat(DEFAULT_MAX_BYTES / 4)),
            error: false,
        });
        rows.push(msg(Role::Assistant, vec![text(&format!("reply {n}")), call], 2 * n + 1));
        rows.push(msg(Role::Tool, vec![result], 2 * n + 2));
    }
    rows.push(msg(Role::Assistant, vec![text("Done.")], 17));
    let original = session_of("orig", rows);
    let c = continue_at(CLAUDE, &original, None, CODEX, DEFAULT_MAX_BYTES, Timestamp::UNIX_EPOCH)
        .unwrap();
    assert_eq!(c.flattened, Flattened {
        tool_calls: 5,
        tool_results: 5
    });
    let content = || c.session.messages.iter().flat_map(|m| &m.content);
    let said: Vec<&str> = content()
        .filter_map(|c| match c {
            Content::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let said = said.join("\n");
    for n in 0..8 {
        assert!(said.contains(&format!("reply {n}")), "{said}");
        assert_eq!(said.contains(&format!("[ran `step {n}`]")), n < 5, "{said}");
    }
    assert_eq!(content().filter(|c| matches!(c, Content::ToolResult(_))).count(), 3);
    assert!(
        content().map(|c| serde_json::to_string(c).unwrap().len()).sum::<usize>()
            <= DEFAULT_MAX_BYTES
    );
}

/// Calls made together whose inputs don't fit become notes, though their results would fit.
#[rstest]
fn calls_with_inputs_too_long_become_notes() {
    let ids = ["a", "b", "c"].map(|id| ToolCallId::from(id.to_owned()));
    let writes = ids.iter().map(|id| {
        Content::ToolUse(ToolUse {
            id: id.clone(),
            name: "Write".to_owned(),
            input: json!({"file_path": id.as_ref() as &str, "content": "x".repeat(DEFAULT_MAX_BYTES / 2)}),
        })
    });
    let results = ids.iter().map(|id| {
        Content::ToolResult(ToolResult {
            call: id.clone(),
            output: json!("ok"),
            error: false,
        })
    });
    let original = session_of("orig", vec![
        msg(Role::User, vec![text("write them")], 1),
        msg(Role::Assistant, writes.collect(), 2),
        msg(Role::Tool, results.collect(), 3),
        msg(Role::Assistant, vec![text("Done.")], 4),
    ]);
    let c = continue_at(CLAUDE, &original, None, CODEX, DEFAULT_MAX_BYTES, Timestamp::UNIX_EPOCH)
        .unwrap();
    assert_eq!(c.flattened, Flattened {
        tool_calls: 3,
        tool_results: 3
    });
    assert_eq!(texts(&c)[1].1, "[wrote `a`]\n[wrote `b`]\n[wrote `c`]\n\nDone.");
}

/// Calls captured without their input (all of them, now) say only what they did, and the same
/// note in a row is written once, counted.
#[rstest]
fn repeated_notes_are_counted() {
    let original = session_of("orig", vec![
        msg(Role::User, vec![text("why is the wal so large?")], 1),
        msg(Role::Assistant, vec![text("Looking."), call("exec_command", Value::Null)], 2),
        msg(Role::Assistant, vec![call("exec_command", Value::Null)], 3),
        msg(Role::Assistant, vec![call("exec_command", Value::Null)], 4),
        msg(Role::Assistant, vec![call("apply_patch", Value::Null)], 5),
        msg(Role::Assistant, vec![call("exec_command", Value::Null), text("It's sparse.")], 6),
    ]);
    let c = continue_in(CODEX, &original, None, CLAUDE, DEFAULT_MAX_BYTES).unwrap();
    let [Content::Text(reply)] = c.session.messages[2].content.as_slice() else {
        panic!("{:?}", c.session.messages[2]);
    };
    assert_eq!(
        reply,
        "Looking.\n\n[ran a shell command] ×3\n[applied a patch]\n[ran a shell command]\n\nIt's \
         sparse."
    );
    assert_eq!(c.flattened.tool_calls, 5);
}

/// A marker reads back as the harness and session it names, with the atuin id or without.
#[rstest]
#[case::claude(CLAUDE, "4bd6b5bd-7d34-4a39-a2d6-2e6f6a6c0b1d", Some(ATUIN_ID))]
#[case::opencode(OPENCODE, "ses_f2b627a90ffe3Kkao0Ukcp43QI", None)]
#[case::kimi_child(KIMI, "session_demo/agent-1", Some(ATUIN_ID))]
fn markers_read_back(#[case] source: AnyHarness, #[case] id: &str, #[case] atuin_id: Option<&str>) {
    let text = marker_text(source, id, atuin_id);
    let (harness, got) = continued_from(&text).unwrap();
    assert_eq!((harness.name(), got), (source.name(), id));
}

#[rstest]
fn a_marker_names_both_ids() {
    let text = marker_text(CLAUDE, "4bd6b5bd-7d34-4a39-a2d6-2e6f6a6c0b1d", Some(ATUIN_ID));
    assert_eq!(
        text.lines().next().unwrap(),
        "Continued from claude-code session 4bd6b5bd-7d34-4a39-a2d6-2e6f6a6c0b1d (atuin id \
         01a0d147e7457ae280000123456789ab) via atuin."
    );
}

#[rstest]
#[case::typed_prompt("please continue from claude-code session abc via atuin.")]
#[case::unknown_harness("Continued from cursor session abc via atuin.")]
#[case::kimi_path("Continued from kimi session session_demo/.. via atuin.")]
#[case::path_id("Continued from pi session ../x via atuin.")]
#[case::not_first_line("hello\nContinued from pi session abc via atuin.")]
#[case::unclosed_atuin_id("Continued from pi session abc (atuin id 01a0 via atuin.")]
#[case::other_aside("Continued from pi session abc (see notes) via atuin.")]
fn other_text_is_no_marker(#[case] text: &str) {
    assert!(continued_from(text).is_none());
}

/// A marker the user typed is no link: only a line the harness put in the turn itself is.
#[rstest]
fn a_typed_marker_is_no_link() {
    let marker = marker_text(CODEX, "019a0d14-f276-77d3-b955-89d5b0151306", Some(ATUIN_ID));
    let typed = msg(Role::User, vec![text(&marker)], 1);
    assert_eq!(continued_from_row(&typed), None);
    let later = msg(Role::User, vec![text("hi"), text(&marker)], 1);
    assert_eq!(continued_from_row(&later), None, "only a prompt's first block");
    let injected = msg(Role::System, vec![text(&marker)], 1);
    assert!(continued_from_row(&injected).is_some());
    // pi's: the first block of a prompt with more after it.
    let first_block = msg(Role::User, vec![text(&marker), text("fix it")], 1);
    assert!(continued_from_row(&first_block).is_some());
}

/// A prompt's first block is pi's marker only when it is the whole marker atuin writes: text
/// pasted with an image that merely starts like one (its first line alone, or more after it) is
/// no link.
#[rstest]
#[case::first_line_only(|m: &str| m.lines().next().unwrap().to_owned())]
#[case::more_after(|m: &str| format!("{m}\nand also this"))]
#[case::other_rest(|m: &str| format!("{}\nsomething else", m.lines().next().unwrap()))]
fn a_pasted_marker_is_no_link(#[case] paste: fn(&str) -> String) {
    let marker = marker_text(CODEX, "019a0d14-f276-77d3-b955-89d5b0151306", Some(ATUIN_ID));
    let image = Content::Other(json!({"type": "image"}));
    let pasted = msg(Role::User, vec![text(&paste(&marker)), image.clone()], 1);
    assert_eq!(continued_from_row(&pasted), None);
    let written = msg(Role::User, vec![text(&marker), image], 1);
    assert!(continued_from_row(&written).is_some());
}

/// Continuing a pi continuation again carries its conversation but not its marker, which named
/// the session it continued: the new session names only the one it continues. A prompt that
/// merely quotes a marker keeps it.
#[rstest]
fn a_continuations_marker_is_not_carried_on(#[values(CLAUDE, PI)] target: AnyHarness) {
    let old = marker_text(CLAUDE, "4bd6b5bd-7d34-4a39-a2d6-2e6f6a6c0b1d", Some(ATUIN_ID));
    let original = session_of("orig", vec![
        msg(Role::User, vec![text(&old), text("fix it")], 1),
        msg(Role::Assistant, vec![text("fixed")], 2),
        msg(Role::User, vec![text(&old)], 3),
        msg(Role::Assistant, vec![text("that's a marker")], 4),
    ]);
    let c = continue_in(PI, &original, None, target, DEFAULT_MAX_BYTES).unwrap();
    let said: Vec<&str> = c
        .session
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(said[0], marker_text(PI, "orig", None), "{said:#?}");
    assert!(said.iter().any(|t| t.starts_with("fix it")), "{said:#?}");
    // Only the quoted one is left.
    let old = said.iter().filter(|t| t.contains("4bd6b5bd")).count();
    assert_eq!(old, 1, "{said:#?}");
}

/// A session with nothing of the conversation in it can't be continued, in any harness: there
/// would be nothing to carry over, and in pi no prompt for the marker to ride on.
#[rstest]
#[case::no_messages(vec![])]
#[case::only_injected(vec![msg(Role::System, vec![text("You are a coding agent.")], 1)])]
#[case::only_blank(vec![msg(Role::User, vec![text("  ")], 1)])]
fn an_empty_session_is_not_continued(#[case] messages: Vec<RehydrateMessage>) {
    let original = session_of("orig", messages);
    let err = continue_in(CODEX, &original, Some(ATUIN_ID), PI, DEFAULT_MAX_BYTES).unwrap_err();
    assert_eq!(err.to_string(), "nothing to continue: the session has no messages");
    assert_eq!(flattened(&original, DEFAULT_MAX_BYTES), Err(NothingToContinue));
}

#[rstest]
fn a_conversation_opening_with_a_reply_gets_a_user_turn_first() {
    let original = session_of("orig", vec![msg(Role::Assistant, vec![text("hello")], 1)]);
    let c = continue_in(PI, &original, None, CLAUDE, DEFAULT_MAX_BYTES).unwrap();
    let roles: Vec<Role> = c.session.messages.iter().map(|m| m.role.clone()).collect();
    assert_eq!(roles, vec![Role::System, Role::User, Role::Assistant]);
}

/// Where the target keeps a tree, each row hangs from the one before; opencode finds a reply's
/// question itself.
#[rstest]
#[case(ANTIGRAVITY, true)]
#[case(CLAUDE, true)]
#[case(PI, true)]
#[case(CODEX, false)]
#[case(OPENCODE, false)]
fn rows_chain_where_the_target_keeps_a_tree(#[case] target: AnyHarness, #[case] tree: bool) {
    let original = session_of("orig", vec![
        msg(Role::User, vec![text("a")], 1),
        msg(Role::Assistant, vec![text("b")], 2),
    ]);
    let s = continue_in(CLAUDE, &original, None, target, DEFAULT_MAX_BYTES).unwrap().session;
    let parents: Vec<Option<&str>> =
        s.messages.iter().map(|m| m.parent_source_id.as_deref()).collect();
    if tree {
        let mut chain = vec![None];
        chain.extend(s.messages.iter().map(|m| Some(m.source_id.as_str())));
        chain.pop();
        assert_eq!(parents, chain);
        // The marker and the two turns; pi's marker is in its first prompt.
        let rows = if matches!(target, AnyHarness::Pi(_)) {
            2
        } else {
            3
        };
        assert_eq!(s.messages.len(), rows);
    } else {
        assert!(parents.iter().all(Option::is_none));
    }
}

#[rstest]
#[case(Flattened { tool_calls: 42, tool_results: 42 }, "42 tool calls become notes")]
#[case(Flattened { tool_calls: 1, tool_results: 1 }, "1 tool call becomes a note")]
#[case(Flattened { tool_calls: 0, tool_results: 2 }, "tool output dropped")]
#[case(Flattened::default(), "")]
fn summaries_are_short(#[case] flattened: Flattened, #[case] expected: &str) {
    assert_eq!(flattened.summary(), expected);
}

fn call_as(id: &str, name: &str, input: Value) -> Content {
    Content::ToolUse(ToolUse {
        id: ToolCallId::from(id.to_owned()),
        name: name.to_owned(),
        input,
    })
}

fn answer(id: &str, output: &str) -> Content {
    Content::ToolResult(ToolResult {
        call: ToolCallId::from(id.to_owned()),
        output: json!(output),
        error: false,
    })
}

/// Each row, briefly: its role and what it holds.
fn layout(s: &RehydrateSession) -> Vec<String> {
    s.messages
        .iter()
        .map(|m| {
            let content: Vec<String> = m
                .content
                .iter()
                .map(|c| match c {
                    Content::Text(t) if t.starts_with(MARKER_HEAD) => "marker".to_owned(),
                    Content::Text(t) => format!("{t:?}"),
                    Content::ToolUse(u) => format!("{}({})", u.name, u.id),
                    Content::ToolResult(r) => format!("{} -> {}", r.call, r.output),
                    other => format!("{other:?}"),
                })
                .collect();
            format!("{:?}: {}", m.role, content.join(", "))
        })
        .collect()
}

/// Calls captured with their input and output (`threads.capture_tools`) are carried over as calls, in
/// the rows the target writes them in, as the target's own tools where it has them.
#[rstest]
#[case::claude(CLAUDE, &[
    "System: marker",
    r#"User: "fix the flaky test""#,
    r#"Assistant: "Looking.", Bash(c1)"#,
    r#"Tool: c1 -> "1 failed""#,
    "Assistant: Edit(c2), mcp__atuin__history(c3)",
    r#"Tool: c2 -> "edited", c3 -> "cargo test""#,
    r#"Assistant: "Fixed.""#,
])]
#[case::codex(CODEX, &[
    "System: marker",
    r#"User: "fix the flaky test""#,
    r#"Assistant: "Looking.""#,
    "Assistant: exec_command(c1)",
    r#"Tool: c1 -> "1 failed""#,
    "Assistant: Edit(c2)",
    r#"Tool: c2 -> "edited""#,
    "Assistant: mcp__atuin__history(c3)",
    r#"Tool: c3 -> "cargo test""#,
    r#"Assistant: "Fixed.""#,
])]
#[case::opencode(OPENCODE, &[
    "System: marker",
    r#"User: "fix the flaky test""#,
    r#"Assistant: "Looking.""#,
    r#"Assistant: bash(c1), c1 -> "1 failed""#,
    r#"Assistant: edit(c2), c2 -> "edited""#,
    r#"Assistant: mcp__atuin__history(c3), c3 -> "cargo test""#,
    r#"Assistant: "Fixed.""#,
])]
#[case::pi(PI, &[
    r#"User: marker, "fix the flaky test""#,
    r#"Assistant: "Looking.", bash(c1)"#,
    r#"Tool: c1 -> "1 failed""#,
    "Assistant: edit(c2), mcp__atuin__history(c3)",
    r#"Tool: c2 -> "edited""#,
    r#"Tool: c3 -> "cargo test""#,
    r#"Assistant: "Fixed.""#,
])]
fn calls_carry_over_in_the_targets_rows(#[case] target: AnyHarness, #[case] want: &[&str]) {
    let original = session_of("orig", vec![
        msg(Role::User, vec![text("fix the flaky test")], 1),
        msg(
            Role::Assistant,
            vec![text("Looking."), call_as("c1", "Bash", json!({"command": "cargo test"}))],
            2,
        ),
        msg(Role::Tool, vec![answer("c1", "1 failed")], 3),
        msg(
            Role::Assistant,
            vec![
                call_as(
                    "c2",
                    "Edit",
                    json!({"file_path": "a.rs", "old_string": "a", "new_string": "b"}),
                ),
                call_as("c3", "mcp__atuin__history", json!({"query": "cargo"})),
            ],
            4,
        ),
        msg(Role::Tool, vec![answer("c2", "edited"), answer("c3", "cargo test")], 5),
        msg(Role::Assistant, vec![text("Fixed.")], 6),
    ]);
    let c = continue_in(CLAUDE, &original, None, target, DEFAULT_MAX_BYTES).unwrap();
    pretty_assertions::assert_eq!(layout(&c.session), want);
    assert_eq!(c.flattened, Flattened::default());
    assert_eq!(c.flattened.summary(), "");
}

/// Each step of a turn keeps the time of the row it was in, not the turn's start.
#[rstest]
fn steps_keep_their_original_times(#[values(CLAUDE, CODEX, OPENCODE)] target: AnyHarness) {
    let original = session_of("orig", vec![
        msg(Role::User, vec![text("fix the flaky test")], 10),
        msg(Role::Assistant, vec![call_as("c1", "Bash", json!({"command": "cargo test"}))], 20),
        msg(Role::Tool, vec![answer("c1", "1 failed")], 30),
        msg(Role::Assistant, vec![call_as("c2", "Read", json!({"file_path": "a.rs"}))], 40),
        msg(Role::Tool, vec![answer("c2", "fn a() {}")], 50),
        msg(Role::Assistant, vec![text("Fixed.")], 60),
    ]);
    let c = continue_in(CLAUDE, &original, None, target, DEFAULT_MAX_BYTES).unwrap();
    let times: Vec<_> = c.session.messages.iter().map(|m| m.timestamp).collect();
    for at in [20, 40, 60] {
        let at = Timestamp::from_second(at).unwrap();
        assert!(times.contains(&at), "a row at {at} in {times:?}");
    }
    assert!(times.windows(2).all(|w| w[0] < w[1]), "every row after the one before");
}

/// opencode writes each step of a turn as a message of its own, in order: its text, then its
/// calls with their results, the next step only once they are answered.
#[rstest]
fn opencode_writes_each_step_as_a_message() {
    let original = session_of("orig", vec![
        msg(Role::User, vec![text("fix the flaky test")], 1),
        msg(
            Role::Assistant,
            vec![text("Looking."), call_as("c1", "Bash", json!({"command": "cargo test"}))],
            2,
        ),
        msg(Role::Tool, vec![answer("c1", "1 failed")], 3),
        msg(
            Role::Assistant,
            vec![call_as(
                "c2",
                "Edit",
                json!({"file_path": "a.rs", "old_string": "a", "new_string": "b"}),
            )],
            4,
        ),
        msg(Role::Tool, vec![answer("c2", "edited")], 5),
        msg(Role::Assistant, vec![text("Fixed.")], 6),
    ]);
    let c = continue_in(CLAUDE, &original, None, OPENCODE, DEFAULT_MAX_BYTES).unwrap();
    let export = opencode::rehydrate::export(&c.session);
    let messages: Vec<Vec<String>> = export["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["info"]["role"] == "assistant")
        .map(|m| {
            m["parts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| match p["type"].as_str().unwrap() {
                    "text" => p["text"].as_str().unwrap().to_owned(),
                    "tool" => format!("{} → {}", p["tool"], p["state"]["output"]),
                    other => other.to_owned(),
                })
                .collect()
        })
        .collect();
    pretty_assertions::assert_eq!(messages, vec![
        vec!["Looking.".to_owned(), r#""bash" → "1 failed""#.to_owned()],
        vec![r#""edit" → "edited""#.to_owned()],
        vec!["Fixed.".to_owned()],
    ]);
}

/// What can't be carried as a call is a note: a call captured without its input, one never
/// answered, and a search the model's provider ran itself, whose results only it can read.
#[rstest]
fn calls_that_cant_be_carried_become_notes() {
    let original = session_of("orig", vec![
        msg(Role::User, vec![text("what changed?")], 1),
        msg(Role::Assistant, vec![call_as("c1", "Bash", Value::Null)], 2),
        msg(Role::Tool, vec![answer("c1", "SECRET")], 3),
        msg(Role::Assistant, vec![call_as("c2", "Read", json!({"file_path": "a.rs"}))], 4),
        msg(
            Role::Assistant,
            vec![
                call_as("c3", "web_search", json!({"query": "atuin"})),
                answer("c3", "ENCRYPTED"),
                text("Nothing much."),
            ],
            5,
        ),
    ]);
    let c = continue_in(CLAUDE, &original, None, OPENCODE, DEFAULT_MAX_BYTES).unwrap();
    pretty_assertions::assert_eq!(layout(&c.session), vec![
        "System: marker".to_owned(),
        r#"User: "what changed?""#.to_owned(),
        r#"Assistant: "[ran a shell command]\n[read `a.rs`]\n[searched the web for `atuin`]\n\nNothing much.""#.to_owned(),
    ]);
    assert_eq!(c.flattened, Flattened {
        tool_calls: 3,
        tool_results: 2,
    });
}

/// opencode answers calls in the assistant's own rows: its model calls (turn ids) still stay
/// steps of their own, each sent before the next was made. A session that stopped on its results
/// still ends on the assistant's turn.
#[rstest]
fn each_model_call_is_a_step_and_the_assistant_ends() {
    let row = |at, turn: &str, id: &str, name: &str| {
        let mut m = msg(
            Role::Assistant,
            vec![call_as(id, name, json!({"filePath": "a.rs"})), answer(id, "ok")],
            at,
        );
        m.turn_id = Some(format!("{turn}#1/2/0/0/0"));
        m
    };
    let original = session_of("orig", vec![
        msg(Role::User, vec![text("read it")], 1),
        row(2, "1700:opencode/big-pickle", "c1", "read"),
        row(3, "1701:opencode/big-pickle", "c2", "read"),
    ]);
    let c = continue_in(OPENCODE, &original, None, CLAUDE, DEFAULT_MAX_BYTES).unwrap();
    pretty_assertions::assert_eq!(layout(&c.session), vec![
        "System: marker",
        r#"User: "read it""#,
        "Assistant: Read(c1)",
        r#"Tool: c1 -> "ok""#,
        "Assistant: Read(c2)",
        r#"Tool: c2 -> "ok""#,
        r#"Assistant: "[the original session stopped here]""#,
    ]);
}
