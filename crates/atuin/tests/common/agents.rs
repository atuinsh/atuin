//! AI coding agents as the daemon sees them: their transcripts, written the way each agent writes
//! its own, and stand-in executables that only say how they were run.
//!
//! Every turn written here is a prompt, some reasoning, one shell command with its output, and a
//! reply, each holding a word no other turn has, so a test can tell exactly which of them a
//! session, a search or a restored transcript carries.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime};

use atuin_common::path::PathBufExt as _;
use jiff::Timestamp;
use serde_json::{Value, json};

/// A coding agent atuin captures sessions from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
    Copilot,
    Grok,
    Hermes,
    Kimi,
    Kiro,
    Opencode,
    Pi,
}

impl Agent {
    pub const ALL: [Self; 9] = [
        Self::Claude,
        Self::Codex,
        Self::Copilot,
        Self::Grok,
        Self::Hermes,
        Self::Kimi,
        Self::Kiro,
        Self::Opencode,
        Self::Pi,
    ];

    /// The `harness` atuin's JSON output names it by.
    pub fn harness(self) -> &'static str {
        match self {
            Self::Claude => "claude-code",
            Self::Codex => "codex",
            Self::Copilot => "copilot",
            Self::Grok => "grok",
            Self::Hermes => "hermes",
            Self::Kimi => "kimi",
            Self::Kiro => "kiro",
            Self::Opencode => "opencode",
            Self::Pi => "pi",
        }
    }

    /// Its executable, and the name `atuin threads resume --in` takes.
    pub fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Copilot => "copilot",
            Self::Grok => "grok",
            Self::Hermes => "hermes",
            Self::Kimi => "kimi",
            Self::Kiro => "kiro-cli",
            Self::Opencode => "opencode",
            Self::Pi => "pi",
        }
    }

    /// The name it gives the shell tool every turn here calls.
    pub fn tool(self) -> &'static str {
        match self {
            Self::Claude | Self::Kimi => "Bash",
            Self::Codex => "exec_command",
            Self::Grok => "run_terminal_command",
            Self::Hermes => "terminal",
            Self::Kiro => "execute_bash",
            Self::Copilot | Self::Opencode | Self::Pi => "bash",
        }
    }

    /// The name atuin's status lines give it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Copilot => "Copilot",
            Self::Grok => "Grok Build",
            Self::Hermes => "Hermes Agent",
            Self::Kimi => "Kimi Code",
            Self::Kiro => "Kiro",
            Self::Opencode => "opencode",
            Self::Pi => "Pi",
        }
    }

    /// A fresh session id of the agent's own shape.
    pub fn new_id(self) -> String {
        let uuid = atuin_common::utils::uuid_v7();
        match self {
            // What the gateway names every local chat (v0.23.0): a hash of the profile, the user and
            // the request that opened it.
            Self::Hermes => format!("local-{}", sha256_hex(uuid.as_simple().to_string())),
            Self::Kimi => format!("session_{}", uuid::Uuid::new_v4()),
            Self::Kiro => format!("sess_{}", uuid::Uuid::new_v4()),
            Self::Opencode => format!("ses_{}", uuid.as_simple()),
            _ => uuid.as_hyphenated().to_string(),
        }
    }

    /// Where, under `home`, the agent keeps its sessions: created up front, as a daemon only looks
    /// for a missing one again after a backoff.
    pub fn root(self, home: &Path) -> PathBuf {
        match self {
            Self::Claude => home.join(".claude/projects"),
            Self::Codex => home.join(".codex/sessions"),
            Self::Copilot => home.join(".copilot/session-state"),
            Self::Grok => home.join(".grok/sessions"),
            Self::Hermes => home.join(".hermes/state.db"),
            Self::Kimi => home.join(".kimi-code/sessions"),
            Self::Kiro => home.join(".kiro/sessions"),
            Self::Opencode => home.join(".local/share/opencode/opencode.db"),
            Self::Pi => home.join(".pi/agent/sessions"),
        }
    }

    /// Lay out the agent's data under `home` as the agent itself would before its first session.
    pub fn install(self, home: &Path) {
        match self {
            Self::Opencode => opencode_db(home),
            Self::Hermes => hermes_db(&self.root(home)),
            // Codex keeps a lock per open thread here; with the directory present, atuin asks the
            // locks whether a session is open, rather than every `codex` process on the machine.
            Self::Codex => {
                fs::create_dir_all(self.root(home)).unwrap();
                fs::create_dir_all(home.join(".codex/thread-writer-locks")).unwrap();
            }
            _ => fs::create_dir_all(self.root(home)).unwrap(),
        }
    }
}

/// A word found nowhere else, for searches and for telling turns apart.
pub fn word() -> String {
    format!("w{}", atuin_common::utils::uuid_v7().as_simple())
}

/// One exchange: a prompt, reasoning, a shell command and its output, and the reply.
#[derive(Clone, Debug)]
pub struct Turn {
    pub prompt: String,
    pub thinking: String,
    pub command: String,
    pub output: String,
    pub reply: String,
}

impl Turn {
    pub fn new() -> Self {
        Self {
            prompt: format!("please look into {}", word()),
            thinking: format!("thinking about {}", word()),
            command: format!("echo {}", word()),
            output: format!("output {}", word()),
            reply: format!("all done with {}", word()),
        }
    }

    /// What this turn says in conversation, as a session's messages carry it: its prompt and its
    /// reply.
    pub fn said(&self) -> [&str; 2] {
        [&self.prompt, &self.reply]
    }

    /// The turn as a transcript holds it, reasoning aside: its prompt, the command it ran, what
    /// that printed, and its reply.
    pub fn whole(&self) -> [&str; 4] {
        [&self.prompt, &self.command, &self.output, &self.reply]
    }
}

/// Everything `turns` hold, reasoning aside, in order (see [`Turn::whole`]).
pub fn whole(turns: &[Turn]) -> Vec<String> {
    turns.iter().flat_map(|t| t.whole().map(str::to_owned)).collect()
}

/// Everything `turns` say in conversation, in order.
pub fn said(turns: &[Turn]) -> Vec<String> {
    turns.iter().flat_map(|t| t.said().map(str::to_owned)).collect()
}

/// A session's transcript on one machine.
#[derive(Clone, Debug)]
pub struct Transcript {
    pub agent: Agent,
    pub id: String,
    /// The transcript file, or for opencode its database.
    pub path: PathBuf,
}

/// Each line a millisecond after the last, so every agent orders them as written.
fn tick() -> Timestamp {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = Timestamp::now().as_millisecond();
    let last = LAST.try_update(Ordering::SeqCst, Ordering::SeqCst, |last| Some(now.max(last + 1)));
    let ms = now.max(last.unwrap() + 1);
    Timestamp::from_millisecond(ms).unwrap()
}

fn rfc3339(at: Timestamp) -> String {
    at.to_string()
}

fn short() -> String {
    atuin_common::utils::uuid_v7().as_simple().to_string()
}

impl Transcript {
    /// Write a new session of `agent`, working in `cwd`, under `home`.
    pub fn create(home: &Path, agent: Agent, cwd: &Path, turns: &[Turn]) -> Self {
        let id = agent.new_id();
        let started = tick();
        let path = match agent {
            Agent::Claude => {
                agent.root(home).joined(claude_project(cwd)).joined(format!("{id}.jsonl"))
            }
            Agent::Codex => {
                let day = started.strftime("%Y/%m/%d").to_string();
                let stamp = started.strftime("%Y-%m-%dT%H-%M-%S");
                agent.root(home).joined(day).joined(format!("rollout-{stamp}-{id}.jsonl"))
            }
            Agent::Pi => {
                let dir = format!(
                    "--{}--",
                    cwd.display().to_string().trim_matches('/').replace('/', "-")
                );
                let stamp = rfc3339(started).replace([':', '.'], "-");
                agent.root(home).joined(dir).joined(format!("{stamp}_{id}.jsonl"))
            }
            Agent::Copilot => agent.root(home).joined(&id).joined("events.jsonl"),
            Agent::Grok => agent
                .root(home)
                .joined(grok_workspace(cwd))
                .joined(&id)
                .joined("chat_history.jsonl"),
            Agent::Kimi => {
                let name = cwd.file_name().unwrap().to_string_lossy().to_ascii_lowercase();
                let hash = sha256_hex(cwd.as_os_str().as_encoded_bytes());
                agent
                    .root(home)
                    .joined(format!("wd_{name}_{}", &hash[..12]))
                    .joined(&id)
                    .joined("agents/main/wire.jsonl")
            }
            Agent::Kiro => {
                agent.root(home).joined(kiro_bucket(cwd)).joined(&id).joined("messages.jsonl")
            }
            Agent::Hermes | Agent::Opencode => agent.root(home),
        };
        let transcript = Self { agent, id, path };
        match agent {
            Agent::Copilot => {
                let dir = transcript.path.parent().unwrap();
                fs::create_dir_all(dir).unwrap();
                fs::write(
                    dir.join("workspace.yaml"),
                    format!(
                        "id: {}\ncwd: {}\ngit_root: {}\nbranch: main\nclient_name: \
                         github/cli\nname: Copilot session {}\nuser_named: false\n",
                        transcript.id,
                        cwd.display(),
                        cwd.display(),
                        word()
                    ),
                )
                .unwrap();
                write_lines(&transcript.path, &[copilot_event(
                    "session.start",
                    None,
                    &json!({
                        "sessionId": transcript.id,
                        "version": 1,
                        "producer": "copilot-agent",
                        "copilotVersion": "1.0.104",
                        "startTime": rfc3339(started),
                        "context": {"cwd": cwd, "gitRoot": cwd, "branch": "main"},
                    }),
                )]);
            }
            Agent::Grok => {
                let dir = transcript.path.parent().unwrap();
                fs::create_dir_all(dir).unwrap();
                fs::write(
                    dir.join("summary.json"),
                    json!({
                        "info": {"id": transcript.id, "cwd": cwd},
                        "created_at": rfc3339(started),
                        "updated_at": rfc3339(started),
                        "generated_title": format!("Grok session {}", word()),
                        "chat_format_version": 1,
                    })
                    .to_string(),
                )
                .unwrap();
                write_lines(&transcript.path, &[
                    json!({"type": "system", "content": "You are Grok 4.7 released by xAI."}),
                    json!({"type": "user", "content": [{"type": "text", "text": format!("<user_info>\nWorkspace Path: {}\n</user_info>", cwd.display())}]}),
                ]);
            }
            Agent::Hermes => transcript.create_hermes(cwd, started),
            Agent::Kimi => {
                let main = transcript.path.parent().unwrap();
                fs::create_dir_all(main).unwrap();
                let state = json!({
                    "version": 2, "id": transcript.id, "cwd": cwd, "archived": false, "custom": {},
                    "agents": {"main": {"homedir": main, "type": "main"}},
                    "createdAt": started.as_millisecond(), "updatedAt": started.as_millisecond(),
                    "title": "Kimi fixture", "titleKind": "custom", "isCustomTitle": true,
                });
                let dir = main.ancestors().nth(2).unwrap();
                fs::write(dir.join("state.json"), state.to_string()).unwrap();
                let kimi = home.join(".kimi-code");
                let projects = kimi.join("projects.json");
                let mut catalog: Value = if projects.exists() {
                    serde_json::from_slice(&fs::read(&projects).unwrap()).unwrap()
                } else {
                    json!({"schema_version": 2, "projects": {}, "deleted_project_ids": []})
                };
                let bucket = dir.parent().unwrap().file_name().unwrap().to_str().unwrap();
                catalog["projects"][bucket] = json!({
                    "root": cwd, "name": cwd.file_name().unwrap().to_string_lossy(),
                    "kind": "implicit", "created_at": rfc3339(started),
                    "last_opened_at": rfc3339(started),
                });
                fs::write(projects, catalog.to_string()).unwrap();
                write_lines(&kimi.joined("session_index.jsonl"), &[json!({
                    "sessionId": transcript.id, "sessionDir": dir, "workDir": cwd,
                    "clientKind": "cli", "visibility": ["cli"],
                })]);
                write_lines(&transcript.path, &[
                    json!({"type": "metadata", "protocol_version": "1.5",
                        "min_protocol_version": "1.5", "created_at": started.as_millisecond()}),
                    json!({"type": "environment.set_binding", "agentId": "main",
                        "environmentId": "local", "time": tick().as_millisecond()}),
                    json!({"type": "profile.bind", "agentId": "main", "modelAlias": "fixture",
                        "systemPrompt": "Fixture", "disallowedTools": [], "time": tick().as_millisecond()}),
                    json!({"type": "permission.set_mode", "agentId": "main",
                        "mode": "auto", "time": tick().as_millisecond()}),
                ]);
            }
            Agent::Kiro => transcript.create_kiro(home, cwd, started),
            Agent::Claude | Agent::Pi | Agent::Codex => {
                fs::create_dir_all(transcript.path.parent().unwrap()).unwrap();
                let header = match agent {
                    Agent::Codex => vec![json!({
                        "timestamp": rfc3339(started),
                        "type": "session_meta",
                        "payload": {
                            "id": transcript.id,
                            "timestamp": rfc3339(started),
                            "cwd": cwd,
                            "originator": "codex_cli_rs",
                            "cli_version": "0.50.0",
                            "instructions": null,
                            "git": {"branch": "main"},
                        },
                    })],
                    Agent::Pi => vec![json!({
                        "type": "session",
                        "version": 3,
                        "id": transcript.id,
                        "timestamp": rfc3339(started),
                        "cwd": cwd,
                    })],
                    _ => Vec::new(),
                };
                write_lines(&transcript.path, &header);
            }
            Agent::Opencode => {
                let title = format!("opencode session {}", word());
                opencode_events(home, &[(
                    "session.created.1",
                    json!({
                        "sessionID": transcript.id,
                        "info": {
                            "id": transcript.id,
                            "title": title,
                            "directory": cwd,
                            "time": {"created": started.as_millisecond(), "updated": started.as_millisecond()},
                        },
                    }),
                )]);
            }
        }
        transcript.append(cwd, turns);
        transcript
    }

    /// A new Hermes session in the store of profile `profile` (`hermes -p <profile>`), working in
    /// `cwd`: the profile's own `state.db` under `~/.hermes/profiles`, made if it isn't there.
    pub fn hermes_in_profile(home: &Path, profile: &str, cwd: &Path, turns: &[Turn]) -> Self {
        let path = hermes_profile_store(home, profile);
        if !path.is_file() {
            install_hermes_profile(home, profile);
        }
        let transcript = Self {
            agent: Agent::Hermes,
            id: Agent::Hermes.new_id(),
            path,
        };
        transcript.create_hermes(cwd, tick());
        transcript.append(cwd, turns);
        transcript
    }

    /// A Hermes subagent `parent` delegated to (`delegate_task`), working in `cwd`: a session of
    /// its own in the parent's store, with Hermes's id format for it, `source` `subagent`, and the
    /// parent named in `model_config._delegate_from` and `parent_session_id`.
    pub fn hermes_subagent(parent: &Self, cwd: &Path, turns: &[Turn]) -> Self {
        assert_eq!(parent.agent, Agent::Hermes);
        let started = tick();
        let transcript = Self {
            agent: Agent::Hermes,
            id: format!("20261109_{}_{}", &short()[..6], &short()[..6]),
            path: parent.path.clone(),
        };
        let db = hermes_open(&transcript.path);
        let config =
            json!({"_delegate_from": parent.id, "_subagent_id": format!("sa-0-{}", &short()[..8])});
        hermes_insert(
            &db,
            "sessions",
            &json!({
                "id": transcript.id,
                "source": "subagent",
                "created_source": "subagent",
                "model": "xiaomi/mimo-v2.5-pro",
                "model_config": config.to_string(),
                "parent_session_id": parent.id,
                "started_at": secs(started),
                "cwd": cwd,
                "last_activity_at": secs(started),
                "profile_name": hermes_profile(&transcript.path).unwrap_or_else(|| "default".to_owned()),
            }),
        );
        drop(db);
        transcript.append(cwd, turns);
        transcript
    }

    /// A Claude Code subagent `parent` spawned, working in `cwd`: its own transcript beside the
    /// parent's, whose lines name the parent's session.
    pub fn claude_subagent(parent: &Self, cwd: &Path, turns: &[Turn]) -> Self {
        assert_eq!(parent.agent, Agent::Claude);
        let id = format!("agent-{}", &short()[16..]);
        let dir = parent.path.with_extension("").joined("subagents");
        fs::create_dir_all(&dir).unwrap();
        let subagent = Self {
            agent: Agent::Claude,
            path: dir.joined(format!("{id}.jsonl")),
            id,
        };
        subagent.append(cwd, turns);
        subagent
    }

    /// Where this agent keeps the transcript of session `id` under `home`, when it has one: for
    /// Hermes, the store of its home that holds it.
    pub fn find(home: &Path, agent: Agent, id: &str) -> Option<Self> {
        assert_ne!(agent, Agent::Opencode, "opencode keeps every session in one database");
        if agent == Agent::Hermes {
            let path = agent.root(home);
            let held: Option<i64> = hermes_open(&path)
                .query_row("SELECT 1 FROM sessions WHERE id = ?1", [id], |row| row.get(0))
                .ok();
            return held.map(|_| Self {
                agent,
                id: id.to_owned(),
                path,
            });
        }
        if agent == Agent::Copilot {
            let path = agent.root(home).joined(id).joined("events.jsonl");
            return path.is_file().then(|| Self {
                agent,
                id: id.to_owned(),
                path,
            });
        }
        if matches!(agent, Agent::Grok | Agent::Kimi) {
            let log = if agent == Agent::Kimi {
                "agents/main/wire.jsonl"
            } else {
                "chat_history.jsonl"
            };
            let workspaces = fs::read_dir(agent.root(home)).ok()?;
            let path = workspaces
                .flatten()
                .map(|workspace| workspace.path().joined(id).joined(log))
                .find(|path| path.is_file())?;
            let id = id.to_owned();
            return Some(Self { agent, id, path });
        }
        // Kiro buckets sessions by the directory they started in, which only the session says.
        if agent == Agent::Kiro {
            let buckets = fs::read_dir(agent.root(home)).ok()?;
            return buckets
                .flatten()
                .map(|bucket| bucket.path().joined(id).joined("messages.jsonl"))
                .find(|path| path.is_file())
                .map(|path| Self {
                    agent,
                    id: id.to_owned(),
                    path,
                });
        }
        let mut dirs = vec![agent.root(home)];
        while let Some(dir) = dirs.pop() {
            // A directory gone or unreadable holds nothing to find: the rest may.
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.file_stem().unwrap().to_string_lossy().ends_with(id) {
                    let id = id.to_owned();
                    return Some(Self { agent, id, path });
                }
            }
        }
        None
    }

    /// Rename the session `title`, as the agent does. opencode's `Session.setTitle` writes a
    /// `session.updated.1` row with the session's info, `time.updated` bumped to now; Hermes's
    /// `/title` sets the session's title in place, ranked as the user's.
    /// Codex appends the name to `session_index.jsonl`.
    pub fn rename(&self, title: &str) {
        if self.agent == Agent::Codex {
            let index = self.path.ancestors().nth(5).unwrap().join("session_index.jsonl");
            let mut file = fs::OpenOptions::new().create(true).append(true).open(index).unwrap();
            writeln!(
                file,
                "{}",
                json!({
                    "id": self.id,
                    "thread_name": title,
                    "updated_at": rfc3339(tick()),
                })
            )
            .unwrap();
            return;
        }
        if self.agent == Agent::Hermes {
            hermes_open(&self.path)
                .execute(
                    "UPDATE sessions SET title = ?2, title_source = 'user' WHERE id = ?1",
                    rusqlite::params![self.id, title],
                )
                .unwrap();
            return;
        }
        assert_eq!(
            self.agent,
            Agent::Opencode,
            "only Codex's, opencode's and Hermes's sessions are renamed"
        );
        let (directory, created) = rusqlite::Connection::open(&self.path)
            .unwrap()
            .query_row(
                "SELECT directory, time_created FROM session WHERE id = ?1",
                [&self.id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .unwrap();
        let home = self.path.ancestors().nth(4).unwrap();
        opencode_events(home, &[(
            "session.updated.1",
            json!({
                "sessionID": self.id,
                "info": {
                    "id": self.id,
                    "title": title,
                    "directory": directory,
                    "time": {"created": created, "updated": tick().as_millisecond()},
                },
            }),
        )]);
    }

    /// The transcript as it stands: for Hermes, the session's rows in order, a line each.
    pub fn read(&self) -> String {
        if self.agent == Agent::Hermes {
            let db = hermes_open(&self.path);
            let mut rows = db
                .prepare(
                    "SELECT role, content, tool_calls, reasoning FROM messages WHERE session_id = \
                     ?1 ORDER BY id",
                )
                .unwrap();
            let lines: Vec<String> = rows
                .query_map([&self.id], |row| {
                    let cell = |i| row.get::<_, Option<String>>(i).map(Option::unwrap_or_default);
                    Ok(format!("{}\t{}\t{}\t{}", cell(0)?, cell(1)?, cell(2)?, cell(3)?))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            return lines.join("\n");
        }
        fs::read_to_string(&self.path).unwrap()
    }

    /// Carry the session on with `turns`, as the agent would: after whatever its transcript ends
    /// with, whoever wrote it.
    pub fn append(&self, cwd: &Path, turns: &[Turn]) {
        match self.agent {
            Agent::Claude => self.append_claude(cwd, turns),
            Agent::Codex => self.append_codex(turns),
            Agent::Copilot => self.append_copilot(turns),
            Agent::Grok => self.append_grok(turns),
            Agent::Hermes => self.append_hermes(turns),
            Agent::Kimi => self.append_kimi(turns),
            Agent::Kiro => self.append_kiro(cwd, turns),
            Agent::Pi => self.append_pi(turns),
            Agent::Opencode => self.append_opencode(cwd, turns),
        }
    }

    /// Make the session look last written an hour ago, as one from before capture started: capture
    /// takes one written up to two seconds before it started for a new one.
    pub fn backdate(&self) {
        const AGO: Duration = Duration::from_hours(1);
        match self.agent {
            // Hermes says in the store when it wrote to a session.
            Agent::Hermes => {
                let mut db = hermes_open(&self.path);
                let tx = db.transaction().unwrap();
                for sql in [
                    "UPDATE sessions SET started_at = started_at - ?2, last_activity_at = \
                     last_activity_at - ?2, ended_at = ended_at - ?2 WHERE id = ?1",
                    "UPDATE messages SET timestamp = timestamp - ?2 WHERE session_id = ?1",
                ] {
                    tx.execute(sql, rusqlite::params![self.id, AGO.as_secs_f64()]).unwrap();
                }
                tx.commit().unwrap();
            }
            Agent::Opencode => panic!("backdating opencode's sessions isn't supported"),
            // The other agents' sessions are as old as their files.
            Agent::Claude
            | Agent::Codex
            | Agent::Copilot
            | Agent::Grok
            | Agent::Kimi
            | Agent::Kiro
            | Agent::Pi => {
                let at = SystemTime::now() - AGO;
                for file in fs::read_dir(self.path.parent().unwrap()).unwrap() {
                    let path = file.unwrap().path();
                    if path.is_file() {
                        let file = fs::File::options().write(true).open(path).unwrap();
                        file.set_modified(at).unwrap();
                    }
                }
            }
        }
    }

    /// The last line of the transcript that has `key`, as the agent finds where to go on from.
    fn last(&self, key: &str) -> Option<String> {
        fs::read_to_string(&self.path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["type"] != "session")
            .filter_map(|line| line[key].as_str().map(str::to_owned))
            .next_back()
    }

    /// Kimi Code 2.10.1 writes a prompt and two model steps around a Bash result.
    /// The result names the call by both its tool id and its event UUID.
    fn append_kimi(&self, turns: &[Turn]) {
        let first = fs::read_to_string(&self.path)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(r#""turn.ended""#))
            .count();
        let uuid = || uuid::Uuid::new_v4().to_string();
        let mut lines = Vec::new();
        for (index, turn) in turns.iter().enumerate() {
            let number = first + index;
            let id = number.to_string();
            let step = uuid();
            let call = uuid();
            let tool = format!("call_{}", short());
            let reply = uuid();
            let prompt = format!("msg_{}", short());
            let input = json!([{"type": "text", "text": turn.prompt}]);
            lines.push(json!({
                "type": "turn.prompt", "agentId": "main", "time": tick().as_millisecond(),
                "turnId": number, "promptId": prompt, "origin": {"kind": "user"},
                "trigger": "normal", "input": input,
            }));
            lines.push(json!({
                "type": "context.append_message", "agentId": "main", "time": tick().as_millisecond(),
                "message": {"id": prompt, "role": "user", "origin": {"kind": "user"},
                    "content": input, "toolCalls": []}
            }));
            for event in [
                json!({"type": "step.begin", "uuid": step, "step": 1, "turnId": id}),
                json!({"type": "content.part", "uuid": uuid(), "stepUuid": step, "step": 1,
                    "turnId": id, "block": 0, "part": {"type": "think", "think": turn.thinking}}),
                json!({"type": "tool.call", "uuid": call, "stepUuid": step, "step": 1,
                    "turnId": id, "toolCallId": tool, "name": "Bash", "args": {"command": turn.command}}),
                json!({"type": "tool.result", "parentUuid": call, "toolCallId": tool,
                    "result": {"output": turn.output, "isError": false}}),
                json!({"type": "step.end", "uuid": step, "step": 1, "turnId": id, "finishReason": "tool_use"}),
                json!({"type": "step.begin", "uuid": reply, "step": 2, "turnId": id}),
                json!({"type": "content.part", "uuid": uuid(), "stepUuid": reply, "step": 2,
                    "turnId": id, "block": 0, "part": {"type": "text", "text": turn.reply}}),
                json!({"type": "step.end", "uuid": reply, "step": 2, "turnId": id, "finishReason": "end_turn"}),
            ] {
                lines.push(json!({"type": "context.append_loop_event", "agentId": "main",
                    "event": event, "time": tick().as_millisecond()}));
            }
            lines.push(json!({"type": "turn.ended", "agentId": "main", "turnId": number,
                "reason": "completed", "time": tick().as_millisecond()}));
            let finished = tick();
            lines.push(json!({"type": "prompt.completed", "agentId": "main", "promptId": prompt,
                "reason": "completed", "finishedAt": rfc3339(finished), "time": finished.as_millisecond()}));
        }
        write_lines(&self.path, &lines);
    }

    fn append_claude(&self, cwd: &Path, turns: &[Turn]) {
        let mut parent = self.last("uuid");
        // A subagent's lines name the session it works for.
        let session = match self.id.strip_prefix("agent-") {
            Some(_) => self
                .path
                .ancestors()
                .nth(2)
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            None => self.id.clone(),
        };
        let mut lines = Vec::new();
        let mut line = |kind: &str, message: Value| {
            let uuid = uuid::Uuid::new_v4().to_string();
            lines.push(json!({
                "parentUuid": parent,
                "isSidechain": session != self.id,
                "userType": "external",
                "cwd": cwd,
                "sessionId": session,
                "version": "2.1.0",
                "gitBranch": "main",
                "type": kind,
                "message": message,
                "uuid": uuid,
                "timestamp": rfc3339(tick()),
            }));
            parent = Some(uuid);
        };
        for turn in turns {
            let call = format!("toolu_{}", short());
            let usage = json!({
                "input_tokens": 10,
                "output_tokens": 5,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0,
            });
            line("user", json!({"role": "user", "content": turn.prompt}));
            line(
                "assistant",
                json!({
                    "id": format!("msg_{}", short()),
                    "type": "message",
                    "role": "assistant",
                    "model": "claude-opus-5-5",
                    "content": [
                        {"type": "thinking", "thinking": turn.thinking, "signature": "sig"},
                        {"type": "tool_use", "id": call, "name": self.agent.tool(), "input": {"command": turn.command}},
                    ],
                    "stop_reason": "tool_use",
                    "usage": usage,
                }),
            );
            line(
                "user",
                json!({
                    "role": "user",
                    "content": [{"type": "tool_result", "tool_use_id": call, "content": turn.output, "is_error": false}],
                }),
            );
            line(
                "assistant",
                json!({
                    "id": format!("msg_{}", short()),
                    "type": "message",
                    "role": "assistant",
                    "model": "claude-opus-5-5",
                    "content": [{"type": "text", "text": turn.reply}],
                    "stop_reason": "end_turn",
                    "usage": usage,
                }),
            );
        }
        write_lines(&self.path, &lines);
    }

    /// Copilot's events (Copilot CLI 1.0.104): each turn a prompt, the model call's usage and
    /// its reply calling `bash`, the call's result, then the usage and reply that end the turn.
    fn append_copilot(&self, turns: &[Turn]) {
        let lines = self.copilot_turns(turns, None);
        write_lines(&self.path, &lines);
    }

    /// A Copilot subagent `parent` spawned with a `task` call, working through `turns`: its rows
    /// go into the parent's log, between the subagent's start and end, its prompt written by
    /// the parent (`source: agent-<parent>`) and its replies naming the call.
    pub fn copilot_subagent(parent: &Self, turns: &[Turn]) -> Self {
        assert_eq!(parent.agent, Agent::Copilot);
        let call = format!("toolu_{}", short());
        let mut lines = vec![copilot_event(
            "subagent.started",
            parent.last("id").as_deref(),
            &json!({
                "toolCallId": call,
                "agentName": "task",
                "agentDisplayName": format!("worker-{}", word()),
                "model": "gpt-5.6-terra",
                "executionMode": "sync",
            }),
        )];
        let mut rows = parent.copilot_turns(turns, Some(&call));
        lines.append(&mut rows);
        lines.push(copilot_event(
            "subagent.completed",
            lines.last().unwrap()["id"].as_str(),
            &json!({"toolCallId": call, "agentName": "task", "totalToolCalls": turns.len()}),
        ));
        write_lines(&parent.path, &lines);
        Self {
            agent: Agent::Copilot,
            id: format!("agent-{call}"),
            path: parent.path.clone(),
        }
    }

    /// The events of `turns` in this log: the parent's, or a subagent's spawned by `call`.
    fn copilot_turns(&self, turns: &[Turn], subagent: Option<&str>) -> Vec<Value> {
        let mut parent = self.last("id");
        let mut lines = Vec::new();
        let mut event = |kind: &str, data: Value| {
            let line = copilot_event(kind, parent.as_deref(), &data);
            parent = Some(line["id"].as_str().unwrap().to_owned());
            lines.push(line);
        };
        for turn in turns {
            let call = format!("toolu_{}", short());
            let interaction = uuid::Uuid::new_v4().to_string();
            let usage = |api_call: &str, reasoning: u64| {
                json!({"usage": {
                    "model": "gpt-5.6-terra",
                    "inputTokens": 110,
                    "outputTokens": 5,
                    "cacheReadTokens": 100,
                    "cacheWriteTokens": 0,
                    "reasoningTokens": reasoning,
                    "apiCallId": api_call,
                }})
            };
            let mut prompt = json!({
                "content": turn.prompt,
                "messageId": uuid::Uuid::new_v4().to_string(),
                "interactionId": interaction,
                "turnId": "0",
            });
            if subagent.is_some() {
                prompt["source"] = json!(format!("agent-{}", self.id));
            }
            event("user.message", prompt);
            let calling = format!("msg_{}", short());
            event("session.usage_record", usage(&calling, 7));
            let mut reply = json!({
                "messageId": uuid::Uuid::new_v4().to_string(),
                "model": "gpt-5.6-terra",
                "providerId": "copilot",
                "content": "",
                "reasoningText": turn.thinking,
                "toolRequests": [{
                    "toolCallId": call,
                    "name": self.agent.tool(),
                    "arguments": {"command": turn.command},
                    "type": "function",
                }],
                "interactionId": interaction,
                "turnId": "0",
                "apiCallId": calling,
            });
            if let Some(call) = subagent {
                reply["parentToolCallId"] = json!(call);
            }
            event("assistant.message", reply);
            event(
                "tool.execution_complete",
                json!({
                    "toolCallId": call,
                    "model": "gpt-5.6-terra",
                    "interactionId": interaction,
                    "turnId": "0",
                    "shellExecution": {"exitCode": 0},
                    "success": true,
                    "result": {"content": format!("{}\n<shellId: 0 completed with exit code 0>", turn.output)},
                }),
            );
            let replying = format!("msg_{}", short());
            event("session.usage_record", usage(&replying, 0));
            let mut reply = json!({
                "messageId": uuid::Uuid::new_v4().to_string(),
                "model": "gpt-5.6-terra",
                "providerId": "copilot",
                "content": turn.reply,
                "toolRequests": [],
                "interactionId": interaction,
                "turnId": "1",
                "phase": "final_answer",
                "apiCallId": replying,
            });
            if let Some(call) = subagent {
                reply["parentToolCallId"] = json!(call);
            }
            event("assistant.message", reply);
        }
        lines
    }

    /// Grok Build's transcript (1.0.70): each turn a prompt with its index, reasoning, a reply
    /// calling `run_terminal_command`, the call's result, then the reply ending the turn. The
    /// times are in `updates.jsonl` beside it, written first, as the transcript names none.
    fn append_grok(&self, turns: &[Turn]) {
        let prompts = fs::read_to_string(&self.path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|line| line["prompt_index"].as_u64())
            .max()
            .map_or(0, |index| index + 1);
        let (mut lines, mut updates) = (Vec::new(), Vec::new());
        let mut update = |update: Value| {
            let at = tick();
            updates.push(json!({
                "timestamp": at.as_second(),
                "method": "session/update",
                "params": {"sessionId": self.id, "update": update, "_meta": {"agentTimestampMs": at.as_millisecond()}},
            }));
        };
        for (turn, index) in turns.iter().zip(prompts..) {
            let call = format!("call-{}-0", uuid::Uuid::new_v4());
            update(
                json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": turn.prompt}, "_meta": {"promptIndex": index}}),
            );
            lines.push(json!({"type": "user", "content": [{"type": "text", "text": format!("<user_query>\n{}\n</user_query>", turn.prompt)}], "prompt_index": index}));
            lines.push(json!({"type": "reasoning", "id": format!("rs_{}", uuid::Uuid::new_v4()), "summary": [{"type": "summary_text", "text": turn.thinking}], "encrypted_content": "e30=", "status": "completed"}));
            update(
                json!({"sessionUpdate": "tool_call", "toolCallId": call, "title": self.agent.tool(), "rawInput": {"command": turn.command}}),
            );
            lines.push(json!({"type": "assistant", "content": "", "tool_calls": [{"id": call, "name": self.agent.tool(), "arguments": json!({"command": turn.command}).to_string()}], "model_id": "grok-4.7"}));
            update(
                json!({"sessionUpdate": "tool_call_update", "toolCallId": call, "status": "completed"}),
            );
            lines.push(json!({"type": "tool_result", "tool_call_id": call, "content": format!("exit: 0\n{}\n", turn.output)}));
            update(
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": turn.reply}}),
            );
            lines.push(json!({"type": "assistant", "content": turn.reply, "model_id": "grok-4.7"}));
            update(
                json!({"sessionUpdate": "turn_completed", "stop_reason": "end_turn", "usage": {"inputTokens": 12, "outputTokens": 5, "cachedReadTokens": 2, "cacheCreationTokens": 0, "reasoningTokens": 3}}),
            );
        }
        write_lines(&self.path.with_file_name("updates.jsonl"), &updates);
        write_lines(&self.path, &lines);
    }

    fn append_codex(&self, turns: &[Turn]) {
        let mut lines = Vec::new();
        let mut item = |payload: Value| {
            lines.push(
                json!({"timestamp": rfc3339(tick()), "type": "response_item", "payload": payload}),
            );
        };
        for turn in turns {
            let call = format!("call_{}", short());
            item(
                json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": turn.prompt}]}),
            );
            item(json!({
                "type": "reasoning",
                "summary": [{"type": "summary_text", "text": turn.thinking}],
                "encrypted_content": null,
            }));
            item(json!({
                "type": "function_call",
                "name": self.agent.tool(),
                "arguments": json!({"cmd": turn.command}).to_string(),
                "call_id": call,
            }));
            item(json!({
                "type": "function_call_output",
                "call_id": call,
                "output": json!({"output": turn.output, "metadata": {"exit_code": 0}}).to_string(),
            }));
            item(
                json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": turn.reply}]}),
            );
        }
        write_lines(&self.path, &lines);
    }

    /// Kiro's session directory (Kiro CLI 2.36.0, V3 engine): `session.json` as it stands before
    /// the first turn, untitled, an empty log, and the session's line in the bucket's index.
    fn create_kiro(&self, home: &Path, cwd: &Path, started: Timestamp) {
        let dir = self.path.parent().unwrap();
        fs::create_dir_all(dir).unwrap();
        let at = rfc3339(started);
        let settings = json!({
            "memory": {"mode": "disabled", "reflection": false},
            "workflows": {"enabled": false},
            "goal": {"enabled": false},
        });
        let meta = json!({
            "schemaVersion": "1.0.0",
            "dataModelVersion": 1,
            "id": self.id,
            "title": "",
            "agentMode": "vibe",
            "workspacePaths": [cwd],
            "rootPaths": [cwd],
            "createdAt": at,
            "lastModifiedAt": at,
            "modelId": "auto",
            "autopilot": true,
            "workflowLaunch": "when-asked",
            "contextSnapshotModelDisplay": {
                "modelId": "auto",
                "display": "Auto (model selected dynamically on the server)",
            },
            "semanticReviewEnabled": true,
            "disableAutoCompaction": false,
            "ftaEnabled": false,
            "workflowsEnabled": false,
            "specPlanEnabled": false,
            "specWorkflow": "quick",
            "specSkipClarificationEnabled": true,
            "memoryConfig": {"mode": "disabled", "reflection": false},
            "memoryConfigSource": "explicit",
            "status": "idle",
            "_meta": {"kiro": {"settings": settings}},
        });
        fs::write(dir.join("session.json"), serde_json::to_string_pretty(&meta).unwrap()).unwrap();
        fs::write(&self.path, "").unwrap();
        let bucket = dir.parent().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        let index = Agent::Kiro.root(home).parent().unwrap().join("session-index");
        fs::create_dir_all(&index).unwrap();
        write_lines(&index.joined(format!("{bucket}.jsonl")), &[json!({
            "op": "add",
            "sessionPath": format!("{bucket}/{}", self.id),
            "at": started.as_millisecond(),
        })]);
    }

    /// Kiro's rows: each turn a prompt, the turn's start, the model's reasoning, its
    /// `execute_bash` call and the result, the reply, then the turn's usage, pause and end; the
    /// system prompt is written once, after the first turn. `session.json` is rewritten after,
    /// as Kiro bumps `lastModifiedAt`, titled after the first turn as the model would, and
    /// naming `cwd` among its roots when the session is gone on with from elsewhere.
    fn append_kiro(&self, cwd: &Path, turns: &[Turn]) {
        let dir = self.path.parent().unwrap();
        let meta_path = dir.join("session.json");
        let mut meta: Value =
            serde_json::from_str(&fs::read_to_string(&meta_path).unwrap()).unwrap();
        let mode = meta["agentMode"].as_str().unwrap().to_owned();
        let first = fs::metadata(&self.path).map(|log| log.len() == 0).unwrap_or(true);
        let uuid = || uuid::Uuid::new_v4().to_string();
        let mut lines = Vec::new();
        let row = |id: String, at: Timestamp, payload: Value| json!({"id": id, "timestamp": rfc3339(at), "payload": payload});
        if first {
            lines.push(row(
                format!("context_snapshot_{}", uuid()),
                tick(),
                json!({
                    "type": "agent_note",
                    "content": "<session_context>\nOnly the last <session_context> block is \
                                current; it remains current until a later block supersedes it.\n\
                                The current model is Auto (model selected dynamically on the \
                                server).\n</session_context>",
                }),
            ));
        }
        for turn in turns {
            let execution = uuid();
            let tag = format!("prompt_{}", uuid());
            lines.push(row(
                uuid(),
                tick(),
                json!({
                    "type": "user",
                    "content": turn.prompt,
                    "documents": [],
                    "images": [],
                    "_meta": {"kiro": {"userMessageTag": tag}},
                }),
            ));
            lines.push(row(
                format!("{execution}-turn-start"),
                tick(),
                json!({
                    "type": "turn_start",
                    "executionId": execution,
                    "turnId": execution,
                    "boundarySource": "observed",
                    "userMessageTag": tag,
                }),
            ));
            lines.extend(self.kiro_turn(turn, &execution, &mode, None));
            lines.push(row(
                uuid(),
                tick(),
                json!({
                    "type": "session_metadata",
                    "key": "contextUsage",
                    "value": {"usagePercentage": 0.99},
                    "executionId": execution,
                }),
            ));
            // Kiro writes the turn's end last, stamped before the usage and pause rows ahead of
            // it: a reader has to go by file order.
            let ended = tick();
            lines.push(row(
                format!("{execution}-usage"),
                tick(),
                json!({
                    "type": "usage_summary",
                    "promptTurnSummaries": [{
                        "unit": "credit",
                        "unitPlural": "credits",
                        "usage": 0.05,
                        "usedTools": [self.agent.tool()],
                    }],
                    "elapsedTime": 3000,
                    "status": "success",
                    "executionId": execution,
                    "turnId": execution,
                    "requestIds": [uuid()],
                }),
            ));
            lines.push(row(
                format!("{execution}-complete"),
                tick(),
                json!({
                    "type": "session_event",
                    "category": "session_pause",
                    "context": {"executionId": execution, "turnId": execution, "status": "success"},
                }),
            ));
            lines.push(row(
                format!("{execution}-turn-end"),
                ended,
                json!({
                    "type": "turn_end",
                    "stopReason": "end_turn",
                    "executionId": execution,
                    "turnId": execution,
                    "boundarySource": "observed",
                }),
            ));
        }
        if first {
            let system_prompt = format!("You are Kiro, an AI assistant {}.", word());
            lines.push(row(
                format!("session_start_{}_{mode}", self.id),
                tick(),
                json!({
                    "type": "session_start",
                    "agentType": mode,
                    "backgroundExecution": false,
                    "content": system_prompt,
                    "composition": {"schema": 1, "contentChars": system_prompt.len()},
                    "forcedRole": true,
                    "messageId": uuid(),
                }),
            ));
        }
        write_lines(&self.path, &lines);

        meta["lastModifiedAt"] = json!(rfc3339(tick()));
        if meta["title"] == "" {
            meta["title"] = json!(format!("Kiro Session {}", word()));
        }
        let roots = meta["rootPaths"].as_array_mut().unwrap();
        if !roots.iter().any(|root| root == cwd.to_str().unwrap()) {
            roots.push(json!(cwd));
        }
        fs::write(&meta_path, serde_json::to_string_pretty(&meta).unwrap()).unwrap();
    }

    /// The model's rows of `turn` in execution `execution` of a Kiro session in agent mode
    /// `mode`: its reasoning, its `execute_bash` call and the result, and its reply. A
    /// subagent's rows name the subagent (`subExecutionId`).
    fn kiro_turn(
        &self,
        turn: &Turn,
        execution: &str,
        mode: &str,
        subagent: Option<&str>,
    ) -> Vec<Value> {
        let uuid = || uuid::Uuid::new_v4().to_string();
        let mut shared = json!({"executionId": execution, "turnId": execution});
        let mut meta_kiro = json!({"kiro": {"agentMode": mode}});
        if let Some(subagent) = subagent {
            shared["subExecutionId"] = json!(subagent);
            meta_kiro["kiro"]["agentSubtaskId"] = json!(subagent);
        }
        // Every row of a turn carries the turn, and a subagent's the subagent.
        let in_turn = |mut row: Value| {
            row.as_object_mut().unwrap().extend(shared.as_object().unwrap().clone());
            row
        };
        let assistant = |content: &str, operation: &str| {
            in_turn(json!({
                "type": "assistant",
                "content": content,
                "operationType": operation,
                "_meta": meta_kiro,
            }))
        };
        let mut lines = Vec::new();
        let mut row = |id: String, payload: Value| {
            lines.push(json!({"id": id, "timestamp": rfc3339(tick()), "payload": payload}));
        };
        let mut reasoning = assistant(&turn.thinking, "Reasoning");
        reasoning["reasoningSignature"] = json!(".KTR~~sig");
        reasoning["reasoningModelId"] = json!("qdev::auto");
        row(format!("{}-say", uuid()), reasoning);
        // The shell tool's call id wraps the id the model saw: 22 characters, from the random
        // tail of the uuid (its head is the time, the same for two calls in one millisecond).
        let model_call = format!("tooluse_{}", &short()[10..]);
        let call = format!("run_command_{model_call}");
        let mut tool_meta = meta_kiro.clone();
        tool_meta["kiro"]["toolOrigin"] = json!("default");
        row(
            format!("{call}-call"),
            in_turn(json!({
                "type": "tool_call",
                "toolCallId": call,
                "toolName": self.agent.tool(),
                "args": {
                    "command": turn.command,
                    "description": "Run the command",
                    "run_in_background": false,
                },
                "status": "completed",
                "kind": "execute",
                "actionType": "run_command",
                "modelToolUseId": model_call,
                "title": "Run the command",
                "_meta": tool_meta,
            })),
        );
        row(
            format!("{call}-result"),
            in_turn(json!({
                "type": "tool_result",
                "toolCallId": call,
                "content": format!("Output:\n{}\n\n\nExit Code: 0", turn.output),
                "success": true,
                "_meta": meta_kiro,
            })),
        );
        row(format!("{}-say", uuid()), assistant(&turn.reply, "Say"));
        lines
    }

    /// A Kiro subagent `parent` spawned, working through `turns`: its rows in a log of its own
    /// under the parent's directory, ending with the `subagent_response` call that answered the
    /// parent, whose log gets the spawn (`sub_agent_start`, before the subagent's first row, as
    /// Kiro writes it) and the answer (`sub_agent_complete`).
    pub fn kiro_subagent(parent: &Self, turns: &[Turn]) -> Self {
        assert_eq!(parent.agent, Agent::Kiro);
        let dir = parent.path.parent().unwrap();
        let meta: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("session.json")).unwrap()).unwrap();
        let mode = meta["agentMode"].as_str().unwrap().to_owned();
        let sub = uuid::Uuid::new_v4().to_string();
        let execution = uuid::Uuid::new_v4().to_string();
        let spawn = format!("invoke_subagent_tooluse_{}", &short()[10..]);
        let name = format!("worker-{}", word());
        let prompt = turns.first().map(|turn| turn.prompt.clone()).unwrap_or_default();
        let response = turns.last().map(|turn| turn.reply.clone()).unwrap_or_default();
        let kiro_row = |id: String, payload: Value| json!({"id": id, "timestamp": rfc3339(tick()), "payload": payload});
        write_lines(&parent.path, &[kiro_row(
            format!("{spawn}-sub-agent-start"),
            json!({
                "type": "sub_agent_start",
                "parentExecutionId": execution,
                "subSessionId": sub,
                "subAgentName": name,
                "prompt": prompt,
                "explanation": "Delegating the work to a subagent.",
            }),
        )]);

        let mut lines = Vec::new();
        for turn in turns {
            lines.extend(parent.kiro_turn(turn, &execution, &mode, Some(&sub)));
        }
        let answer = format!("tooluse_{}", &short()[10..]);
        lines.push(kiro_row(
            format!("{answer}-call"),
            json!({
                "type": "tool_call",
                "toolCallId": answer,
                "toolName": "subagent_response",
                "args": {"response": response, "files": []},
                "status": "completed",
                "kind": "other",
                "executionId": execution,
                "turnId": execution,
                "actionType": "subagent_response",
                "title": "Subagent Response",
                "subExecutionId": sub,
                "_meta": {"kiro": {"agentMode": mode, "agentSubtaskId": sub, "toolOrigin": "acp"}},
            }),
        ));
        lines.push(kiro_row(
            format!("{answer}-result"),
            json!({
                "type": "tool_result",
                "toolCallId": answer,
                "content": "Response recorded.",
                "success": true,
                "executionId": execution,
                "turnId": execution,
                "subExecutionId": sub,
                "_meta": {"kiro": {"agentMode": mode}},
            }),
        ));
        let subagents = dir.join("sub-executions");
        fs::create_dir_all(&subagents).unwrap();
        let path = subagents.joined(format!("{sub}.jsonl"));
        write_lines(&path, &lines);

        write_lines(&parent.path, &[kiro_row(
            format!("{spawn}-sub-agent-complete"),
            json!({
                "type": "sub_agent_complete",
                "parentExecutionId": execution,
                "subSessionId": sub,
                "response": response,
                "status": "success",
            }),
        )]);
        Self {
            agent: Agent::Kiro,
            id: sub,
            path,
        }
    }

    /// Hermes Agent's session row as its gateway writes it when `hermes` opens a chat (v0.23.0):
    /// `source` `local`, the surface in `created_source`, untitled, its system prompt kept apart
    /// by hash, and open (`ended_at` NULL) until the client closes.
    fn create_hermes(&self, cwd: &Path, started: Timestamp) {
        let db = hermes_open(&self.path);
        let prompt = format!("You are Hermes Agent, an assistant {}.", word());
        let hash = sha256_hex(&prompt);
        db.execute("INSERT OR IGNORE INTO system_prompts (hash, prompt) VALUES (?1, ?2)", [
            &hash, &prompt,
        ])
        .unwrap();
        let config = json!({
            "gateway_runtime": {
                "provider": "openrouter",
                "base_url": "https://openrouter.ai/api/v1",
                "api_mode": "chat_completions",
                "fallback_active": false,
            },
        });
        hermes_insert(
            &db,
            "sessions",
            &json!({
                "id": self.id,
                "source": "local",
                "created_source": "cli",
                "session_key": format!("agent:main:local:dm:{}", self.id),
                "origin_json": json!({"platform": "local", "chat_id": self.id, "chat_type": "dm"}).to_string(),
                "model": "xiaomi/mimo-v2.5-pro",
                "model_config": config.to_string(),
                "system_prompt_hash": hash,
                "started_at": secs(started),
                "cwd": cwd,
                "last_activity_at": secs(started),
                "profile_name": hermes_profile(&self.path).unwrap_or_else(|| "default".to_owned()),
            }),
        );
    }

    /// Hermes's rows, each committed as it lands, as the gateway flushes them: per turn the
    /// prompt, the model's `terminal` call with its reasoning and no text, the call's result, and
    /// the reply. A turn holds a lease on the session from before its prompt until its reply.
    /// The session is titled at the start of its first turn, as `maybe_auto_title` does, and is
    /// open while the turns run: a resume clears `ended_at`, and closing the client sets it.
    /// Hermes restores the session's own directory on resume, so the session's `cwd` stays put.
    fn append_hermes(&self, turns: &[Turn]) {
        let mut db = hermes_open(&self.path);
        db.execute("UPDATE sessions SET ended_at = NULL, end_reason = NULL WHERE id = ?1", [
            &self.id
        ])
        .unwrap();
        for turn in turns {
            let call = format!("call-{}", uuid::Uuid::new_v4());
            let call_uid = short();
            let at = secs(tick());
            let tx = db.transaction().unwrap();
            hermes_insert(
                &tx,
                "session_turn_leases",
                &json!({
                    "conversation_id": self.id,
                    "holder": format!("pid={}:turn={}:platform=cli", std::process::id(), &short()[24..]),
                    "acquired_at": at,
                    "expires_at": at + 300.0,
                }),
            );
            tx.execute(
                "UPDATE sessions SET title = ?2, title_source = 'derived' WHERE id = ?1 AND title \
                 IS NULL",
                rusqlite::params![self.id, format!("Hermes session {}", word())],
            )
            .unwrap();
            self.hermes_message(&tx, &json!({
                "role": "user",
                "content": turn.prompt,
                "platform_message_id": short(),
                "display_metadata": json!({"gateway_input_owner": uuid::Uuid::new_v4(), "submission_id": short()}).to_string(),
            }));
            tx.commit().unwrap();

            let tx = db.transaction().unwrap();
            let arguments = json!({"command": turn.command}).to_string();
            self.hermes_message(&tx, &json!({
                "role": "assistant",
                "content": "",
                "tool_calls": json!([{
                    "id": call,
                    "call_id": call,
                    "response_item_id": format!("fc_{call}"),
                    "type": "function",
                    "function": {"name": self.agent.tool(), "arguments": arguments},
                }]).to_string(),
                "finish_reason": "tool_calls",
                "reasoning": turn.thinking,
                "reasoning_content": turn.thinking,
                "reasoning_details": json!([{"type": "reasoning.text", "text": turn.thinking, "format": "unknown", "index": 0}]).to_string(),
                "tool_call_uids": json!({&call: call_uid}).to_string(),
            }));
            tx.execute(
                "UPDATE sessions SET tool_call_count = tool_call_count + 1 WHERE id = ?1",
                [&self.id],
            )
            .unwrap();
            tx.commit().unwrap();

            let tx = db.transaction().unwrap();
            self.hermes_message(
                &tx,
                &json!({
                    "role": "tool",
                    "content": hermes_terminal_result(&turn.output, 0),
                    "tool_call_id": call,
                    "tool_name": self.agent.tool(),
                    "tool_call_uid": call_uid,
                }),
            );
            tx.commit().unwrap();

            let tx = db.transaction().unwrap();
            self.hermes_message(
                &tx,
                &json!({
                    "role": "assistant",
                    "content": turn.reply,
                    "finish_reason": "stop",
                }),
            );
            tx.execute("DELETE FROM session_turn_leases WHERE conversation_id = ?1", [&self.id])
                .unwrap();
            tx.commit().unwrap();
        }
        db.execute(
            "UPDATE sessions SET ended_at = ?2, end_reason = 'cli_close' WHERE id = ?1",
            rusqlite::params![self.id, secs(tick())],
        )
        .unwrap();
    }

    /// Hermes's `/undo`: the session's last turn, from its last prompt on, is marked no longer in
    /// the conversation, with `active = 0` and `compacted = 0`. Its rows are kept, and
    /// `rewind_count` goes up.
    pub fn undo_hermes(&self) {
        assert_eq!(self.agent, Agent::Hermes);
        let db = hermes_open(&self.path);
        db.execute(
            "UPDATE messages SET active = 0, compacted = 0 WHERE session_id = ?1 AND id >= \
             (SELECT max(id) FROM messages WHERE session_id = ?1 AND role = 'user')",
            [&self.id],
        )
        .unwrap();
        db.execute("UPDATE sessions SET rewind_count = rewind_count + 1 WHERE id = ?1", [&self.id])
            .unwrap();
    }

    /// One row of this session's `messages`, with what every row carries, and the session's
    /// counts and activity bumped to match.
    fn hermes_message(&self, db: &rusqlite::Connection, row: &Value) {
        let at = secs(tick());
        let mut row = row.clone();
        let fields = row.as_object_mut().unwrap();
        fields.insert("session_id".into(), json!(self.id));
        fields.insert("timestamp".into(), json!(at));
        fields.insert("message_uid".into(), json!(short()));
        hermes_insert(db, "messages", &row);
        db.execute(
            "UPDATE sessions SET message_count = message_count + 1, last_activity_at = ?2 WHERE \
             id = ?1",
            rusqlite::params![self.id, at],
        )
        .unwrap();
    }

    fn append_pi(&self, turns: &[Turn]) {
        let mut parent = self.last("id");
        let mut lines = Vec::new();
        let mut entry = |message: Value| {
            let id = short()[24..].to_owned();
            let at = tick();
            let mut message = message;
            message["timestamp"] = json!(at.as_millisecond());
            lines.push(json!({
                "type": "message",
                "id": id,
                "parentId": parent,
                "timestamp": rfc3339(at),
                "message": message,
            }));
            parent = Some(id);
        };
        let usage = json!({
            "input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 15,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
        });
        for turn in turns {
            let call = format!("toolu_{}", short());
            entry(json!({"role": "user", "content": [{"type": "text", "text": turn.prompt}]}));
            entry(json!({
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": turn.thinking},
                    {"type": "toolCall", "id": call, "name": self.agent.tool(), "arguments": {"command": turn.command}},
                ],
                "api": "anthropic-messages",
                "provider": "anthropic",
                "model": "claude-opus-5-5",
                "usage": usage,
                "stopReason": "toolUse",
            }));
            entry(json!({
                "role": "toolResult",
                "toolCallId": call,
                "toolName": self.agent.tool(),
                "content": [{"type": "text", "text": turn.output}],
                "isError": false,
            }));
            entry(json!({
                "role": "assistant",
                "content": [{"type": "text", "text": turn.reply}],
                "api": "anthropic-messages",
                "provider": "anthropic",
                "model": "claude-opus-5-5",
                "usage": usage,
                "stopReason": "stop",
            }));
        }
        write_lines(&self.path, &lines);
    }

    fn append_opencode(&self, cwd: &Path, turns: &[Turn]) {
        let home = self.path.ancestors().nth(4).unwrap();
        let mut events = Vec::new();
        for turn in turns {
            let (asked, answered) = (tick(), tick());
            let (user, assistant) = (format!("msg_{}", short()), format!("msg_{}", short()));
            // A part's own clock, else the time it was written, orders it.
            let part = |message: &str, part: Value, at: Timestamp| {
                let mut part = part;
                part["id"] = json!(format!("prt_{}", short()));
                part["messageID"] = json!(message);
                part["sessionID"] = json!(self.id);
                (
                    "message.part.updated.1",
                    json!({"sessionID": self.id, "part": part, "time": at.as_millisecond()}),
                )
            };
            let done = |at: Timestamp| json!({"start": at.as_millisecond(), "end": tick().as_millisecond()});
            events.push(("message.updated.1", json!({
                "sessionID": self.id,
                "info": {"id": user, "sessionID": self.id, "role": "user", "time": {"created": asked.as_millisecond()}},
            })));
            events.push(part(&user, json!({"type": "text", "text": turn.prompt}), asked));
            events.push((
                "message.updated.1",
                json!({
                    "sessionID": self.id,
                    "info": {
                        "id": assistant,
                        "sessionID": self.id,
                        "role": "assistant",
                        "parentID": user,
                        "modelID": "claude-opus-5-5",
                        "providerID": "anthropic",
                        "path": {"cwd": cwd, "root": cwd},
                        "time": {"created": answered.as_millisecond()},
                    },
                }),
            ));
            events.push(part(
                &assistant,
                json!({"type": "reasoning", "text": turn.thinking, "time": done(answered)}),
                answered,
            ));
            events.push(part(
                &assistant,
                json!({
                    "type": "tool",
                    "callID": format!("call_{}", short()),
                    "tool": self.agent.tool(),
                    "state": {
                        "status": "completed",
                        "input": {"command": turn.command},
                        "output": turn.output,
                        "time": done(answered),
                    },
                }),
                answered,
            ));
            events.push(part(
                &assistant,
                json!({"type": "text", "text": turn.reply, "time": done(answered)}),
                answered,
            ));
        }
        opencode_events(home, &events);
    }
}

/// One line of a Copilot event log: `data` under `kind`, after the event `parent`.
fn copilot_event(kind: &str, parent: Option<&str>, data: &Value) -> Value {
    json!({
        "type": kind,
        "data": data,
        "id": uuid::Uuid::new_v4().to_string(),
        "parentId": parent,
        "timestamp": rfc3339(tick()),
    })
}

fn write_lines(path: &Path, lines: &[Value]) {
    let mut file = fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.to_string());
        text.push('\n');
    }
    // One write, so the daemon never reads half a turn.
    file.write_all(text.as_bytes()).unwrap();
}

/// Grok Build's directory for the sessions of the project at `cwd`: its path percent-encoded, all
/// but the unreserved characters.
fn grok_workspace(cwd: &Path) -> String {
    cwd.display()
        .to_string()
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Kiro's bucket for sessions started in `cwd`: the first 16 hex digits of the SHA-256 of the
/// workspace paths, which for the CLI is `cwd` alone, without a trailing slash.
fn kiro_bucket(cwd: &Path) -> String {
    sha256_hex(cwd.to_str().unwrap().trim_end_matches('/'))[..16].to_owned()
}

/// Claude Code's directory for the project at `cwd`: every character but a letter or digit a dash.
fn claude_project(cwd: &Path) -> String {
    cwd.display()
        .to_string()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// opencode's database: the event log it records sessions in, and the tables it projects them
/// into.
fn opencode_db(home: &Path) {
    let path = Agent::Opencode.root(home);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE event (id TEXT PRIMARY KEY, aggregate_id TEXT NOT NULL, seq INTEGER NOT \
         NULL, type TEXT NOT NULL, data TEXT NOT NULL);
         CREATE UNIQUE INDEX event_aggregate_seq_idx ON event (aggregate_id, seq);
         CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL, title \
         TEXT NOT NULL, revert TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT \
         NULL);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER \
         NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT \
         NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);",
    )
    .unwrap();
}

/// Append `events` to opencode's event log, each continuing its session's sequence, and project
/// them, in one transaction as opencode commits them.
fn opencode_events(home: &Path, events: &[(&str, Value)]) {
    let mut db = rusqlite::Connection::open(Agent::Opencode.root(home)).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
    let tx = db.transaction().unwrap();
    for (kind, data) in events {
        let session = data["sessionID"].as_str().unwrap();
        tx.execute(
            "INSERT INTO event (id, aggregate_id, seq, type, data) VALUES (?1, ?2, (SELECT \
             coalesce(max(seq), -1) + 1 FROM event WHERE aggregate_id = ?2), ?3, ?4)",
            rusqlite::params![format!("evt_{}", short()), session, kind, data.to_string()],
        )
        .unwrap();
        // The projections keep a row's info without the ids their columns hold.
        let without = |value: &Value, keys: &[&str]| {
            let mut value = value.clone();
            for key in keys {
                value.as_object_mut().unwrap().remove(*key);
            }
            value.to_string()
        };
        match *kind {
            "session.created.1" => {
                let info = &data["info"];
                tx.execute(
                    "INSERT INTO session (id, directory, title, time_created, time_updated) \
                     VALUES (?1, ?2, ?3, ?4, ?4)",
                    rusqlite::params![
                        session,
                        info["directory"].as_str(),
                        info["title"].as_str(),
                        info["time"]["created"].as_i64()
                    ],
                )
                .unwrap();
            }
            "session.updated.1" => {
                let info = &data["info"];
                tx.execute(
                    "UPDATE session SET title = ?2, time_updated = ?3 WHERE id = ?1",
                    rusqlite::params![
                        session,
                        info["title"].as_str(),
                        info["time"]["updated"].as_i64()
                    ],
                )
                .unwrap();
            }
            "message.updated.1" => {
                let info = &data["info"];
                let created = info["time"]["created"].as_i64();
                tx.execute(
                    "INSERT INTO message (id, session_id, time_created, time_updated, data) \
                     VALUES (?1, ?2, ?3, ?3, ?4)",
                    rusqlite::params![
                        info["id"].as_str(),
                        session,
                        created,
                        without(info, &["id", "sessionID"])
                    ],
                )
                .unwrap();
            }
            _ => {
                let part = &data["part"];
                tx.execute(
                    "INSERT INTO part (id, message_id, session_id, time_created, time_updated, \
                     data) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                    rusqlite::params![
                        part["id"].as_str(),
                        part["messageID"].as_str(),
                        session,
                        data["time"].as_i64(),
                        without(part, &["id", "messageID", "sessionID"])
                    ],
                )
                .unwrap();
            }
        }
    }
    tx.commit().unwrap();
}

/// The store of Hermes profile `profile` under `home`: `hermes -p <profile>` runs with
/// `HERMES_HOME` set to that profile's directory.
pub fn hermes_profile_store(home: &Path, profile: &str) -> PathBuf {
    home.join(".hermes/profiles").joined(profile).joined("state.db")
}

/// Lay out Hermes profile `profile` under `home` as `hermes profile create` leaves it, its store
/// opened once.
pub fn install_hermes_profile(home: &Path, profile: &str) {
    hermes_db(&hermes_profile_store(home, profile));
}

/// The two events Hermes's `terminal` tool fires for running `command` in `cwd` in session
/// `session`, printing `output` and exiting with `exit_code`, as the atuin plugin hands them to
/// `atuin hook hermes`: Hermes's own `pre_tool_call` and `post_tool_call` arguments, named by
/// `hook_event_name`, with the `cwd` the plugin looks up.
pub fn hermes_hook_events(
    session: &str,
    command: &str,
    cwd: &Path,
    output: &str,
    exit_code: i64,
) -> [Value; 2] {
    let call = format!("call-{}", uuid::Uuid::new_v4());
    let turn = format!("{session}:{session}:{}", &short()[24..]);
    let pre = json!({
        "hook_event_name": "pre_tool_call",
        "tool_name": "terminal",
        "args": {"command": command},
        "task_id": session,
        "session_id": session,
        "tool_call_id": call,
        "turn_id": turn,
        "api_request_id": format!("{turn}:api:1"),
        "middleware_trace": [],
        "conversation_id": session,
        "telemetry_schema_version": "hermes.observer.v1",
        "cwd": cwd,
    });
    let mut post = pre.clone();
    let fields = post.as_object_mut().unwrap();
    fields.insert("hook_event_name".into(), json!("post_tool_call"));
    fields.insert("result".into(), json!(hermes_terminal_result(output, exit_code)));
    fields.insert("duration_ms".into(), json!(922));
    fields.insert(
        "status".into(),
        json!(if exit_code == 0 {
            "ok"
        } else {
            "error"
        }),
    );
    fields.insert("error_type".into(), Value::Null);
    fields.insert("error_message".into(), Value::Null);
    [pre, post]
}

/// The profile whose store is at `path`, if any but the root's (which Hermes names `default`).
pub fn hermes_profile(path: &Path) -> Option<String> {
    let dir = path.parent()?;
    let parent = dir.parent()?.file_name()?;
    (parent == "profiles").then(|| dir.file_name().unwrap().to_string_lossy().into_owned())
}

/// A Hermes store at `path` as Hermes leaves it after its first open: the tables, in WAL mode.
fn hermes_db(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.pragma_update(None, "journal_mode", "wal").unwrap();
    db.execute_batch(include_str!("../../../atuin-common/tests/fixtures/hermes/schema.sql"))
        .unwrap();
}

/// A connection to the Hermes store at `path`. Each is closed when dropped, so between writes no
/// connection holds the store, as when Hermes is idle: SQLite then removes `-wal` and `-shm`.
fn hermes_open(path: &Path) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(path).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
    db
}

/// Insert `row`, an object of column names to values, into `table`.
fn hermes_insert(db: &rusqlite::Connection, table: &str, row: &Value) {
    let row = row.as_object().unwrap();
    let columns: Vec<&str> = row.keys().map(String::as_str).collect();
    let marks: Vec<String> = (1..=columns.len()).map(|i| format!("?{i}")).collect();
    let values: Vec<rusqlite::types::Value> = row
        .values()
        .map(|value| match value {
            Value::Null => rusqlite::types::Value::Null,
            Value::Number(n) if n.is_i64() => rusqlite::types::Value::Integer(n.as_i64().unwrap()),
            Value::Number(n) => rusqlite::types::Value::Real(n.as_f64().unwrap()),
            Value::String(s) => rusqlite::types::Value::Text(s.clone()),
            other => rusqlite::types::Value::Text(other.to_string()),
        })
        .collect();
    db.execute(
        &format!("INSERT INTO {table} ({}) VALUES ({})", columns.join(", "), marks.join(", ")),
        rusqlite::params_from_iter(values),
    )
    .unwrap();
}

/// What Hermes's `terminal` tool returns for a command that printed `output` and exited with
/// `exit_code`, as Python's `json.dumps` writes it.
pub fn hermes_terminal_result(output: &str, exit_code: i64) -> String {
    format!(
        "{{\"output\": {}, \"exit_code\": {exit_code}, \"error\": null}}",
        serde_json::to_string(output).unwrap()
    )
}

/// Unix seconds, as Hermes stamps its rows.
fn secs(at: Timestamp) -> f64 {
    // Milliseconds since 1970 need far fewer than an f64's 53 bits: the cast is exact.
    #[allow(clippy::cast_precision_loss)]
    let ms = at.as_millisecond() as f64;
    ms / 1000.0
}

fn sha256_hex(text: impl AsRef<[u8]>) -> String {
    use atuin_common::slice::ByteSliceExt as _;
    use sha2::Digest as _;
    sha2::Sha256::digest(text.as_ref()).to_hex()
}

/// What `hermes [-p <profile>] atuin import <file>` does with atuin's plugin installed, as the
/// gateway's `session.mutate import` does it: the session row into `$HERMES_HOME/state.db` with
/// its columns as given, each message under a fresh `messages.id` with its `message_uid` kept, and
/// one JSON line saying so. A list of content parts becomes Hermes's multimodal content. An id the
/// store holds is refused `revision_conflict`, and a title it holds `storage_unavailable`.
const HERMES_IMPORT: &str = r#"
import json, os, sqlite3, sys

args = sys.argv[1:]
row = json.load(open(args[args.index("import") + 1]))
db = sqlite3.connect(os.path.join(os.environ["HERMES_HOME"], "state.db"), timeout=10)

def text(value):
    return value if value is None or isinstance(value, str) else json.dumps(value)

# A list of parts is multimodal content, stored under Hermes's prefix; a string as given,
# unless it starts with the prefix, which Hermes wraps so it can't be taken for parts.
def content(value):
    if isinstance(value, list) or (isinstance(value, str) and value.startswith("\x00json:")):
        return "\x00json:" + json.dumps(value)
    return text(value)

def refuse(error):
    print(json.dumps({"ok": False, "error": error}))
    sys.exit(1)

if db.execute("SELECT 1 FROM sessions WHERE id = ?", (row["id"],)).fetchone():
    refuse("revision_conflict")
columns = ["id", "source", "title", "cwd", "model", "model_config", "parent_session_id",
           "started_at", "ended_at", "end_reason", "git_branch"]
try:
    with db:
        db.execute(
            "INSERT INTO sessions (%s) VALUES (%s)" % (", ".join(columns), ", ".join("?" * len(columns))),
            [text(row.get(c)) for c in columns],
        )
        fields = ["role", "content", "tool_call_id", "tool_calls", "tool_name", "timestamp",
                  "finish_reason", "reasoning", "display_kind", "display_metadata", "message_uid"]
        for m in row["messages"]:
            db.execute(
                "INSERT INTO messages (session_id, %s) VALUES (?, %s)" % (", ".join(fields), ", ".join("?" * len(fields))),
                [row["id"]] + [content(m.get(f)) if f == "content" else text(m.get(f)) for f in fields],
            )
except sqlite3.IntegrityError:
    refuse("storage_unavailable")
print(json.dumps({"ok": True, "receipt": {"imported": 1, "skipped": 0}}))
"#;

/// Stand-ins for the agents' executables, in `PATH` ahead of anything installed: each prints how
/// it was run and where, and exits. `hermes atuin import` imports too, as [`HERMES_IMPORT`] says.
pub fn install_fakes(bin: &Path, agents: &[Agent]) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::create_dir_all(bin).unwrap();
    for agent in agents {
        let path = bin.join(agent.program());
        let import = if *agent == Agent::Hermes {
            let script = bin.join("hermes-import.py");
            fs::write(&script, HERMES_IMPORT).unwrap();
            format!(
                "case \" $* \" in *\" atuin import \"*) exec python3 '{}' \"$@\";; esac\n",
                script.display()
            )
        } else if *agent == Agent::Kimi {
            r#"[ "$#" -eq 2 ] && [ "$1" = -S ] || exit 1
"#
            .to_owned()
        } else {
            String::new()
        };
        fs::write(
            &path,
            format!("#!/bin/sh\n{import}echo \"AGENT-RAN {} $* IN $PWD\"\n", agent.program()),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// The line a fake agent prints when run with `args` in `cwd`.
pub fn ran(agent: Agent, args: &str, cwd: &Path) -> String {
    format!("AGENT-RAN {} {args} IN {}", agent.program(), cwd.display())
}

/// A Grok Build 2.0 ("unified") session: its agent host's store,
/// `.grok/agent-host/sessions/<id>/session.sqlite`, each message a JSON blob keyed by its SHA-256
/// and the conversation a protobuf root blob listing them, named by the session's manifest.
pub struct GrokHostSession {
    pub id: String,
    path: PathBuf,
    cwd: PathBuf,
    messages: Vec<Value>,
}

impl GrokHostSession {
    /// Write a new session under `home`, working in `cwd`.
    pub fn create(home: &Path, cwd: &Path, turns: &[Turn]) -> Self {
        let id = Agent::Grok.new_id();
        let dir = home.join(".grok/agent-host/sessions").joined(&id);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.joined("session.sqlite");
        let db = rusqlite::Connection::open(&path).unwrap();
        for table in ["cursorDiskKV", "ItemTable"] {
            db.execute(
                &format!("CREATE TABLE {table} (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)"),
                [],
            )
            .unwrap();
        }
        let info = format!("<user_info>\nWorkspace Path: {}\n</user_info>", cwd.display());
        let mut session = Self {
            id,
            path,
            cwd: cwd.to_owned(),
            messages: vec![
                json!({"role": "system", "content": "You are an AI coding assistant, powered by Grok."}),
                json!({"role": "user", "content": [{"type": "text", "text": info}]}),
            ],
        };
        session.append(turns);
        session
    }

    /// Carry the session on with `turns`, as Grok Build does: a new root listing every message.
    pub fn append(&mut self, turns: &[Turn]) {
        for turn in turns {
            let call = format!("call-{}-0", short());
            self.messages.extend([
                json!({"role": "user", "content": [{"type": "text", "text": format!("<user_query>\n{}\n</user_query>", turn.prompt)}]}),
                json!({"role": "assistant", "content": [
                    {"type": "reasoning", "text": turn.thinking},
                    {"type": "tool-call", "toolCallId": call, "toolName": "Shell", "args": {"command": turn.command}},
                ]}),
                json!({"role": "tool", "content": [{"type": "tool-result", "toolCallId": call, "toolName": "Shell", "result": format!("exit: 0\n{}", turn.output)}]}),
                json!({"role": "assistant", "content": [{"type": "text", "text": turn.reply}]}),
            ]);
        }
        let db = rusqlite::Connection::open(&self.path).unwrap();
        let put = |data: &[u8]| {
            let hash = sha256_hex(data);
            db.execute("INSERT INTO cursorDiskKV VALUES (?1, ?2)", rusqlite::params![
                format!("agentKv:blob:{hash}"),
                data
            ])
            .unwrap();
            hash
        };
        let mut root = Vec::new();
        for message in &self.messages {
            let hash = put(message.to_string().as_bytes());
            root.push(0x0a);
            root.push(32);
            root.extend((0..32).map(|i| u8::from_str_radix(&hash[i * 2..i * 2 + 2], 16).unwrap()));
        }
        let uri = format!("file://{}", self.cwd.display());
        root.push(0x4a);
        let mut len = uri.len();
        while len >= 0x80 {
            root.push(u8::try_from(len & 0x7f).unwrap() | 0x80);
            len >>= 7;
        }
        root.push(u8::try_from(len).unwrap());
        root.extend(uri.bytes());
        let manifest = json!({
            "sessionId": self.id,
            "origin": "host-native",
            "createdAtMs": tick().as_millisecond(),
            "latestRootBlobIdHex": put(&root),
        });
        db.execute("INSERT INTO ItemTable VALUES ('agentHost:sessionManifest', ?1)", [manifest
            .to_string()
            .into_bytes()])
            .unwrap();
    }
    /// The messages of the session as its store now lists them, as JSON lines.
    pub fn read(&self) -> String {
        let db = rusqlite::Connection::open(&self.path).unwrap();
        let blob = |key: &str| -> Vec<u8> {
            db.query_row("SELECT value FROM cursorDiskKV WHERE key = ?1", [key], |r| r.get(0))
                .unwrap()
        };
        let manifest: Vec<u8> = db
            .query_row(
                "SELECT CAST(value AS BLOB) FROM ItemTable WHERE key = 'agentHost:sessionManifest'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let manifest: Value = serde_json::from_slice(&manifest).unwrap();
        let root =
            blob(&format!("agentKv:blob:{}", manifest["latestRootBlobIdHex"].as_str().unwrap()));
        let mut lines = String::new();
        let mut at = 0;
        // Field 1 entries are 0x0a, 32, then the id; the rest is skipped by its wire type.
        while at < root.len() {
            let (key, len_at) = varint(&root, at);
            let (len, start) = match key & 7 {
                2 => varint(&root, len_at),
                0 => (u64::try_from(varint(&root, len_at).1 - len_at).unwrap(), len_at),
                1 => (8, len_at),
                _ => (4, len_at),
            };
            let end = start + usize::try_from(len).unwrap();
            if key == 0x0a {
                let id: String = root[start..end].iter().map(|b| format!("{b:02x}")).collect();
                lines.push_str(&String::from_utf8(blob(&format!("agentKv:blob:{id}"))).unwrap());
                lines.push('\n');
            }
            at = end;
        }
        lines
    }
}

/// The varint at `at` of `buf`, and where what follows it starts.
fn varint(buf: &[u8], mut at: usize) -> (u64, usize) {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let byte = buf[at];
        at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            break;
        }
    }
    (value, at)
}
