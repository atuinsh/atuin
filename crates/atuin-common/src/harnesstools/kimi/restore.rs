//! Restore completed turns as Kimi context. Only local configuration supplies the profile.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::Kimi;
use super::native::{absent, file, find_dir, open_index, publish, require, reread, stage};
use super::session::{TRANSCRIPT_FILE, UNDO_PREFIX};
use crate::harnesstools::rehydrate::{RehydrateMessage, RehydrateSession, Rehydrated};
use crate::harnesstools::session::{Content, Role, StopReason};
use crate::os::fs::FdIdentityExt as _;
use crate::path::PathBufExt as _;
use crate::slice::ByteSliceExt as _;

const BAD: &str = "incomplete or ambiguous Kimi conversation";
const LIMIT: &str = "Kimi restore exceeds the size limit";
const STORE: &str = "inconsistent Kimi session store";
const MAX_BYTES: usize = 32 * 1024 * 1024;

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

// An undo records both ends of the withdrawn range. A replacement can have an
// earlier timestamp than that range. Never choose between tips by wall clock.
fn active(session: &RehydrateSession) -> io::Result<Vec<&RehydrateMessage>> {
    let mut nodes = HashMap::new();
    let mut undos = Vec::new();
    let mut ids = HashSet::new();
    for m in &session.messages {
        let id = m.source_id.as_str();
        require(ids.insert(id), BAD)?;
        match &m.role {
            Role::Other(kind) if kind == "title" && m.content.is_empty() => {}
            Role::Other(kind) if kind == "kimi-undo" => {
                let tip = id.strip_prefix(UNDO_PREFIX).ok_or_else(|| io::Error::other(BAD))?;
                undos.push((tip, m.parent_source_id.as_deref()));
            }
            _ => {
                require(identifier(id), BAD)?;
                nodes.insert(id, m);
            }
        }
    }
    for (mut tip, base) in undos {
        require(base.is_some() && Some(tip) != base, BAD)?;
        while Some(tip) != base {
            tip = nodes
                .remove(tip)
                .and_then(|m| m.parent_source_id.as_deref())
                .ok_or_else(|| io::Error::other(BAD))?;
        }
    }
    // Step IDs and tool call IDs also name objects in the native journal.
    let mut children = HashMap::new();
    for m in nodes.values() {
        if m.role == Role::Assistant
            && m.content.is_empty()
            && let Some(step) = m.turn_id.as_deref()
        {
            require(ids.insert(step), BAD)?;
        }
        if let [Content::ToolUse(call)] = m.content.as_slice() {
            require(ids.insert(call.id.as_ref()), BAD)?;
        }
        require(children.insert(m.parent_source_id.as_deref(), *m).is_none(), BAD)?;
    }
    let root = children.remove(&None).ok_or_else(|| io::Error::other(BAD))?;
    require(
        root.source_id == format!("atuin-meta-{}", session.id)
            && root.role == Role::Other("session".into())
            && root.content.is_empty(),
        BAD,
    )?;
    let mut path = Vec::new();
    let mut parent = root;
    while let Some(m) = children.remove(&Some(parent.source_id.as_str())) {
        path.push(m);
        parent = m;
    }
    require(children.is_empty() && path.first().is_some_and(|m| m.role == Role::User), BAD)?;
    Ok(path)
}

fn append(wire: &mut Vec<u8>, mut record: Value, at: Timestamp) -> io::Result<()> {
    require(at.as_millisecond() >= 0, BAD)?;
    record["agentId"] = json!("main");
    record["time"] = json!(at.as_millisecond());
    let start = wire.len();
    serde_json::to_writer(&mut *wire, &record)?;
    wire.push(b'\n');
    require(wire.len() <= MAX_BYTES && wire.len() - start <= 1024 * 1024, LIMIT)
}

fn safe_payload(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.iter().all(|(key, v)| {
            let key = key.to_ascii_lowercase();
            !["token", "password", "secret", "api_key", "apikey", "authorization", "__proto__"]
                .iter()
                .any(|word| key.contains(word))
                && safe_payload(v)
        }),
        Value::Array(items) => items.iter().all(safe_payload),
        Value::String(text) => {
            matches!(crate::secrets::redact(text), std::borrow::Cow::Borrowed(_))
        }
        _ => true,
    }
}

// Kimi opens an assistant message at step.begin. It attaches calls to that
// message and puts their results after it. A step must close before the next
// assistant message starts, even when the step contains only a tool call.
fn step(
    wire: &mut Vec<u8>,
    turn: usize,
    number: usize,
    rows: &[&RehydrateMessage],
    final_step: bool,
) -> io::Result<()> {
    let last = rows.last().unwrap();
    let ended = last.content.is_empty() && last.role == Role::Assistant;
    let uuid = if ended {
        let expected = if final_step {
            StopReason::EndTurn
        } else {
            StopReason::ToolUse
        };
        require(last.stop_reason.as_ref() == Some(&expected), BAD)?;
        last.source_id
            .strip_suffix("-end")
            .filter(|s| identifier(s) && last.turn_id.as_deref() == Some(*s))
            .ok_or_else(|| io::Error::other(BAD))?
            .to_owned()
    } else {
        require(final_step && last.turn_id.is_none() && last.role == Role::Assistant, BAD)?;
        uuid::Uuid::new_v4().to_string()
    };
    let mut calls = HashMap::new();
    let mut results = HashSet::new();
    let mut keep_tools = true;
    let mut text = false;
    for row in rows {
        if row.role == Role::Assistant {
            require(row.turn_id == last.turn_id, BAD)?;
        }
        match (&row.role, row.content.as_slice()) {
            (Role::System, [] | [Content::Text(_)]) => {}
            (Role::Assistant, []) if row.source_id == last.source_id => {}
            (Role::Assistant, [Content::Text(s)]) if !s.trim().is_empty() => {
                require(s.len() < 1024 * 1024, LIMIT)?;
                text = true;
            }
            (Role::Assistant, [Content::Reasoning(_) | Content::ReasoningSummary { .. }]) => {}
            (Role::Assistant, [Content::ToolUse(call)]) => {
                require(
                    !final_step
                        && identifier(call.id.as_ref())
                        && identifier(&call.name)
                        && calls.insert(&call.id, &row.source_id).is_none(),
                    BAD,
                )?;
                keep_tools &= call.input.is_object() && safe_payload(&call.input);
            }
            (Role::Tool, [Content::ToolResult(result)]) => {
                require(
                    results.insert(&result.call)
                        && calls
                            .get(&result.call)
                            .is_some_and(|id| row.source_id == format!("{id}-result")),
                    BAD,
                )?;
                keep_tools &= result.output.is_string() && safe_payload(&result.output);
            }
            _ => return Err(io::Error::other("unsupported Kimi conversation content")),
        }
    }
    require(
        calls.len() == results.len()
            && if final_step {
                text
            } else {
                !calls.is_empty()
            },
        BAD,
    )?;
    if !text && !keep_tools {
        return Ok(());
    }
    let mut event = |mut e: Value, at| {
        if e["type"] != "tool.result" {
            e["turnId"] = json!(turn.to_string());
            e["step"] = json!(number);
        }
        append(wire, json!({"type":"context.append_loop_event","event":e}), at)
    };
    event(json!({"type":"step.begin","uuid":uuid}), rows[0].timestamp)?;
    let mut block = 0;
    for row in rows {
        let id = &row.source_id;
        let e = match row.content.as_slice() {
            [Content::Text(s)] if row.role == Role::Assistant => {
                let e = json!({"type":"content.part","uuid":id,"stepUuid":uuid,
                    "block":block,"part":{"type":"text","text":crate::secrets::redact(s)}});
                block += 1;
                e
            }
            [Content::ToolUse(call)] if keep_tools => json!({
                "type":"tool.call","uuid":id,"stepUuid":uuid,"toolCallId":call.id,
                "name":call.name,"args":call.input
            }),
            [Content::ToolResult(result)] if keep_tools => json!({
                "type":"tool.result","parentUuid":calls[&result.call],"toolCallId":result.call,
                "result":{"output":result.output,"isError":result.error}
            }),
            _ => continue,
        };
        event(e, row.timestamp)?;
    }
    // Capture emits a step row only when finishReason or usage is present.
    let mut end = json!({"type":"step.end","uuid":uuid});
    if ended {
        end["finishReason"] = json!(if final_step || !keep_tools {
            "end_turn"
        } else {
            "tool_use"
        });
    }
    event(end, last.timestamp)
}

fn turn(wire: &mut Vec<u8>, number: usize, rows: &[&RehydrateMessage]) -> io::Result<()> {
    let prompt = rows[0];
    let input: Vec<_> = prompt
        .content
        .iter()
        .map(|part| match part {
            Content::Text(text) if !text.trim().is_empty() => {
                require(text.len() < 1024 * 1024, LIMIT)?;
                Ok(json!({"type":"text","text":crate::secrets::redact(text)}))
            }
            _ => Err(io::Error::other("unsupported Kimi prompt")),
        })
        .collect::<io::Result<_>>()?;
    require(!input.is_empty(), BAD)?;
    require(rows.len() > 1, BAD)?;
    let last = rows.last().unwrap();
    let id = &prompt.source_id;
    append(
        wire,
        json!({"type":"turn.prompt","input":input,"origin":{"kind":"user"},"promptId":id,"turnId":number,"trigger":"normal"}),
        prompt.timestamp,
    )?;
    append(
        wire,
        json!({"type":"context.append_message","message":{"role":"user","content":input,"toolCalls":[],"id":id,"origin":{"kind":"user"}}}),
        prompt.timestamp,
    )?;
    let mut steps = rows[1..]
        .split_inclusive(|r| {
            r.role == Role::Assistant && r.content.is_empty() && r.stop_reason.is_some()
        })
        .enumerate()
        .peekable();
    while let Some((i, group)) = steps.next() {
        step(wire, number, i + 1, group, steps.peek().is_none())?;
    }
    append(
        wire,
        json!({"type":"turn.ended","turnId":number,"reason":"completed","continuation":"none"}),
        last.timestamp,
    )?;
    append(
        wire,
        json!({"type":"prompt.completed","promptId":id,"reason":"completed","finishedAt":last.timestamp.to_string()}),
        last.timestamp,
    )
}

fn transcript(session: &RehydrateSession, alias: Option<&str>) -> io::Result<Vec<u8>> {
    let at = session.started_at;
    let metadata = json!({
        "type":"metadata", "protocol_version":"1.5", "min_protocol_version":"1.5",
        "created_at":at.as_millisecond()
    });
    let mut wire = format!("{metadata}\n").into_bytes();
    append(&mut wire, json!({"type":"environment.set_binding","environmentId":"local"}), at)?;
    let mut profile = json!({
        "type":"profile.bind", "profileName":"agent", "thinkingEffort":"off",
        "systemPrompt":"", "disallowedTools":[]
    });
    if let Some(alias) = alias {
        profile["modelAlias"] = json!(alias);
    }
    append(&mut wire, profile, at)?;
    let path = active(session)?;
    for (n, rows) in path.chunk_by(|_, next| next.role != Role::User).enumerate() {
        turn(&mut wire, n, rows)?;
    }
    Ok(wire)
}

// Kimi's encodeWorkDirKey hashes the full normalized path, including its case.
pub(super) fn workspace_key(cwd: &str) -> String {
    let path = cwd.replace('\\', "/");
    let path = path.trim_end_matches('/');
    let name = path.rsplit('/').next().unwrap_or_default().to_lowercase();
    let mut slug = String::new();
    let mut separator = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            if separator {
                slug.push('-');
            }
            slug.push(c);
            separator = false;
        } else {
            separator = true;
        }
    }
    let slug = slug.trim_matches('-');
    let slug = slug[..slug.len().min(40)].trim_matches('-');
    let slug = if matches!(slug, "" | "." | "..") {
        "workspace"
    } else {
        slug
    };
    let hash = Sha256::digest(path)[..6].to_hex();
    format!("wd_{slug}_{hash}")
}

fn project(catalog: &mut Value, cwd: &str) -> io::Result<(String, bool)> {
    let key = workspace_key(cwd);
    let legacy = catalog["schema_version"] == 1;
    require(
        (legacy || catalog["schema_version"] == 2)
            && catalog.get("idempotency_keys").is_none_or(Value::is_object),
        STORE,
    )?;
    let entries = catalog["projects"].as_object().ok_or_else(|| io::Error::other(STORE))?;
    let mut found = None;
    for (id, p) in entries {
        require(
            p["root"].as_str().is_some_and(|s| Path::new(s).is_absolute())
                && p.get("additional_dirs").is_none_or(|dirs| {
                    dirs.as_array().is_some_and(|a| a.iter().all(Value::is_string))
                })
                && p["name"].is_string()
                && p["created_at"].is_string()
                && p["last_opened_at"].is_string()
                && (matches!(p["kind"].as_str(), Some("implicit" | "managed"))
                    || (legacy && p.get("kind").is_none())),
            STORE,
        )?;
        if p["root"] == cwd || *id == key {
            require(
                found.is_none()
                    && p["root"] == cwd
                    && id.starts_with("wd_")
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')),
                STORE,
            )?;
            found = Some(id.clone());
        }
    }
    let create = found.is_none();
    let bucket = found.unwrap_or(key);
    require(
        (legacy && catalog.get("deleted_project_ids").is_none())
            || catalog["deleted_project_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().all(|id| id.is_string() && id != &bucket)),
        STORE,
    )?;
    if create {
        let name = Path::new(cwd).file_name().and_then(|v| v.to_str()).unwrap_or("workspace");
        let now = Timestamp::now().to_string();
        catalog["projects"][&bucket] =
            json!({"root":cwd,"name":name,"kind":"implicit","created_at":now,"last_opened_at":now});
    }
    Ok((bucket, create))
}

/// Creates `dir` when asked and checks that each of its components is a directory. Components
/// below `trusted` must not be links, while `trusted` and its ancestors may be.
fn directory(dir: &Path, create: bool, trusted: &Path) -> io::Result<()> {
    require(
        dir.is_absolute()
            && dir.to_str().is_some_and(|s| !s.chars().any(char::is_control))
            && !dir.components().any(|c| c == std::path::Component::ParentDir),
        STORE,
    )?;
    for path in dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if create && absent(path)? {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                builder.mode(0o700);
            }
            builder.create(path)?;
        }
        let meta = if trusted.starts_with(path) {
            path.metadata()?
        } else {
            path.symlink_metadata()?
        };
        require(meta.is_dir(), STORE)?;
    }
    Ok(())
}

fn snapshot(path: &Path) -> io::Result<Option<String>> {
    if absent(path)? {
        return Ok(None);
    }
    require(path.symlink_metadata()?.len() <= MAX_BYTES as u64, LIMIT)?;
    file(path).map(Some)
}

fn unused(root: &Path, id: &str) -> io::Result<()> {
    require(find_dir(root, id)?.is_none(), "Kimi session already exists")
}

fn atomic(path: &Path, bytes: &[u8], replace: bool) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(bytes)?;
    if replace {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}

fn open_project_lock(path: &Path) -> io::Result<fs::File> {
    require(path.symlink_metadata()?.is_dir(), STORE)?;
    let mut options = fs::File::options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;

        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.read(true).open(path)
}

struct Locks {
    project: PathBuf,
    handle: fs::File,
    acquired: std::time::Instant,
    session: PathBuf,
    body: String,
}

impl Locks {
    fn owns_project(&self) -> io::Result<bool> {
        Ok(self.handle.identity()? == open_project_lock(&self.project)?.identity()?)
    }

    fn check(&self) -> io::Result<()> {
        // Kimi can reclaim a project lock after five seconds without a heartbeat.
        require(
            self.owns_project()?
                && file(&self.session)? == self.body
                && self.acquired.elapsed().as_secs() < 4,
            "Kimi restore lock expired or changed",
        )
    }
}

impl Drop for Locks {
    fn drop(&mut self) {
        if file(&self.session).is_ok_and(|s| s == self.body) {
            let _ = fs::remove_file(&self.session);
        }
        if self.owns_project().unwrap_or(false) {
            let _ = fs::remove_dir(&self.project);
        }
    }
}

fn lock(home: &Path, id: &str) -> io::Result<Locks> {
    let dir = home.join("locks/sessions");
    directory(&dir, true, home)?;
    let session = dir.join(format!("{id}.lock"));
    require(
        absent(&session)? && absent(&dir.join(format!("{id}.lock.reclaim")))?,
        "Kimi session is locked",
    )?;
    let target = home.join(".projects-write-lock");
    if !absent(&target)? {
        super::native::regular(&target)?;
    }
    let project = home.join(".projects-write-lock.lock");
    let acquired = std::time::Instant::now();
    if let Err(err) = fs::create_dir(&project) {
        if err.kind() == io::ErrorKind::AlreadyExists {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Kimi project catalog is locked (.projects-write-lock.lock). Retry after Kimi \
                 releases the lock.",
            ));
        }
        return Err(err);
    }
    let handle = open_project_lock(&project)?;
    let body = json!({
        "version":1, "hostname":sysinfo::System::host_name().unwrap_or_default(),
        "pid":std::process::id(), "startedAt":Timestamp::now().as_millisecond(),
        "token":uuid::Uuid::new_v4().to_string(), "clientIdentity":"atuin"
    })
    .to_string();
    let locks = Locks {
        project,
        handle,
        acquired,
        session,
        body,
    };
    atomic(&locks.session, locks.body.as_bytes(), false)?;
    Ok(locks)
}

pub(super) fn write(
    home: &Path,
    session: &RehydrateSession,
    env_model: bool,
) -> io::Result<Rehydrated> {
    let id = &session.id;
    require(Kimi::can_fork_id(id) && id.len() <= 128, "invalid Kimi main session id")?;
    directory(&session.cwd, false, &session.cwd)?;
    let cwd = session.cwd.to_str().unwrap();
    directory(home, true, home)?;
    let config = snapshot(&home.join("config.toml"))?
        .map(|s| {
            s.parse::<toml_edit::DocumentMut>()
                .map_err(|_| io::Error::other("invalid Kimi configuration"))
        })
        .transpose()?;
    let local = config
        .as_ref()
        .and_then(|c| c.get("default_model"))
        .and_then(toml_edit::Item::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control));
    // Kimi exposes the environment override under a fixed alias. The environment
    // can also contain provider credentials, so only the presence of the override matters.
    let alias = if env_model {
        Some("__kimi_env_model__")
    } else {
        local.filter(|s| matches!(crate::secrets::redact(s), std::borrow::Cow::Borrowed(_)))
    };
    let wire = transcript(session, alias)?;
    let root = home.join("sessions");
    directory(&root, true, home)?;
    unused(&root, id)?;
    let projects = home.join("projects.json");
    let original = snapshot(&projects)?;
    let mut catalog = match &original {
        Some(s) => serde_json::from_str(s)?,
        None => {
            require(absent(&home.join("workspaces.json"))?, STORE)?;
            json!({"schema_version":2,"projects":{},"deleted_project_ids":[],"idempotency_keys":{}})
        }
    };
    let (key, create) = project(&mut catalog, cwd)?;
    let bucket = root.join(key);
    let dest = bucket.join(id);
    let main = dest.join("agents").joined("main");
    let index = home.join("session_index.jsonl");
    let previous = snapshot(&index)?;
    let before = previous.as_deref().unwrap_or_default();
    require(before.is_empty() || before.ends_with('\n'), STORE)?;
    for line in before.lines() {
        let row: Value = serde_json::from_str(line)?;
        require(
            row["sessionId"].as_str().is_some_and(|s| !s.is_empty() && s != id)
                && (row["deleted"] == true
                    || (row["sessionDir"].as_str().is_some_and(|s| {
                        Path::new(s).is_absolute() && !Path::new(s).ends_with(id)
                    }) && row["workDir"].is_string())),
            STORE,
        )?;
    }
    let meta = json!({
        "version":2, "id":id, "cwd":cwd, "createdAt":session.started_at.as_millisecond(),
        "updatedAt":Timestamp::now().as_millisecond(), "archived":false,
        "agents":{"main":{"type":"main","homedir":main}}, "clientKind":"cli","visibility":["cli"]
    });
    let row = json!({"sessionId":id,"sessionDir":dest,"workDir":cwd,"clientKind":"cli","visibility":["cli"]});
    let staged = stage(home, &meta, &wire)?;
    let locks = lock(home, id)?;
    if previous.is_none() {
        atomic(&index, b"", false)?;
    }
    let result = (|| {
        let mut out = open_index(&index)?;
        unused(&root, id)?;
        require(
            io::read_to_string(&mut out)? == before
                && reread(&mut out, &index)? == before
                && snapshot(&projects)? == original,
            STORE,
        )?;
        let updated = catalog.to_string();
        require(
            updated.len() <= MAX_BYTES && before.len() + row.to_string().len() < MAX_BYTES,
            LIMIT,
        )?;
        locks.check()?;
        let new_bucket = absent(&bucket)?;
        directory(&bucket, true, home)?;
        if create && let Err(err) = atomic(&projects, updated.as_bytes(), original.is_some()) {
            if new_bucket {
                let _ = fs::remove_dir(&bucket);
            }
            return Err(err);
        }
        if let Err(err) =
            locks.check().and_then(|()| publish(&staged, &dest, &mut out, &index, before, &row))
        {
            if new_bucket {
                let _ = fs::remove_dir(&bucket);
            }
            if create && locks.check().is_ok() && file(&projects)? == updated {
                if let Some(old) = &original {
                    atomic(&projects, old.as_bytes(), true)?;
                } else {
                    fs::remove_file(&projects)?;
                }
            }
            return Err(err);
        }
        Ok(Rehydrated::at(main.joined(TRANSCRIPT_FILE)))
    })();
    if result.is_err() && previous.is_none() && file(&index).is_ok_and(|s| s.is_empty()) {
        let _ = fs::remove_file(index);
    }
    result
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn release_preserves_replacement_locks() {
        let home = tempfile::tempdir().unwrap();
        let locks = lock(home.path(), "session_test").unwrap();
        let project = locks.project.clone();
        let session = locks.session.clone();
        fs::rename(&project, home.path().join("old")).unwrap();
        fs::create_dir(&project).unwrap();
        fs::write(&session, "other").unwrap();
        drop(locks);
        assert_eq!(fs::read_to_string(session).unwrap(), "other");
        assert!(project.is_dir());
    }
}
