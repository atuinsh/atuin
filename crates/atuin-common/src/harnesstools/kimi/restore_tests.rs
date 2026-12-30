use std::fs;

use jiff::Timestamp;
use rstest::{fixture, rstest};
use serde_json::Value;

use super::session::{KimiState, Reader};
use super::*;
use crate::env::MockEnv;
use crate::harnesstools::rehydrate::RehydrateMessage;
use crate::harnesstools::session::{Content, Message as _, Role, SessionId};

const ID: &str = "session_5c1d2e3f-4a5b-4c6d-8e7f-0a1b2c3d4e5f";
const LOG: &str = include_str!("../../../tests/fixtures/kimi/wire.jsonl");

#[fixture]
fn history() -> RehydrateSession {
    captured(21)
}

fn captured(lines: usize) -> RehydrateSession {
    capture(LOG.lines().take(lines))
}

fn capture<'a>(lines: impl Iterator<Item = &'a str>) -> RehydrateSession {
    let mut reader = Reader::new(SessionId::from(ID.to_owned()), KimiState::default());
    let messages = lines
        .flat_map(|line| reader.read(line.as_bytes()).unwrap())
        .map(|m| RehydrateMessage {
            source_id: m.id().unwrap().to_string(),
            parent_source_id: m.parent_id().map(|id| id.to_string()),
            timestamp: m.timestamp().unwrap_or(Timestamp::UNIX_EPOCH),
            role: m.role(),
            content: m.content(),
            model: m.model(),
            provider: m.provider(),
            usage: m.usage(),
            stop_reason: m.stop_reason(),
            turn_id: m.turn_id(),
            cwd: None,
            git_branch: None,
        })
        .collect();
    RehydrateSession {
        id: ID.into(),
        title: Some("stale title".into()),
        cwd: PathBuf::new(),
        original_cwd: None,
        git_branch: None,
        model: None,
        started_at: Timestamp::UNIX_EPOCH,
        messages,
        fork_of: None,
    }
}

#[rstest]
#[tokio::test]
async fn restores_without_a_store(mut history: RehydrateSession) {
    let dir = tempfile::tempdir().unwrap();
    history.cwd = dir.path().to_owned();
    let home = dir.path().join("kimi");
    let env = MockEnv::install();
    env.set("KIMI_CODE_HOME", &home);
    let restored = Kimi.rehydrate(&history).await.unwrap();
    assert_eq!(Kimi.locate(ID).await.as_ref(), Some(&restored.path));
    let wire = fs::read_to_string(&restored.path).unwrap();
    let mut reader =
        Reader::new(SessionId::from(ID.to_owned()), KimiState::read_for(&restored.path));
    let ids: Vec<_> = wire
        .lines()
        .flat_map(|s| reader.read(s.as_bytes()).unwrap())
        .map(|m| m.id().unwrap().to_string())
        .collect();
    assert_eq!(ids, [
        format!("atuin-meta-{ID}"),
        "msg_p0".into(),
        "aaaaaaaa-0000-4000-8000-0000000001p1".into(),
        "aaaaaaaa-0000-4000-8000-0000000001c0".into(),
        "aaaaaaaa-0000-4000-8000-0000000001c0-result".into(),
        "aaaaaaaa-0000-4000-8000-0000000001s1-end".into(),
        "aaaaaaaa-0000-4000-8000-0000000002p0".into(),
        "aaaaaaaa-0000-4000-8000-0000000002s2-end".into()
    ]);
    for forbidden in ["stale title", "permission", "Today's date", r#""think""#, "claude-opus"] {
        assert!(!wire.contains(forbidden), "{forbidden}");
    }
    assert!(wire.contains("test add") && wire.contains("tool.call"));
    let index = home.join("session_index.jsonl");
    let before = fs::read_to_string(&index).unwrap();
    let row: Value = serde_json::from_str(&before).unwrap();
    assert_eq!(row["sessionId"], ID);
    assert!(Kimi.rehydrate(&history).await.is_err());
    assert_eq!(fs::read_to_string(index).unwrap(), before);
    assert_eq!(fs::read_to_string(restored.path).unwrap(), wire);
    Kimi.fork(ID).await.unwrap();
}

#[rstest]
#[case(33, 1)]
#[case(48, 2)]
fn undo_keeps_only_surviving_turns(#[case] lines: usize, #[case] turns: usize) {
    let dir = tempfile::tempdir().unwrap();
    let mut session = captured(lines);
    session.cwd = dir.path().to_owned();
    session.messages.reverse();
    let restored = restore::write(&dir.path().join("kimi"), &session, false).unwrap();
    let wire = fs::read_to_string(restored.path).unwrap();
    assert!(!wire.contains("whole file") && !wire.contains("msg_p1"));
    let roles: Vec<_> = wire
        .lines()
        .filter_map(|line| {
            let row: Value = serde_json::from_str(line).unwrap();
            match row["type"].as_str()? {
                "context.append_message" => Some("user"),
                "context.append_loop_event" if row["event"]["type"] == "step.begin" => {
                    Some("assistant")
                }
                "context.append_loop_event" if row["event"]["type"] == "tool.result" => {
                    Some("tool")
                }
                _ => None,
            }
        })
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool", "assistant"].repeat(turns));
}

#[rstest]
#[case("ambiguous")]
#[case("missing")]
#[case("duplicate")]
#[case("unfinished")]
#[case("large")]
#[case("subagent")]
#[case("bad id")]
fn refuses_unsafe_history(#[case] problem: &str, mut history: RehydrateSession) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("kimi");
    match problem {
        "ambiguous" => {
            history = captured(48);
            history.messages.retain(|m| !m.source_id.starts_with(session::UNDO_PREFIX));
        }
        "missing" => {
            history.messages.remove(2);
        }
        "duplicate" => history.messages.push(history.messages[1].clone()),
        "unfinished" => history.messages.truncate(2),
        "large" => {
            history.messages[1].content = vec![Content::Text("x".repeat(1024 * 1024))];
        }
        "subagent" => history.id.push_str("/agent"),
        "bad id" => history.id = "session_../escape".into(),
        _ => unreachable!(),
    }
    history.cwd = dir.path().to_owned();
    assert!(restore::write(&home, &history, false).is_err());
    assert!(!home.join("sessions").exists());
}

#[rstest]
#[case("lock")]
#[case("project lock")]
#[case("partial")]
#[case("oversized")]
#[case("collision")]
#[case("deleted")]
#[case("other bucket")]
#[case("locked index")]
#[case("invalid catalog")]
#[case("hard link")]
fn conflicts_leave_no_registration(#[case] problem: &str, mut history: RehydrateSession) {
    // Windows offers no stable way to count a file's links.
    if cfg!(windows) && problem == "hard link" {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    history.cwd = home.to_owned();
    let index = home.join("session_index.jsonl");
    fs::write(&index, "").unwrap();
    match problem {
        "lock" => {
            fs::create_dir_all(home.join("locks/sessions")).unwrap();
            fs::write(home.join("locks/sessions").joined(format!("{ID}.lock")), "held").unwrap();
        }
        "project lock" => fs::create_dir(home.join(".projects-write-lock.lock")).unwrap(),
        "partial" => fs::write(&index, "{").unwrap(),
        "oversized" => {
            let file = fs::File::create(home.join("projects.json")).unwrap();
            file.set_len(32 * 1024 * 1024 + 1).unwrap();
        }
        "collision" | "deleted" => {
            let row = serde_json::json!({
                "sessionId":ID,"deleted":problem=="deleted","workDir":home,"sessionDir":home.join(ID)
            });
            fs::write(&index, format!("{row}\n")).unwrap();
        }
        "other bucket" => fs::create_dir_all(home.join("sessions/elsewhere").joined(ID)).unwrap(),
        "locked index" => {}
        "invalid catalog" => fs::write(home.join("projects.json"), "{}").unwrap(),
        "hard link" => fs::hard_link(&index, home.join("linked")).unwrap(),
        _ => unreachable!(),
    }
    let before = fs::read(&index).unwrap();
    let catalog = home.join("projects.json").metadata().ok().map(|m| m.len());
    // Windows locks are mandatory, so take the lock only once the index has been read.
    let held = (problem == "locked index").then(|| {
        let file = fs::File::open(&index).unwrap();
        file.try_lock().unwrap();
        file
    });
    assert!(restore::write(home, &history, false).is_err());
    drop(held);
    assert_eq!(fs::read(index).unwrap(), before);
    assert_eq!(home.join("projects.json").metadata().ok().map(|m| m.len()), catalog);
    assert!(session::locate(&home.join("sessions"), ID).is_none());
}

#[cfg(unix)]
#[rstest]
#[case("projects.json")]
#[case("sessions")]
#[case("locks")]
#[case(".projects-write-lock")]
#[case("config.toml")]
#[case("session_index.jsonl")]
#[case("sessions/other")]
fn refuses_links(#[case] name: &str, mut history: RehydrateSession) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(home.join(name).parent().unwrap()).unwrap();
    let outside = dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, home.join(name)).unwrap();
    history.cwd = dir.path().to_owned();
    assert!(restore::write(&home, &history, false).is_err());
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}

/// On macOS, `/tmp` and `/var` are links into `/private`.
#[cfg(unix)]
#[rstest]
fn follows_links_above_the_home(mut history: RehydrateSession) {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    history.cwd = link.clone();
    let restored = restore::write(&link.join("kimi"), &history, false).unwrap();
    assert!(restored.path.exists());
}

#[rstest]
#[case(true)]
#[case(false)]
fn preserves_unrelated_sessions(mut history: RehydrateSession, #[case] same: bool) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    history.cwd = home.to_owned();
    let config = "default_model = 'local'\napi_key = 'PRIVATE'";
    fs::write(home.join("config.toml"), config).unwrap();
    let first = restore::write(home, &history, false).unwrap();
    let bytes = fs::read(&first.path).unwrap();
    let index = home.join("session_index.jsonl");
    let before = fs::read_to_string(&index).unwrap();
    let other = tempfile::tempdir().unwrap();
    if !same {
        history.cwd = other.path().to_owned();
    }
    history.id = "session_second".into();
    history.messages[0].source_id = "atuin-meta-session_second".into();
    history.messages[1].parent_source_id = Some(history.messages[0].source_id.clone());
    let second = restore::write(home, &history, false).unwrap();
    let wire = fs::read_to_string(&second.path).unwrap();
    assert!(wire.contains(r#""modelAlias":"local""#) && !wire.contains("PRIVATE"));
    assert_eq!(fs::read_to_string(home.join("config.toml")).unwrap(), config);
    assert_eq!(first.path.ancestors().nth(4) == second.path.ancestors().nth(4), same);
    assert_eq!(fs::read(first.path).unwrap(), bytes);
    let after = fs::read_to_string(index).unwrap();
    assert!(after.starts_with(&before));
    assert_eq!(after.lines().count(), 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for path in second.path.ancestors().take(4) {
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
    }
}

#[rstest]
#[case("/work/My Repo", "wd_my-repo_7e8fbf89b5e3")]
#[case("/", "wd_workspace_e3b0c44298fc")]
fn native_workspace_key(#[case] cwd: &str, #[case] expected: &str) {
    assert_eq!(restore::workspace_key(cwd), expected);
}

#[rstest]
fn simultaneous_restores_publish_once(mut history: RehydrateSession) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    history.cwd = home.to_owned();
    let barrier = std::sync::Barrier::new(2);
    let run = || {
        barrier.wait();
        restore::write(home, &history, false).is_ok()
    };
    std::thread::scope(|scope| {
        let other = scope.spawn(run);
        assert_ne!(run(), other.join().unwrap());
    });
    assert_eq!(fs::read_to_string(home.join("session_index.jsonl")).unwrap().lines().count(), 1);
    assert!(!home.join(".projects-write-lock.lock").exists());
    assert_eq!(fs::read_dir(home.join("locks/sessions")).unwrap().count(), 0);
}

#[rstest]
#[case("withheld")]
#[case("secret")]
#[case("unmatched")]
fn only_complete_safe_pairs_reach_context(mut history: RehydrateSession, #[case] problem: &str) {
    let dir = tempfile::tempdir().unwrap();
    history.cwd = dir.path().to_owned();
    for row in &mut history.messages {
        if row.role == Role::System {
            row.content.clear();
        }
        if let [Content::ToolResult(result)] = row.content.as_mut_slice() {
            match problem {
                "withheld" => result.output = Value::Null,
                "secret" => {
                    result.output = Value::String(
                        "GITHUB_TOKEN=ghp_123456789012345678901234567890123456".into(),
                    );
                }
                "unmatched" => result.call = "wrong".to_owned().into(),
                _ => unreachable!(),
            }
        }
    }
    let restored = restore::write(dir.path(), &history, false);
    if problem == "unmatched" {
        assert!(restored.is_err());
    } else {
        let wire = fs::read_to_string(restored.unwrap().path).unwrap();
        assert!(
            !wire.contains("ghp_") && !wire.contains("tool.call") && !wire.contains("tool.result")
        );
    }
}

#[rstest]
#[tokio::test]
async fn environment_profile_uses_only_the_native_alias(mut history: RehydrateSession) {
    let dir = tempfile::tempdir().unwrap();
    history.cwd = dir.path().to_owned();
    let env = MockEnv::install();
    env.set("KIMI_CODE_HOME", dir.path());
    env.set("KIMI_MODEL_NAME", "private-model");
    let restored = Kimi.rehydrate(&history).await.unwrap();
    let wire = fs::read_to_string(restored.path).unwrap();
    assert!(wire.contains("__kimi_env_model__"));
    assert!(!wire.contains("private-model"));
}

#[rstest]
fn failed_append_removes_the_published_directory() {
    let dir = tempfile::tempdir().unwrap();
    let index = dir.path().join("session_index.jsonl");
    fs::write(&index, "original\n").unwrap();
    let mut read_only = fs::File::open(&index).unwrap();
    let dest = dir.path().join(ID);
    let stage = native::stage(dir.path(), &Value::Null, b"wire").unwrap();
    assert!(
        native::publish(&stage, &dest, &mut read_only, &index, "original\n", &Value::Null).is_err()
    );
    assert!(!dest.exists());
    assert_eq!(fs::read_to_string(index).unwrap(), "original\n");
}

#[rstest]
#[case::skill("skill_activation", "user-slash", true)]
#[case::plugin("plugin_command", "user-slash", true)]
#[case::model("skill_activation", "model-tool", false)]
#[case::injection("injection", "user-slash", false)]
fn legacy_undo_counts_only_user_slash_commands(
    #[case] kind: &str,
    #[case] trigger: &str,
    #[case] counts: bool,
) {
    let dir = tempfile::tempdir().unwrap();
    let command = serde_json::json!({
        "type": "context.append_message",
        "message": {
            "id": "expanded",
            "role": "user",
            "origin": {"kind": kind, "trigger": trigger},
            "content": [{"type": "text", "text": "private instructions"}]
        }
    })
    .to_string();
    let mut history = capture(LOG.lines().take(30).chain([
        command.as_str(),
        r#"{"type":"context.append_message","message":{"role":"assistant","content":[{"type":"text","text":"withdrawn reply"}]}}"#,
        r#"{"type":"context.undo","count":1}"#,
    ]));
    let expanded = history.messages.iter().find(|m| m.source_id == "expanded").unwrap();
    assert_eq!(expanded.role, Role::System);
    history.cwd = dir.path().to_owned();
    let wire =
        fs::read_to_string(restore::write(dir.path(), &history, false).unwrap().path).unwrap();
    assert!(wire.contains("msg_p0"));
    assert_eq!(wire.contains("whole file"), counts);
    assert_eq!(wire.contains("Rewriting"), counts);
    assert!(!wire.contains("private instructions") && !wire.contains("withdrawn reply"));
}

#[rstest]
#[case(r#"{"type":"context.undo","count":1}"#, true)]
#[case(r#"{"type":"context.undo","count":2}"#, false)]
#[case(r#"{"type":"context.clear"}"#, false)]
#[case(r#"{"type":"context.clear","time":"invalid"}"#, false)]
fn legacy_withdrawal(
    #[case] event: &str,
    #[case] keep_first: bool,
    #[values(false, true)] replace: bool,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut history =
        capture(LOG.lines().take(30).chain([event]).chain(LOG.lines().skip(33).take(if replace {
            15
        } else {
            0
        })));
    history.cwd = dir.path().to_owned();
    history.messages.reverse();
    let result = restore::write(dir.path(), &history, false);
    if !keep_first && !replace {
        assert!(result.is_err());
        return;
    }
    let wire = fs::read_to_string(result.unwrap().path).unwrap();
    assert!(!wire.contains("msg_p1") && !wire.contains("whole file") && !wire.contains("bbbbbbbb"));
    assert_eq!(wire.contains("msg_p0"), keep_first);
    assert_eq!(wire.contains("msg_p2"), replace);
}

#[rstest]
#[case(r#"{"type":"context.undo"}"#)]
#[case(r#"{"type":"context.undo","count":-1}"#)]
#[case(r#"{"type":"context.undo","count":1.5}"#)]
#[case(r#"{"type":"agent.switched","branch":"b","base":{"branch":"main","line":100}}"#)]
fn malformed_withdrawal(#[case] event: &str) {
    let dir = tempfile::tempdir().unwrap();
    let mut history = capture(LOG.lines().take(30).chain([event]));
    history.cwd = dir.path().to_owned();
    assert!(restore::write(dir.path(), &history, false).is_err());
}

#[rstest]
fn preserves_v1_catalog(mut history: RehydrateSession, #[values(false, true)] same_root: bool) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    history.cwd = home.to_owned();
    let root = if same_root {
        home.to_owned()
    } else {
        home.join("other")
    };
    let catalog = home.join("projects.json");
    let original = serde_json::json!({
        "schema_version":1, "extension":{"custom":true},
        "projects":{"wd_existing":{"root":root,"name":"existing","created_at":"2026-01-01",
            "last_opened_at":"2026-01-02", "extra":42}}
    });
    let bytes = serde_json::to_vec_pretty(&original).unwrap();
    fs::write(&catalog, &bytes).unwrap();
    let restored = restore::write(home, &history, false).unwrap();
    let after = fs::read(catalog).unwrap();
    if same_root {
        assert!(restored.path.starts_with(home.join("sessions/wd_existing")));
        assert_eq!(after, bytes);
    } else {
        let mut updated: Value = serde_json::from_slice(&after).unwrap();
        let key = restore::workspace_key(home.to_str().unwrap());
        let new = updated["projects"].as_object_mut().unwrap().remove(&key).unwrap();
        assert_eq!(new["root"], home.to_str().unwrap());
        assert_eq!(updated, original);
    }
}

#[rstest]
fn interrupted_project_lock_is_preserved(mut history: RehydrateSession) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    history.cwd = home.to_owned();
    let lock = home.join(".projects-write-lock.lock");
    fs::create_dir(&lock).unwrap();
    let err = restore::write(home, &history, false).err().unwrap();
    assert!(err.to_string().contains(".projects-write-lock.lock"));
    assert!(lock.is_dir());
    assert!(!home.join("session_index.jsonl").exists());
    assert!(!home.join("projects.json").exists());
}

#[rstest]
fn legacy_undo_after_a_replacement_survives_recapture() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = capture(LOG.lines().take(48).chain([r#"{"type":"context.undo","count":1}"#]));
    history.cwd = dir.path().to_owned();
    let restored = restore::write(dir.path(), &history, false).unwrap();
    let wire = fs::read_to_string(restored.path).unwrap();
    let recaptured = capture(wire.lines());
    let prompts: Vec<_> = recaptured
        .messages
        .iter()
        .filter(|m| m.role == Role::User)
        .map(|m| m.source_id.as_str())
        .collect();
    assert_eq!(prompts, ["msg_p0"]);
    assert!(!wire.contains("bbbbbbbb") && !wire.contains("cccccccc"));
}
