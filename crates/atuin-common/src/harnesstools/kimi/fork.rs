//! Kimi's full-session fork copies even withdrawn prompts. Follow the active wire
//! chain and publish a fresh main agent with Kimi's fork marker and index entry.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::{fs, io};

use jiff::Timestamp;
use serde_json::{Value, json};

use super::Kimi;
use super::native::{absent, file, find_dir, open_index, publish, require, reread, stage};
use super::session::{STATE_FILE, TRANSCRIPT_FILE};
use crate::harnesstools::resume::ResumeTarget;
use crate::harnesstools::{AnyHarness, continuation};
use crate::path::{AbsPathBuf, PathBufExt as _};

impl Kimi {
    /// Whether the id names a native main session.
    #[must_use]
    pub fn can_fork_id(id: &str) -> bool {
        id.strip_prefix("session_").is_some_and(|s| {
            !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
    }

    /// Fork the active conversation in its registered local workspace.
    pub async fn fork(self, id: &str) -> io::Result<ResumeTarget> {
        let (home, id) = (super::home(), id.to_owned());
        tokio::task::spawn_blocking(move || fork_at(&home, &id)).await?
    }
}

fn workspace(
    dir: &Path,
    id: &str,
    index: &str,
    projects: &str,
) -> io::Result<(PathBuf, Option<Value>)> {
    require(index.ends_with('\n'), "incomplete Kimi session index")?;
    let mut entry = Value::Null;
    for line in index.lines() {
        let row: Value = serde_json::from_str(line)?;
        if row["sessionId"] == id {
            entry = row;
        }
    }
    let cwd = Path::new(entry["workDir"].as_str().unwrap_or_default());
    require(
        entry["sessionDir"] == json!(dir)
            && entry.get("deleted").is_none()
            && cwd.is_absolute()
            && cwd.is_dir(),
        "missing or inconsistent Kimi session index entry",
    )?;
    let bucket =
        dir.parent().and_then(Path::file_name).and_then(|s| s.to_str()).unwrap_or_default();
    let catalog: Value = serde_json::from_str(projects)?;
    let project = &catalog["projects"][bucket];
    let root = entry.get("projectRoot").unwrap_or(&entry["workDir"]);
    require(
        catalog["schema_version"] == 2
            && project["root"] == *root
            && root.as_str().is_some_and(|s| Path::new(s).is_absolute() && Path::new(s).is_dir())
            && project["name"].is_string()
            && project["created_at"].is_string()
            && project["last_opened_at"].is_string()
            && matches!(project["kind"].as_str(), Some("managed" | "implicit"))
            && catalog["deleted_project_ids"]
                .as_array()
                .is_some_and(|ids| !ids.iter().any(|v| v == bucket)),
        "invalid Kimi project registration",
    )?;
    let project_dir = Path::new(root.as_str().unwrap());
    require(
        cwd.starts_with(project_dir)
            && AbsPathBuf::canonicalize(cwd)?
                .as_path()
                .starts_with(AbsPathBuf::canonicalize(project_dir)?.as_path()),
        "Kimi working directory is outside the registered project",
    )?;
    Ok((cwd.to_owned(), entry.get("projectRoot").cloned()))
}

fn fork_at(home: &Path, id: &str) -> io::Result<ResumeTarget> {
    require(
        home.is_absolute() && home.to_str().is_some() && home.symlink_metadata()?.is_dir(),
        "invalid Kimi home",
    )?;
    require(Kimi::can_fork_id(id), "expected a Kimi main session")?;
    let dir = find_dir(&home.join("sessions"), id)?.ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "Kimi Code needs the original local session")
    })?;
    let lock = home.join("locks/sessions").joined(format!("{id}.lock"));
    require(absent(&lock)?, "close the Kimi session before forking it")?;
    let index = home.join("session_index.jsonl");
    let before = file(&index)?;
    let projects = home.join("projects.json");
    let catalog = file(&projects)?;
    require(dir.to_str().is_some(), "invalid Kimi session path")?;
    let (cwd, project_root) = workspace(&dir, id, &before, &catalog)?;
    let agents = dir.join("agents");
    let main = agents.join("main");
    require(
        agents.symlink_metadata()?.is_dir()
            && main.symlink_metadata()?.is_dir()
            && fs::read_dir(&agents)?.count() == 1,
        "only a single Kimi main agent can be forked",
    )?;
    let state_path = dir.join(STATE_FILE);
    let raw = file(&state_path)?;
    let state: Value = serde_json::from_str(&raw)?;
    require(
        state["version"] == 2
            && state["id"] == id
            && state["cwd"] == json!(cwd)
            && state["archived"] == false
            && state["createdAt"].is_u64()
            && state["updatedAt"].is_u64()
            && state["agents"].as_object().is_some_and(|a| a.len() == 1)
            && state["agents"]["main"]["type"] == "main"
            && state["agents"]["main"]["homedir"] == json!(main)
            && state.get("environmentId").is_none_or(|v| v == "local")
            && state.get("environmentCwd").is_none_or(|v| v == &state["cwd"]),
        "unsupported or inconsistent Kimi session state",
    )?;
    let path = main.join(TRANSCRIPT_FILE);
    let original = file(&path)?;
    let (mut wire, undone) = active_wire(&original, &state["cwd"])?;
    let now = Timestamp::now();
    let child = continuation::new_session_id(AnyHarness::Kimi(Kimi), now);
    let time = now.as_millisecond();
    let bucket = dir.parent().unwrap();
    let dest = bucket.join(&child);
    let agent = dest.join("agents").joined("main");
    // A generated title can still describe a withdrawn prompt.
    let title = state["title"].as_str().filter(|s| !undone && !s.is_empty()).unwrap_or(id);
    let mut meta = json!({
        "version": 2, "id": child, "cwd": cwd, "createdAt": time, "updatedAt": time,
        "archived": false, "forkedFrom": id, "title": format!("Fork: {title}"),
        "isCustomTitle": false, "agents": {"main": {"type": "main", "homedir": agent}},
        "clientKind": "cli", "visibility": ["cli"]
    });
    if let Some(pin) = state.get("environmentCwd") {
        meta["environmentCwd"] = pin.clone();
    }
    let mut row = json!({
        "sessionId": child, "sessionDir": dest, "workDir": cwd,
        "clientKind": "cli", "visibility": ["cli"]
    });
    if let Some(root) = project_root {
        row["projectRoot"] = root;
    }
    wire.push_str(&format!("{}\n", json!({"type":"forked","agentId":"main","time":time})));

    let staged = stage(bucket, &meta, wire.as_bytes())?;
    // Serialize Atuin forks and recheck the snapshot because Kimi writes independently.
    let mut out = open_index(&index)?;
    require(
        absent(&lock)?
            && file(&path)? == original
            && file(&state_path)? == raw
            && io::read_to_string(&mut out)? == before
            && reread(&mut out, &index)? == before
            && file(&projects)? == catalog
            && absent(&dest)?,
        "the Kimi session changed while forking",
    )?;
    publish(&staged, &dest, &mut out, &index, &before, &row)?;
    Ok(ResumeTarget::new(child).with_cwd(cwd).with_native_path(agent.joined(TRANSCRIPT_FILE)))
}

// Line numbers in agent.switched refer to the original file, including the
// metadata and paired legacy undo records. Only accept bases on the active path.
fn active_wire(input: &str, cwd: &Value) -> io::Result<(String, bool)> {
    const BAD: &str = "invalid or incomplete Kimi wire log";
    const UNDO: &str = "unsupported Kimi undo history";
    require(input.ends_with('\n'), BAD)?;
    let mut lines = input.lines().enumerate();
    let mut active = Vec::new();
    let mut branches = HashSet::from(["main".to_owned()]);
    let mut branch = "main".to_owned();
    while let Some((i, line)) = lines.next() {
        let row: Value = serde_json::from_str(line)?;
        if i == 0 {
            require(
                row["type"] == "metadata"
                    && row["protocol_version"] == "1.5"
                    && row["created_at"].is_u64()
                    && row["min_protocol_version"] == "1.5",
                "unsupported Kimi wire version",
            )?;
        } else {
            require(row["agentId"] == "main" && row["time"].is_u64(), BAD)?;
        }
        if row["type"] != "agent.switched" {
            active.push((i + 1, branch.clone(), Some(row)));
            continue;
        }
        let base = &row["base"];
        let next = row["branch"].as_str().unwrap_or_default();
        let pos = active
            .iter()
            .rposition(|(n, b, _)| base["line"] == *n && base["branch"] == *b)
            .ok_or_else(|| io::Error::other(UNDO))?;
        let removed = active[pos + 1..]
            .iter()
            .filter_map(|(_, _, v)| v.as_ref())
            .filter(|v| v["type"] == "turn.prompt")
            .count();
        require(
            removed > 0
                && row["turns"] == removed
                && !next.is_empty()
                && branches.insert(next.to_owned())
                && row["reason"] == "undo"
                && row["legacyUndoLine"] == i + 2,
            UNDO,
        )?;
        active.truncate(pos + 1);
        next.clone_into(&mut branch);
        for (kind, field) in [("context.undo", "count"), ("context.undone", "turns")] {
            let paired: Value = serde_json::from_str(lines.next().map_or("", |(_, s)| s))?;
            require(
                paired["type"] == kind
                    && paired["agentId"] == "main"
                    && paired[field] == row["turns"],
                UNDO,
            )?;
        }
        // A replacement prompt can start immediately after context.undone.
        // Keep its physical base without replaying the undo in the child.
        active.push((i + 3, branch.clone(), None));
    }
    let wire = conversation(active.into_iter().filter_map(|(_, _, row)| row), cwd)?;
    Ok((wire, branches.len() > 1))
}

fn text_parts(parts: &Value) -> bool {
    parts.as_array().is_some_and(|a| {
        a.iter().all(|p| p["type"] == "text" && p["text"].is_string())
            && a.iter().any(|p| p["text"].as_str().is_some_and(|s| !s.trim().is_empty()))
    })
}

fn conversation(records: impl Iterator<Item = Value>, cwd: &Value) -> io::Result<String> {
    const BAD: &str = "invalid or incomplete Kimi conversation";
    let mut output = String::new();
    let mut bound = false;
    let mut pending = None;
    let mut turn = None;
    let mut prompt = None;
    let mut step = None;
    let mut tools = HashSet::new();
    let mut user = false;
    let mut compacting = false;
    for mut row in records {
        let kind = row["type"].as_str().unwrap_or_default();
        match kind {
            "metadata" if output.is_empty() => {}
            "environment.set_binding" if row["environmentId"] == "local" => {
                require(
                    row.get("cwd").is_none_or(|dir| dir == cwd),
                    "inconsistent Kimi workspace binding",
                )?;
            }
            "profile.bind" => {
                require(
                    row.get("modelAlias")
                        .is_none_or(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
                        && row["systemPrompt"].is_string()
                        && row["disallowedTools"]
                            .as_array()
                            .is_some_and(|a| a.iter().all(Value::is_string)),
                    "invalid Kimi model binding",
                )?;
                bound = true;
            }
            "turn.prompt" => {
                require(
                    bound
                        && pending.is_none()
                        && turn.is_none()
                        && text_parts(&row["input"])
                        && row["origin"]["kind"] == "user"
                        && row["turnId"].is_u64()
                        && row["promptId"].as_str().is_some_and(|s| !s.is_empty()),
                    BAD,
                )?;
                turn = Some(row["turnId"].clone());
                prompt = Some(row["promptId"].clone());
                pending.clone_from(&prompt);
            }
            "context.append_message" => {
                let m = &row["message"];
                require(turn.is_some() && m["role"] == "user" && text_parts(&m["content"]), BAD)?;
                match m["origin"]["kind"].as_str() {
                    Some("user") => {
                        require(prompt.take().as_ref() == Some(&m["id"]), BAD)?;
                        user = true;
                    }
                    Some("injection") => {
                        if let Some(owner) = m["origin"].get("ownerPromptId") {
                            require(pending.as_ref() == Some(owner), BAD)?;
                        }
                        let variant = m["origin"]["variant"].as_str().unwrap_or_default();
                        if variant.starts_with("goal")
                            || matches!(variant, "permission_mode" | "interruption")
                        {
                            continue;
                        }
                    }
                    _ => return Err(io::Error::other(BAD)),
                }
            }
            "context.append_loop_event" => {
                let event = &row["event"];
                require(turn.is_some() && prompt.is_none(), BAD)?;
                match event["type"].as_str() {
                    Some("step.begin") if step.is_none() && event["uuid"].is_string() => {
                        step = Some(event["uuid"].clone());
                    }
                    Some("step.end") => require(
                        step.take().as_ref() == Some(&event["uuid"]) && tools.is_empty(),
                        BAD,
                    )?,
                    Some("content.part") => require(
                        step.as_ref() == Some(&event["stepUuid"])
                            && event["uuid"].is_string()
                            && match event["part"]["type"].as_str() {
                                Some("text") => event["part"]["text"].is_string(),
                                Some("think") => event["part"]["think"].is_string(),
                                _ => false,
                            },
                        BAD,
                    )?,
                    Some("tool.call") => require(
                        step.as_ref() == Some(&event["stepUuid"])
                            && event["toolCallId"].is_string()
                            && event["name"].is_string()
                            && event["args"].is_object()
                            && tools.insert(event["toolCallId"].clone()),
                        BAD,
                    )?,
                    Some("tool.result") => require(
                        tools.remove(&event["toolCallId"]) && event["result"]["output"].is_string(),
                        BAD,
                    )?,
                    _ => return Err(io::Error::other(BAD)),
                }
            }
            "turn.ended" => require(
                turn.take().as_ref() == Some(&row["turnId"])
                    && prompt.is_none()
                    && step.is_none()
                    && row.get("continuation").is_none_or(|v| v == "none")
                    && matches!(
                        row["reason"].as_str(),
                        Some("completed" | "cancelled" | "failed" | "blocked")
                    ),
                BAD,
            )?,
            "full_compaction.begin" if !compacting => compacting = true,
            "full_compaction.complete" if compacting => compacting = false,
            "context.apply_compaction" if row["summary"].is_string() => {
                // Kimi falls back to summary when contextSummary is absent.
                // The recovery footer and line ranges refer to the original journal.
                let fields = row.as_object_mut().unwrap();
                fields.remove("contextSummary");
                fields.remove("wireLines");
            }
            "prompt.completed" | "prompt.aborted" => {
                require(turn.is_none() && pending.take().as_ref() == Some(&row["promptId"]), BAD)?;
                let timestamp = if kind == "prompt.completed" {
                    "finishedAt"
                } else {
                    "abortedAt"
                };
                require(row[timestamp].is_string(), BAD)?;
            }
            "goal.create"
            | "goal.update"
            | "goal.clear"
            | "permission.set_mode"
            | "permission.record_approval_result"
            | "file_history.checkpoint"
            | "file_history.tracked"
            | "changeNotifier.snapshot"
            | "plugin.session_start"
            | "interruptionReminder.requested"
            | "interruptionReminder.recorded"
            | "llm.request"
            | "llm.tools_snapshot"
            | "token_counting.measured"
            | "token_counting.turn_recorded"
            | "tools.settled"
            | "tool_select.initialized" => {
                continue;
            }
            "usage.record" | "turn.cancel" | "forked" => {}
            _ => return Err(io::Error::other("unsupported Kimi wire record")),
        }
        output.push_str(&row.to_string());
        output.push('\n');
    }
    require(user && pending.is_none() && turn.is_none() && !compacting, BAD)?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rstest::{fixture, rstest};
    use serde_json::{Value, json};

    use super::fork_at;
    use crate::path::PathBufExt as _;

    const ID: &str = "session_5c1d2e3f-4a5b-4c6d-8e7f-0a1b2c3d4e5f";
    const WIRE: &str = include_str!("../../../tests/fixtures/kimi/wire.jsonl");

    // The capture fixture omits the model binding and prompt completion timestamps.
    fn bound_wire() -> String {
        let profile = json!({
            "type": "profile.bind", "agentId": "main", "time": 1_795_600_002_000_u64,
            "systemPrompt": "test", "modelAlias": "test", "disallowedTools": [], "thinkingEffort": "off"
        });
        WIRE.replace(WIRE.lines().nth(2).unwrap(), &profile.to_string()).replace(
            r#""type":"prompt.completed""#,
            r#""type":"prompt.completed","finishedAt":"2026-11-25T00:00:00Z""#,
        )
    }

    #[fixture]
    fn home() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dir = home.join("sessions").joined("wd_calc").joined(ID);
        let main = dir.join("agents").joined("main");
        fs::create_dir_all(&main).unwrap();
        fs::write(main.join("wire.jsonl"), bound_wire()).unwrap();
        fs::write(
            dir.join("state.json"),
            json!({
                "id": ID, "version":2, "cwd":home, "archived":false, "createdAt":1,"updatedAt":2,
                "agents":{"main":{"homedir":main, "type":"main"}},
                "title":"withdrawn", "custom":{"goal":"private"}, "lastPrompt":"withdrawn", "snapshot":{"old":true}
            })
            .to_string(),
        )
        .unwrap();
        fs::write(home.join("projects.json"), json!({
            "schema_version":2, "projects":{"wd_calc":{"root":home,"kind":"implicit","name":"calc",
                "created_at":"2026-11-25T00:00:00Z","last_opened_at":"2026-11-25T00:00:00Z"}},
            "deleted_project_ids":[]
        }).to_string()).unwrap();
        fs::write(
            home.join("session_index.jsonl"),
            format!(
                "{}\n",
                json!({
                    "sessionId":ID,"sessionDir":dir,"workDir":home
                })
            ),
        )
        .unwrap();
        tmp
    }

    #[rstest]
    fn independent_active_branch(home: tempfile::TempDir) {
        let root = home.path();
        let target = fork_at(root, ID).unwrap();
        assert_ne!(target.id, ID);
        assert!(target.id.starts_with("session_"));
        assert_eq!(target.cwd.as_deref(), Some(root));
        let dir = root.join("sessions").joined("wd_calc").joined(&target.id);
        let path = dir.join("agents").joined("main").joined("wire.jsonl");
        assert_eq!(target.native_path.as_ref(), Some(&path));
        let wire = fs::read_to_string(&path).unwrap();
        assert!(wire.contains("toolu_02") && wire.contains("msg_p0"));
        assert!(
            !wire.contains("msg_p1") && !wire.contains("undo") && !wire.contains("agent.switched")
        );
        let marker: Value = serde_json::from_str(wire.lines().last().unwrap()).unwrap();
        assert_eq!(marker["type"], "forked");
        let state: Value =
            serde_json::from_slice(&fs::read(dir.join("state.json")).unwrap()).unwrap();
        assert_eq!(state["forkedFrom"], ID);
        assert!(!state["title"].as_str().unwrap().contains("withdrawn"));
        assert_eq!(state["agents"]["main"]["homedir"], json!(dir.join("agents").joined("main")));
        assert!(
            state["custom"]["goal"].is_null()
                && state["lastPrompt"].is_null()
                && state["snapshot"].is_null()
        );
        let index = fs::read_to_string(root.join("session_index.jsonl")).unwrap();
        let entry: Value = serde_json::from_str(index.lines().last().unwrap()).unwrap();
        assert_eq!(entry["sessionDir"], json!(dir));
        let grandchild = fork_at(root, &target.id).unwrap();
        assert_ne!(grandchild.id, target.id);
        fs::write(path, "").unwrap();
        assert_eq!(
            fs::read_to_string(
                root.join("sessions")
                    .joined("wd_calc")
                    .joined(ID)
                    .joined("agents")
                    .joined("main")
                    .joined("wire.jsonl")
            )
            .unwrap(),
            bound_wire()
        );
    }

    #[cfg(unix)]
    #[rstest]
    fn index_open_rejects_a_transient_symlink(home: tempfile::TempDir) {
        let index = home.path().join("session_index.jsonl");
        let saved = home.path().join("saved");
        let wire = home
            .path()
            .join("sessions")
            .joined("wd_calc")
            .joined(ID)
            .joined("agents")
            .joined("main")
            .joined("wire.jsonl");
        fs::rename(&index, &saved).unwrap();
        std::os::unix::fs::symlink(wire, &index).unwrap();
        let opened = super::open_index(&index);
        fs::rename(saved, index).unwrap();
        assert!(opened.is_err());
    }

    #[rstest]
    fn compaction_keeps_only_the_portable_summary() {
        let input = bound_wire().replace(
            "The conversation so far has been compacted.",
            "Recover from /original/wire.jsonl",
        );
        let (log, _) = super::active_wire(&input, &Value::Null).unwrap();
        assert!(log.contains("The user asked why"));
        assert!(!log.contains("/original/wire.jsonl") && !log.contains("wireLines"));
    }

    #[rstest]
    fn native_token_counts_allow_replay() {
        let mut input = bound_wire().lines().take(21).map(str::to_owned).collect::<Vec<_>>();
        input.insert(20, json!({"type":"token_counting.turn_recorded","agentId":"main","time":1,"turnId":0,"length":3,"tokens":13586}).to_string());
        input.insert(13, json!({"type":"token_counting.measured","agentId":"main","time":1,"length":2,"tokens":13575}).to_string());
        let (log, _) = super::active_wire(&(input.join("\n") + "\n"), &Value::Null).unwrap();
        assert!(log.contains("msg_p0"));
    }

    #[rstest]
    fn undo_replacement_uses_the_previous_undone_line() {
        let mut input = bound_wire().split_inclusive('\n').take(48).collect::<String>();
        input.push_str(concat!(
            r#"{"type":"agent.switched","agentId":"main","branch":"b2","reason":"undo","base":{"branch":"b1","line":33},"turns":1,"legacyUndoLine":50,"time":1}"#, "\n",
            r#"{"type":"context.undo","agentId":"main","count":1,"time":1}"#, "\n",
            r#"{"type":"context.undone","agentId":"main","turns":1,"fromTurnId":2,"time":1}"#, "\n",
        ));
        let (log, _) = super::active_wire(&input, &Value::Null).unwrap();
        assert!(log.contains("msg_p0"));
        assert!(!log.contains("msg_p1") && !log.contains("msg_p2") && !log.contains("undo"));
    }

    #[rstest]
    #[case("outside")]
    #[case("nested")]
    #[cfg_attr(unix, case("redirect"))]
    fn project_workdir(home: tempfile::TempDir, #[case] placement: &str) {
        let root = home.path();
        let other = tempfile::tempdir().unwrap();
        let cwd = if placement == "outside" {
            other.path().to_owned()
        } else {
            root.join("nested")
        };
        if placement == "nested" {
            fs::create_dir(&cwd).unwrap();
            let wire = root
                .join("sessions")
                .joined("wd_calc")
                .joined(ID)
                .joined("agents")
                .joined("main")
                .joined("wire.jsonl");
            fs::write(
                wire,
                bound_wire().replace(
                    r#""environmentId":"local""#,
                    &format!(r#""environmentId":"local","cwd":{}"#, json!(cwd)),
                ),
            )
            .unwrap();
        }
        #[cfg(unix)]
        if placement == "redirect" {
            std::os::unix::fs::symlink(other.path(), &cwd).unwrap();
        }
        let dir = root.join("sessions").joined("wd_calc").joined(ID);
        let path = dir.join("state.json");
        let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        state["cwd"] = json!(cwd);
        state["environmentCwd"] = json!(cwd);
        fs::write(path, state.to_string()).unwrap();
        let index = root.join("session_index.jsonl");
        let row = json!({"sessionId":ID,"sessionDir":dir,"workDir":cwd,"projectRoot":root});
        let before = format!("{row}\n");
        fs::write(&index, &before).unwrap();
        if placement == "nested" {
            let child = fork_at(root, ID).unwrap();
            assert_eq!(child.cwd, Some(cwd.clone()));
            let path =
                root.join("sessions").joined("wd_calc").joined(child.id).joined("state.json");
            let meta: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(meta["environmentCwd"], json!(cwd));
            return;
        }
        assert!(fork_at(root, ID).is_err());
        assert_eq!(fs::read_to_string(index).unwrap(), before);
    }

    #[rstest]
    fn an_immediate_undo_keeps_only_the_prior_turn(home: tempfile::TempDir) {
        let wire = home
            .path()
            .join("sessions")
            .joined("wd_calc")
            .joined(ID)
            .joined("agents")
            .joined("main")
            .joined("wire.jsonl");
        let source = bound_wire().split_inclusive('\n').take(33).collect::<String>();
        fs::write(wire, source).unwrap();
        let fork = fork_at(home.path(), ID).unwrap();
        let log = fs::read_to_string(fork.native_path.unwrap()).unwrap();
        assert!(log.contains("msg_p0"));
        assert!(!log.contains("msg_p1") && !log.contains("rewriting the whole file"));
    }

    #[rstest]
    fn stale_controls_and_goal_reminders_stay_out_of_the_fork(home: tempfile::TempDir) {
        let wire = home
            .path()
            .join("sessions")
            .joined("wd_calc")
            .joined(ID)
            .joined("agents")
            .joined("main")
            .joined("wire.jsonl");
        let mut input = bound_wire().replace("date_change", "goal_continuation");
        input.push_str(r#"{"type":"goal.create","agentId":"main","time":1,"objective":"private"}"#);
        input.push('\n');
        fs::write(&wire, &input).unwrap();
        let fork = fork_at(home.path(), ID).unwrap();
        let log = fs::read_to_string(fork.native_path.unwrap()).unwrap();
        assert!(!log.contains("goal") && !log.contains("Today's date"));
        assert_eq!(fs::read_to_string(wire).unwrap(), input);
    }

    #[cfg(unix)]
    #[rstest]
    #[case("session_index.jsonl")]
    #[case("projects.json")]
    #[case("sessions/wd_calc")]
    fn rejects_linked_paths(home: tempfile::TempDir, #[case] name: &str) {
        let link = home.path().join(name);
        let target = link.with_extension("real");
        fs::rename(&link, &target).unwrap();
        std::os::unix::fs::symlink(&target, link).unwrap();
        assert!(fork_at(home.path(), ID).is_err());
    }

    #[rstest]
    #[case("missing binding")]
    #[case("missing completion")]
    #[case("wrong state")]
    #[case("wrong cwd")]
    #[case("wrong binding")]
    #[case("duplicate")]
    #[case("incomplete index")]
    #[case("partial")]
    #[case("bad switch")]
    #[case("unknown")]
    #[case("unfinished")]
    #[case("deleted")]
    #[case("lock")]
    #[case("workspace")]
    #[case("subagent")]
    fn invalid_sources_leave_no_fork(home: tempfile::TempDir, #[case] problem: &str) {
        let root = home.path();
        let bucket = root.join("sessions").joined("wd_calc");
        let dir = bucket.join(ID);
        let wire = dir.join("agents").joined("main").joined("wire.jsonl");
        let index = root.join("session_index.jsonl");
        let log = bound_wire();
        match problem {
            "wrong binding" => fs::write(
                wire,
                log.replace(
                    r#""environmentId":"local""#,
                    r#""environmentId":"local","cwd":"/elsewhere""#,
                ),
            )
            .unwrap(),
            "missing binding" => fs::write(wire, WIRE).unwrap(),
            "missing completion" => {
                fs::write(wire, log.split_inclusive('\n').take(56).collect::<String>()).unwrap();
            }
            "wrong state" | "wrong cwd" => {
                let path = dir.join("state.json");
                let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                state[if problem == "wrong state" {
                    "id"
                } else {
                    "cwd"
                }] = json!("other");
                fs::write(path, state.to_string()).unwrap();
            }
            "duplicate" => fs::create_dir_all(root.join("sessions/other").joined(ID)).unwrap(),
            "incomplete index" => {
                fs::write(&index, fs::read_to_string(&index).unwrap().trim_end()).unwrap();
            }
            "partial" => fs::write(wire, format!("{log}{{")).unwrap(),
            "bad switch" => fs::write(wire, log.replace("\"line\":21", "\"line\":99")).unwrap(),
            "unknown" => fs::write(wire, format!("{log}{{\"type\":\"future\"}}\n")).unwrap(),
            "unfinished" => {
                fs::write(wire, log.split_inclusive('\n').take(54).collect::<String>()).unwrap();
            }
            "deleted" => {
                fs::write(&index, format!("{}\n", json!({"sessionId":ID,"deleted":true}))).unwrap();
            }
            "lock" => {
                fs::create_dir_all(root.join("locks/sessions")).unwrap();
                fs::write(root.join("locks/sessions").joined(format!("{ID}.lock")), "").unwrap();
            }
            "workspace" => fs::write(root.join("projects.json"), "{}").unwrap(),
            "subagent" => fs::create_dir(dir.join("agents/sub")).unwrap(),
            _ => unreachable!(),
        }
        let before = fs::read(&index).unwrap();
        assert!(fork_at(root, ID).is_err());
        assert_eq!(fs::read(index).unwrap(), before);
        assert_eq!(fs::read_dir(bucket).unwrap().count(), 1);
    }
}
