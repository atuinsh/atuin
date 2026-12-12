//! The shell commands of agents that the threads hold, for agents whose hooks didn't record them.

use std::collections::{HashMap, HashSet};
use std::pin::pin;

use atuin_client::ai_session::{
    AiSessionDatabase, DbError, HarnessKind, HarnessSession, ToolBlock, ToolTraffic,
};
use atuin_client::history::{AuthorKind, FirstAgentCommand, History, HistoryImported};
use atuin_common::harnesstools::access::Access;
use atuin_common::harnesstools::session::ToolCallId;
use atuin_common::secrets::contains_secret;
use atuin_domain::record::CmdOrigin;
use futures_util::TryStreamExt as _;
use jiff::Timestamp;

use crate::command::client::wrapped::period::WrappedYear;

/// The author name that the hooks of the agent that `harness` names record, or `None` for a
/// harness that Atuin doesn't know.
const fn harness_author(harness: HarnessKind) -> Option<&'static str> {
    match harness {
        HarnessKind::Amp => Some("amp"),
        HarnessKind::Antigravity => Some("antigravity"),
        HarnessKind::ClaudeCode => Some("claude-code"),
        HarnessKind::Codex => Some("codex"),
        HarnessKind::Copilot => Some("copilot"),
        HarnessKind::Grok => Some("grok"),
        HarnessKind::Hermes => Some("hermes"),
        HarnessKind::Kiro => Some("kiro"),
        HarnessKind::Omp => Some("omp"),
        HarnessKind::Opencode => Some("opencode"),
        HarnessKind::Pi => Some("pi"),
        HarnessKind::Vibe => Some("vibe"),
        HarnessKind::GeminiApp | HarnessKind::Unknown => None,
    }
}

/// Every harness that has an author.
const HARNESSES: [HarnessKind; 12] = [
    HarnessKind::Amp,
    HarnessKind::Antigravity,
    HarnessKind::ClaudeCode,
    HarnessKind::Codex,
    HarnessKind::Copilot,
    HarnessKind::Grok,
    HarnessKind::Hermes,
    HarnessKind::Kiro,
    HarnessKind::Omp,
    HarnessKind::Opencode,
    HarnessKind::Pi,
    HarnessKind::Vibe,
];

/// Reads the commands that agents ran in `year` from the tool calls in the threads, as history
/// rows of the agents.
///
/// A harness contributes the calls from before the first command that the hooks of the same agent
/// recorded, which `hooked` lists over all of history, and all of its calls if the hooks recorded
/// none.
pub async fn read(
    db: &AiSessionDatabase,
    year: &WrappedYear,
    hooked: &[FirstAgentCommand],
) -> Result<Vec<History>, DbError> {
    let cutoffs: HashMap<HarnessKind, Timestamp> = HARNESSES
        .into_iter()
        .filter_map(|harness| {
            let author = harness_author(harness)?;
            let first = hooked.iter().find(|first| first.author == author)?;
            Some((harness, first.at))
        })
        .collect();
    let until = year.end + jiff::SignedDuration::from_nanos(1);
    let origin = CmdOrigin::probe_current();
    let mut traffic = pin!(db.tool_traffic(year.start, until, &cutoffs));
    let mut rows = Vec::new();
    let mut current: Option<SessionCalls> = None;
    while let Some(message) = traffic.try_next().await? {
        if current.as_ref().is_none_or(|calls| calls.session != message.session) {
            rows.extend(current.take().into_iter().flat_map(SessionCalls::into_rows));
            let author = harness_author(message.session.harness);
            current = author
                .map(|author| SessionCalls::new(author, message.session.clone(), origin.clone()));
        }
        if let Some(calls) = &mut current {
            calls.add(message);
        }
    }
    rows.extend(current.into_iter().flat_map(SessionCalls::into_rows));
    Ok(rows)
}

/// A shell tool call of a thread.
struct Call {
    id: ToolCallId,
    at: Timestamp,
    cwd: Option<String>,
    commands: Vec<String>,
}

/// The shell calls of one thread and the outcomes of its tool calls.
struct SessionCalls {
    session: HarnessSession,
    author: &'static str,
    /// The origin that every row of the thread has, which the rows share because probing the
    /// current origin for each row would cost a system call.
    origin: CmdOrigin,
    calls: Vec<Call>,
    failed: HashSet<ToolCallId>,
}

impl SessionCalls {
    fn new(author: &'static str, session: HarnessSession, origin: CmdOrigin) -> Self {
        Self {
            session,
            author,
            origin,
            calls: Vec::new(),
            failed: HashSet::new(),
        }
    }

    fn add(&mut self, message: ToolTraffic) {
        for block in message.blocks {
            match block {
                ToolBlock::Use(call) => {
                    let commands: Vec<String> = Access::all(&call.name, &call.input)
                        .0
                        .into_iter()
                        .filter_map(|access| access.command)
                        .filter(|command| !command.trim().is_empty() && !contains_secret(command))
                        .collect();
                    if !commands.is_empty() {
                        self.calls.push(Call {
                            id: call.id,
                            at: message.timestamp,
                            cwd: message.cwd.clone(),
                            commands,
                        });
                    }
                }
                ToolBlock::Result(result) => {
                    if result.error {
                        self.failed.insert(result.call);
                    }
                }
            }
        }
    }

    fn into_rows(self) -> impl Iterator<Item = History> {
        let Self {
            session,
            author,
            origin,
            calls,
            failed,
        } = self;
        let session = session.session.as_ref().to_owned();
        calls.into_iter().flat_map(move |call| {
            let exit = i64::from(failed.contains(&call.id));
            let cwd = call.cwd.unwrap_or_else(|| HistoryImported::UNKNOWN_CWD.to_owned());
            let (session, origin) = (session.clone(), origin.clone());
            call.commands.into_iter().map(move |command| {
                History::import()
                    .timestamp(call.at)
                    .command(command)
                    .cwd(cwd.clone())
                    .exit(exit)
                    .session(session.clone())
                    .cmd_origin(origin.clone())
                    .author(author)
                    .author_kind(Some(AuthorKind::Agent))
                    .build()
                    .into()
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use atuin_client::ai_session::{Message, NativeSessionId, SourceId};
    use atuin_client::history::KNOWN_AGENTS;
    use atuin_common::harnesstools::session::{Content, ParentKind, Role, ToolResult, ToolUse};
    use atuin_domain::record::RecordId;
    use jiff::SignedDuration;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use rstest::{fixture, rstest};
    use serde_json::{Value, json};

    use super::*;

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    #[fixture]
    async fn db() -> AiSessionDatabase {
        AiSessionDatabase::in_memory().await.unwrap()
    }

    /// What the result of a tool call says.
    #[derive(Clone, Copy)]
    enum Outcome {
        Succeeded,
        Failed,
        Missing,
    }

    struct Call {
        name: &'static str,
        input: Value,
        outcome: Outcome,
    }

    impl Call {
        fn bash(command: &str, outcome: Outcome) -> Self {
            Self {
                name: "Bash",
                input: json!({"command": command}),
                outcome,
            }
        }
    }

    fn day(year: &WrappedYear, days: i64) -> Timestamp {
        year.start + SignedDuration::from_hours(24 * days)
    }

    fn message(
        harness: HarnessKind,
        id: &str,
        index: i64,
        at: Timestamp,
        role: Role,
        content: Vec<Content>,
    ) -> Message {
        Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(HarnessSession {
                harness,
                session: NativeSessionId::from(id.to_owned()),
            })
            .source_id(SourceId::from(format!("{id}-{index}")))
            .timestamp(at)
            .role(role)
            .content(content)
            .cwd(Some("/work".into()))
            .build()
    }

    /// Stores a thread that started at `start` and made `calls`, each an hour after the previous.
    async fn store(
        db: &AiSessionDatabase,
        harness: HarnessKind,
        id: &str,
        start: Timestamp,
        calls: Vec<Call>,
    ) {
        let prompt = vec![Content::Text("go".to_owned())];
        db.append(&message(harness, id, 0, start, Role::User, prompt)).await.unwrap();
        for (index, call) in (0_i64..).zip(calls) {
            let at = start + SignedDuration::from_hours(index + 1);
            let call_id = ToolCallId::from(format!("{id}-call-{index}"));
            let tool_use = Content::ToolUse(ToolUse {
                id: call_id.clone(),
                name: call.name.to_owned(),
                input: call.input,
            });
            let uses = message(harness, id, 2 * index + 1, at, Role::Assistant, vec![tool_use]);
            db.append(&uses).await.unwrap();
            let error = match call.outcome {
                Outcome::Missing => continue,
                Outcome::Failed => true,
                Outcome::Succeeded => false,
            };
            let result = Content::ToolResult(ToolResult {
                call: call_id,
                output: Value::from("output ".repeat(100)),
                error,
            });
            let at = at + SignedDuration::from_secs(5);
            let reply = message(harness, id, 2 * index + 2, at, Role::Tool, vec![result]);
            db.append(&reply).await.unwrap();
        }
    }

    /// The first command that the hooks of the agent `author` recorded, at `at`.
    fn hooked(author: &str, at: Timestamp) -> FirstAgentCommand {
        FirstAgentCommand {
            author: author.to_owned(),
            at,
        }
    }

    fn commands(rows: &[History]) -> Vec<&str> {
        rows.iter().map(|row| row.command.as_str()).collect()
    }

    #[rstest]
    #[case(HarnessKind::Amp, "amp")]
    #[case(HarnessKind::Antigravity, "antigravity")]
    #[case(HarnessKind::ClaudeCode, "claude-code")]
    #[case(HarnessKind::Codex, "codex")]
    #[case(HarnessKind::Copilot, "copilot")]
    #[case(HarnessKind::Grok, "grok")]
    #[case(HarnessKind::Hermes, "hermes")]
    #[case(HarnessKind::Kiro, "kiro")]
    #[case(HarnessKind::Omp, "omp")]
    #[case(HarnessKind::Opencode, "opencode")]
    #[case(HarnessKind::Pi, "pi")]
    #[case(HarnessKind::Vibe, "vibe")]
    fn harnesses_have_the_author_that_their_hooks_record(
        #[case] harness: HarnessKind,
        #[case] author: &str,
    ) {
        assert_eq!(harness_author(harness), Some(author));
        assert!(KNOWN_AGENTS.contains(&author));
    }

    #[rstest]
    fn a_harness_without_a_name_has_no_author() {
        assert_eq!(harness_author(HarnessKind::Unknown), None);
    }

    #[rstest]
    fn the_authors_are_the_known_agents() {
        let mut authors: Vec<_> = [
            HarnessKind::Amp,
            HarnessKind::Antigravity,
            HarnessKind::ClaudeCode,
            HarnessKind::Codex,
            HarnessKind::Copilot,
            HarnessKind::Grok,
            HarnessKind::Hermes,
            HarnessKind::Kiro,
            HarnessKind::Omp,
            HarnessKind::Opencode,
            HarnessKind::Pi,
            HarnessKind::Vibe,
        ]
        .into_iter()
        .filter_map(harness_author)
        .collect();
        authors.sort_unstable();
        let mut known = KNOWN_AGENTS.to_vec();
        known.sort_unstable();
        assert_eq!(authors, known);
    }

    /// A harness without hooks contributes all of its threads.
    #[rstest]
    #[tokio::test]
    async fn a_harness_without_hooks_contributes_every_thread(
        year: WrappedYear,
        #[future] db: AiSessionDatabase,
    ) {
        let db = db.await;
        let call = |command| vec![Call::bash(command, Outcome::Succeeded)];
        store(&db, HarnessKind::Codex, "early", day(&year, 1), call("make")).await;
        store(&db, HarnessKind::Codex, "late", day(&year, 200), call("cargo build")).await;
        // Hooks of another agent say nothing about this harness.
        let hooked = [hooked("claude-code", day(&year, 100))];

        let rows = read(&db, &year, &hooked).await.unwrap();

        assert_eq!(commands(&rows), ["make", "cargo build"]);
        assert!(rows.iter().all(|row| row.author == "codex" && row.is_agent()));
    }

    /// A harness whose hooks were set up mid-year contributes the threads before the first command
    /// that the hooks recorded.
    #[rstest]
    #[tokio::test]
    async fn a_harness_with_late_hooks_contributes_its_earlier_threads(
        year: WrappedYear,
        #[future] db: AiSessionDatabase,
    ) {
        let db = db.await;
        let call = |command| vec![Call::bash(command, Outcome::Succeeded)];
        store(&db, HarnessKind::ClaudeCode, "early", day(&year, 1), call("make")).await;
        store(&db, HarnessKind::ClaudeCode, "late", day(&year, 200), call("cargo build")).await;
        let hooked = [hooked("claude-code", day(&year, 100))];

        let rows = read(&db, &year, &hooked).await.unwrap();

        assert_eq!(commands(&rows), ["make"]);
    }

    /// A thread that spans the first hooked command contributes only the calls before it.
    #[rstest]
    #[tokio::test]
    async fn a_thread_that_spans_the_hooks_contributes_the_calls_before_them(
        year: WrappedYear,
        #[future] db: AiSessionDatabase,
    ) {
        let db = db.await;
        let calls = ["one", "two", "three", "four"]
            .map(|command| Call::bash(command, Outcome::Succeeded))
            .into();
        let start = day(&year, 100);
        store(&db, HarnessKind::ClaudeCode, "t", start, calls).await;
        let first = start + SignedDuration::from_mins(150);

        let rows = read(&db, &year, &[hooked("claude-code", first)]).await.unwrap();

        assert_eq!(commands(&rows), ["one", "two"]);
    }

    /// A thread of the next year doesn't count for the year, even when the hooks started later
    /// still.
    #[rstest]
    #[tokio::test]
    async fn a_past_year_leaves_out_the_threads_after_it(
        year: WrappedYear,
        #[future] db: AiSessionDatabase,
    ) {
        let db = db.await;
        let call = |command| vec![Call::bash(command, Outcome::Succeeded)];
        store(&db, HarnessKind::ClaudeCode, "inside", day(&year, 1), call("make")).await;
        store(&db, HarnessKind::ClaudeCode, "after", day(&year, 370), call("cargo build")).await;
        let hooked = [hooked("claude-code", day(&year, 400))];

        let rows = read(&db, &year, &hooked).await.unwrap();

        assert_eq!(commands(&rows), ["make"]);
    }

    /// A fork repeats the tool calls of its parent, which count once.
    #[rstest]
    #[tokio::test]
    async fn a_fork_counts_the_calls_that_it_copies_once(
        year: WrappedYear,
        #[future] db: AiSessionDatabase,
    ) {
        let db = db.await;
        let calls = ["make", "cargo test"].map(|command| Call::bash(command, Outcome::Succeeded));
        let start = day(&year, 5);
        store(&db, HarnessKind::ClaudeCode, "parent", start, calls.into()).await;
        let parent = HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from("parent".to_owned()),
        };
        let copied: Vec<Message> = db.messages(&parent).try_collect().await.unwrap();
        for mut line in copied {
            line.id = RecordId(atuin_common::utils::uuid_v7());
            line.session.session = NativeSessionId::from("fork".to_owned());
            line.parent = Some(parent.clone());
            line.parent_kind = Some(ParentKind::Fork);
            db.append(&line).await.unwrap();
        }
        let tail = Call::bash("git status", Outcome::Succeeded);
        let at = start + SignedDuration::from_hours(10);
        let tool_use = Content::ToolUse(ToolUse {
            id: ToolCallId::from("fork-call".to_owned()),
            name: tail.name.to_owned(),
            input: tail.input,
        });
        let mut own =
            message(HarnessKind::ClaudeCode, "fork", 99, at, Role::Assistant, vec![tool_use]);
        own.parent = Some(parent);
        own.parent_kind = Some(ParentKind::Fork);
        db.append(&own).await.unwrap();

        let rows = read(&db, &year, &[]).await.unwrap();

        assert_eq!(commands(&rows), ["make", "cargo test", "git status"]);
    }

    /// Hooks that began in an earlier year have already recorded this year's commands.
    #[rstest]
    #[tokio::test]
    async fn hooks_from_an_earlier_year_leave_nothing_to_read(
        year: WrappedYear,
        #[future] db: AiSessionDatabase,
    ) {
        let db = db.await;
        let call = vec![Call::bash("make", Outcome::Succeeded)];
        store(&db, HarnessKind::ClaudeCode, "t", day(&year, 1), call).await;
        let last_year = year.start - SignedDuration::from_hours(24 * 100);

        let rows = read(&db, &year, &[hooked("claude-code", last_year)]).await.unwrap();

        assert!(rows.is_empty());
    }

    /// A harness that had hooks all year contributes nothing.
    #[rstest]
    #[tokio::test]
    async fn a_harness_with_hooks_all_year_contributes_nothing(
        year: WrappedYear,
        #[future] db: AiSessionDatabase,
    ) {
        let db = db.await;
        let call = || vec![Call::bash("make", Outcome::Succeeded)];
        store(&db, HarnessKind::ClaudeCode, "a", day(&year, 1), call()).await;
        store(&db, HarnessKind::ClaudeCode, "b", day(&year, 200), call()).await;
        let hooked = [hooked("claude-code", day(&year, 0))];

        assert!(read(&db, &year, &hooked).await.unwrap().is_empty());
    }

    /// Each command has the time, the directory, and the exit status of its call, which is 1 for a
    /// call with an error result and 0 otherwise.
    #[rstest]
    #[case::succeeded(Outcome::Succeeded, 0)]
    #[case::failed(Outcome::Failed, 1)]
    #[case::interrupted(Outcome::Missing, 0)]
    #[tokio::test]
    async fn a_command_has_the_exit_of_its_result(
        year: WrappedYear,
        #[future] db: AiSessionDatabase,
        #[case] outcome: Outcome,
        #[case] exit: i64,
    ) {
        let db = db.await;
        let start = day(&year, 3);
        store(&db, HarnessKind::Pi, "t", start, vec![Call::bash("make", outcome)]).await;

        let rows = read(&db, &year, &[]).await.unwrap();

        let [row] = rows.as_slice() else {
            panic!("{rows:?}");
        };
        assert_eq!((row.exit, row.cwd.as_str(), row.author.as_str()), (exit, "/work", "pi"));
        assert_eq!(row.timestamp, start + SignedDuration::from_hours(1));
    }

    /// The shell tools of each harness give their commands.
    #[rstest]
    #[case::claude(HarnessKind::ClaudeCode, "Bash", json!({"command": "cat .env.example"}), &["cat .env.example"])]
    #[case::codex_argv(HarnessKind::Codex, "shell", json!({"command": ["bash", "-lc", "ls"], "workdir": "/w"}), &["ls"])]
    #[case::codex_exec(HarnessKind::Codex, "exec_command", json!(r#"{"cmd":"git status","workdir":"/w"}"#), &["git status"])]
    #[case::codex_script(
        HarnessKind::Codex,
        "exec",
        json!("await Promise.allSettled([tools.exec_command({cmd:\"jj st\"}), tools.exec_command({cmd:'cargo test'})]);"),
        &["jj st", "cargo test"]
    )]
    #[case::kiro(HarnessKind::Kiro, "execute_bash", json!({"command": "ls", "cwd": "/w"}), &["ls"])]
    #[case::hermes(HarnessKind::Hermes, "terminal", json!({"command": "ls", "workdir": "/w"}), &["ls"])]
    #[case::vibe(HarnessKind::Vibe, "bash", json!({"command": "ls", "timeout_seconds": 120}), &["ls"])]
    #[case::antigravity(HarnessKind::Antigravity, "run_command", json!({"CommandLine": "ls", "Cwd": "/work"}), &["ls"])]
    #[case::opencode(HarnessKind::Opencode, "bash", json!({"command": "ls", "description": "list"}), &["ls"])]
    #[case::pi(HarnessKind::Pi, "bash", json!({"command": "ls"}), &["ls"])]
    #[case::amp(HarnessKind::Amp, "Bash", json!({"cmd": "ls"}), &["ls"])]
    #[case::copilot(HarnessKind::Copilot, "bash", json!({"command": "ls"}), &["ls"])]
    #[case::grok(HarnessKind::Grok, "run_terminal_cmd", json!({"command": "ls"}), &["ls"])]
    #[case::omp(HarnessKind::Omp, "bash", json!({"command": "ls"}), &["ls"])]
    #[case::not_a_shell(HarnessKind::ClaudeCode, "Read", json!({"file_path": "/w/a"}), &[])]
    #[tokio::test]
    async fn the_shell_tool_of_each_harness_gives_its_command(
        year: WrappedYear,
        #[future] db: AiSessionDatabase,
        #[case] harness: HarnessKind,
        #[case] name: &'static str,
        #[case] input: Value,
        #[case] want: &[&str],
    ) {
        let db = db.await;
        let call = Call {
            name,
            input,
            outcome: Outcome::Succeeded,
        };
        store(&db, harness, "t", day(&year, 3), vec![call]).await;

        let rows = read(&db, &year, &[]).await.unwrap();

        assert_eq!(commands(&rows), want);
        let author = harness_author(harness).unwrap();
        assert!(rows.iter().all(|row| row.author == author));
    }

    /// Commands outside the year don't count, and a command that holds a secret is dropped.
    #[rstest]
    #[tokio::test]
    async fn the_year_filter_and_the_secret_drop_apply(
        year: WrappedYear,
        #[future] db: AiSessionDatabase,
    ) {
        let db = db.await;
        let secret = "export AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE";
        let calls =
            vec![Call::bash("make", Outcome::Succeeded), Call::bash(secret, Outcome::Succeeded)];
        store(&db, HarnessKind::Codex, "in", day(&year, 3), calls).await;
        let before = year.start - SignedDuration::from_hours(48);
        let old = vec![Call::bash("old", Outcome::Succeeded)];
        store(&db, HarnessKind::Codex, "out", before, old).await;

        let rows = read(&db, &year, &[]).await.unwrap();

        assert_eq!(commands(&rows), ["make"]);
    }

    /// Calls and results that are long enough for the database to compress are read as well.
    #[rstest]
    #[tokio::test]
    async fn compressed_messages_are_read(year: WrappedYear, #[future] db: AiSessionDatabase) {
        let db = db.await;
        let long = format!("echo {}", "word ".repeat(200));
        let calls =
            vec![Call::bash(&long, Outcome::Failed), Call::bash("make", Outcome::Succeeded)];
        store(&db, HarnessKind::Codex, "t", day(&year, 3), calls).await;

        let rows = read(&db, &year, &[]).await.unwrap();

        assert_eq!(commands(&rows), [long.as_str(), "make"]);
        assert_eq!(rows.iter().map(|row| row.exit).collect::<Vec<_>>(), [1, 0]);
    }
}
