//! Loading the facts of a year from the databases.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;

use atuin_client::database::Sqlite;
use atuin_client::history::History;
use atuin_client::settings::Settings;
use atuin_common::secrets::{BuiltinSecrets, Redactor};
use eyre::{Result, WrapErr as _};

use super::Facts;
use super::activity::Activity;
use super::counted::retain_counted;
use super::history::history_facts;
use super::manners::{MannersTally, SlangTally};
use super::threads::ThreadFacts;
use crate::command::client::wrapped::period::WrappedYear;

/// What the threads database contributes to the facts.
#[derive(Default)]
struct ThreadsPart {
    threads: Option<ThreadFacts>,
    manners: Option<MannersTally>,
    slang: Option<SlangTally>,
    /// The times of the user's prompts.
    prompt_activity: Activity,
    /// The threads that the user started, by the `TOOL_YEARS` entry of the agent that ran them.
    agent_threads: HashMap<&'static str, u64>,
}

/// Reads the history rows of `year` that the facts count, in the order of their timestamps.
pub async fn read_history(db: &Sqlite, year: &WrappedYear) -> Result<Vec<History>> {
    let mut history = db.range(year.start, year.end).await?;
    retain_counted(&mut history);
    Ok(history)
}

/// What a check found out about the counted rows of a year before their facts load.
pub enum CountedRows {
    /// The year has a counted row, which the check found without reading the year's rows.
    Unread,
    /// The counted rows of the year, which the check read because every row of the year had the
    /// import defaults.
    Read(Vec<History>),
}

impl CountedRows {
    /// Finds out whether `year` has a counted row, and reads the year's rows only if every row
    /// has the import defaults.
    ///
    /// A row without the import defaults always counts, and a quick query finds one. Rows that all
    /// have the import defaults count only if [`read_history`] keeps them.
    pub async fn of(db: &Sqlite, year: &WrappedYear) -> Result<Self> {
        if db.has_row_without_import_defaults(year.start, year.end).await? {
            return Ok(Self::Unread);
        }
        Ok(Self::Read(read_history(db, year).await?))
    }

    /// Whether the year doesn't have any counted row.
    pub const fn is_empty(&self) -> bool {
        match self {
            Self::Unread => false,
            Self::Read(history) => history.is_empty(),
        }
    }

    /// Loads the facts of `year`, and first reads the year's rows from `db` if the check didn't.
    pub async fn load_facts(
        self,
        settings: &Arc<Settings>,
        db: &Sqlite,
        year: WrappedYear,
    ) -> Result<Facts> {
        let history = match self {
            Self::Unread => read_history(db, &year).await?,
            Self::Read(history) => history,
        };
        load_facts(settings, db, history, year).await
    }
}

/// Computes the facts of `year` from its `history`, which [`read_history`] reads, and from the
/// threads database.
///
/// The computations run off the async thread so that the caller can keep animating. `settings` is
/// shared because the blocking tasks need an owned handle to it. Every text that the facts keep
/// has the built-in secrets and the user's `[security] redact_patterns` redacted.
pub async fn load_facts(
    settings: &Arc<Settings>,
    db: &Sqlite,
    mut history: Vec<History>,
    year: WrappedYear,
) -> Result<Facts> {
    let redactor = Arc::new(settings.security.redactor(BuiltinSecrets::On));
    let thread_commands = read_thread_commands(settings, db, &year).await;
    history.extend(thread_commands);

    // `spawn_blocking` requires owned data, so the closure takes a handle to the settings and a
    // copy of the year, which the returned facts also hold.
    let task_settings = Arc::clone(settings);
    let task_year = year.clone();
    let task_redactor = Arc::clone(&redactor);
    let history = tokio::task::spawn_blocking(move || {
        let home = atuin_common::dirs::try_home_dir().ok();
        history_facts(&task_settings, &task_redactor, &task_year, &history, home.as_deref())
    });
    let threads = load_threads_part(settings, &redactor, &year).await?;
    let mut history = history.await.wrap_err("computing the history facts failed")?;
    history.tools.threads = threads.agent_threads;

    let mut activity = history.user_activity.clone();
    activity.merge(&threads.prompt_activity);

    Ok(Facts {
        year,
        history,
        threads: threads.threads,
        manners: threads.manners,
        slang: threads.slang,
        activity,
    })
}

/// Reads the commands that agents ran in `year` from the threads, for the calls from before the
/// hooks of the agent recorded commands in the history of `db`.
#[cfg(feature = "ai")]
async fn read_thread_commands(
    settings: &Settings,
    db: &Sqlite,
    year: &WrappedYear,
) -> Vec<History> {
    use atuin_client::ai_session::AiSessionDatabase;
    use tracing::debug;

    let path = atuin_client::ai_session::sidecar_path(settings);
    if !path.exists() {
        return Vec::new();
    }
    let read = async {
        let threads = AiSessionDatabase::open_read_only(&path).await?;
        let hooked = db.first_agent_commands().await?;
        Ok::<_, eyre::Report>(super::thread_commands::read(&threads, year, &hooked).await?)
    };
    read.await.unwrap_or_else(|err| {
        debug!("couldn't read the commands in the threads: {err}");
        Vec::new()
    })
}

#[cfg(not(feature = "ai"))]
#[allow(clippy::unused_async, reason = "matches the signature of the `ai` build")]
async fn read_thread_commands(
    _settings: &Settings,
    _db: &Sqlite,
    _year: &WrappedYear,
) -> Vec<History> {
    Vec::new()
}

#[cfg(feature = "ai")]
async fn load_threads_part(
    settings: &Settings,
    redactor: &Arc<Redactor>,
    year: &WrappedYear,
) -> Result<ThreadsPart> {
    use tracing::debug;

    use super::manners::tally_prompts;

    let loaded = match read_threads(settings, redactor, year).await {
        Ok(Some(loaded)) => loaded,
        Ok(None) => return Ok(ThreadsPart::default()),
        Err(err) => {
            debug!("couldn't read the threads database: {err}");
            return Ok(ThreadsPart::default());
        }
    };

    let tz = year.tz.clone();
    let redactor = Arc::clone(redactor);
    tokio::task::spawn_blocking(move || {
        let tallies = tally_prompts(&loaded.prompts, &redactor);
        let mut prompt_activity = Activity::default();
        for prompt in &loaded.prompts {
            prompt_activity.record(&prompt.timestamp.to_zoned_datetime(tz.clone()));
        }
        ThreadsPart {
            threads: Some(loaded.facts),
            manners: Some(tallies.manners),
            slang: Some(tallies.slang),
            prompt_activity,
            agent_threads: loaded.agent_threads,
        }
    })
    .await
    .wrap_err("tallying the prompts failed")
}

#[cfg(not(feature = "ai"))]
#[allow(clippy::unused_async, reason = "matches the signature of the `ai` build")]
async fn load_threads_part(
    _settings: &Settings,
    _redactor: &Arc<Redactor>,
    _year: &WrappedYear,
) -> Result<ThreadsPart> {
    Ok(ThreadsPart::default())
}

/// Reads the threads of `year`, or `None` without a threads database or without threads that
/// started in the year.
#[cfg(feature = "ai")]
async fn read_threads(
    settings: &Settings,
    redactor: &Redactor,
    year: &WrappedYear,
) -> Result<Option<super::threads::LoadedThreads>, atuin_client::ai_session::DbError> {
    use atuin_client::ai_session::AiSessionDatabase;
    use tracing::debug;

    use super::threads::load_threads;

    let path = atuin_client::ai_session::sidecar_path(settings);
    if !path.exists() {
        debug!("no threads database at {}", path.display());
        return Ok(None);
    }
    let db = AiSessionDatabase::open_read_only(&path).await?;
    load_threads(&db, year, redactor).await
}

/// Writes the candidates for the manners quotes of `year` to `out`, with the lines that the
/// totals count but that no quote can use.
///
/// The film's manners scene uses the same prompts. Without threads in the year, every list is
/// empty.
#[cfg(feature = "ai")]
pub async fn explain_quotes(
    settings: &Settings,
    year: &WrappedYear,
    out: &mut impl io::Write,
) -> Result<()> {
    use super::manners::QuoteExplanation;

    let redactor = settings.security.redactor(BuiltinSecrets::On);
    let prompts = read_threads(settings, &redactor, year)
        .await
        .wrap_err("couldn't read the threads database")?
        .map(|loaded| loaded.prompts)
        .unwrap_or_default();
    write!(out, "{}", QuoteExplanation::of(&prompts, &year.tz, &redactor))?;
    Ok(())
}

/// Fails, because a build without the `ai` feature has no threads to explain.
#[cfg(not(feature = "ai"))]
#[allow(clippy::unused_async, reason = "matches the signature of the `ai` build")]
pub async fn explain_quotes(
    _settings: &Settings,
    _year: &WrappedYear,
    _out: &mut impl io::Write,
) -> Result<()> {
    eyre::bail!("--explain-quotes needs a build with the `ai` feature")
}

#[cfg(test)]
mod tests {
    use atuin_client::database::Sqlite;
    use atuin_client::history::{AuthorKind, History};
    use atuin_client::settings::Settings;
    use atuin_common::path::AbsPathBuf;
    use jiff::civil::{Date, date};
    use jiff::tz::TimeZone;
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::*;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::verdict::{SleepSchedule, Verdicts, Window};

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// Settings whose data directory is empty, so that no threads database exists.
    #[fixture]
    fn settings() -> (Settings, TempDir) {
        let dir = TempDir::new().unwrap();
        let mut settings = Settings::utc();
        settings.data_dir = AbsPathBuf::new(dir.path()).unwrap();
        (settings, dir)
    }

    fn row(day: Date, hour: i8, command: &str, kind: AuthorKind) -> History {
        let at = day.at(hour, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap().timestamp();
        History::import()
            .timestamp(at)
            .command(command)
            .exit(0)
            .author_kind(Some(kind))
            .build()
            .into()
    }

    async fn database(settings: &Settings) -> Sqlite {
        let db = Sqlite::in_memory(settings.local_timeout).await.unwrap();
        let rows = [
            row(date(2026, 3, 1), 10, "ls", AuthorKind::User),
            row(date(2026, 3, 1), 11, "git status", AuthorKind::User),
            row(date(2026, 6, 1), 12, "cargo test", AuthorKind::Agent),
            row(date(2025, 12, 31), 23, "old", AuthorKind::User),
        ];
        db.save_bulk(&rows).await.unwrap();
        db
    }

    /// The facts of `year` from `db`, read as a run of Wrapped reads them.
    async fn facts_from(settings: &Arc<Settings>, db: &Sqlite, year: WrappedYear) -> Facts {
        let history = read_history(db, &year).await.unwrap();
        load_facts(settings, db, history, year).await.unwrap()
    }

    #[rstest]
    #[tokio::test]
    async fn load_facts_reads_history_range(settings: (Settings, TempDir), year: WrappedYear) {
        let (settings, _dir) = settings;
        let settings = Arc::new(settings);
        let db = database(&settings).await;

        let facts = facts_from(&settings, &db, year).await;
        assert_eq!(facts.history.user.commands, 2);
        assert_eq!(facts.history.agent.commands, 1);
        assert_eq!(facts.activity.active_days(), 1, "the agent's day doesn't count");
        assert_eq!(facts.year.year, 2026);
    }

    /// A Bash history without timestamps that was imported in the year counts for none of the
    /// facts, and the commands that Atuin recorded afterwards count for all of them.
    #[rstest]
    #[tokio::test]
    async fn made_up_import_rows_count_for_no_fact(
        settings: (Settings, TempDir),
        year: WrappedYear,
    ) {
        let (settings, _dir) = settings;
        let settings = Arc::new(settings);
        let db = Sqlite::in_memory(settings.local_timeout).await.unwrap();
        let import = date(2026, 11, 28).at(21, 14, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        let mut rows: Vec<History> = (0..500)
            .map(|millis| {
                let at = import.timestamp() + jiff::SignedDuration::from_millis(millis);
                let command = format!("imported-{}", millis % 5);
                History::import().shell("bash").timestamp(at).command(command).build().into()
            })
            .collect();
        for day in 1..=12 {
            for hour in 9..17 {
                rows.push(row(date(2026, 12, day), hour, "git status", AuthorKind::User));
            }
        }
        db.save_bulk(&rows).await.unwrap();

        let facts = facts_from(&settings, &db, year).await;
        let history = &facts.history;
        assert_eq!(history.user.commands, 12 * 8);
        let first = history.first_command.as_ref().unwrap();
        assert_eq!((first.command.as_str(), first.at.day()), ("git status", 1));
        // The imported rows would fill the top list, and one recorded command is too few for one.
        assert!(history.user.top.is_empty(), "{:?}", history.user.top);
        assert!(history.sampled_commands.iter().all(|sampled| sampled.command == "git status"));
        assert_eq!(history.tools.user.keys().collect::<Vec<_>>(), ["git"]);
        assert!(history.tools.shells.is_empty(), "{:?}", history.tools.shells);
        assert_eq!(facts.activity.active_days(), 12);
        let sleep = Verdicts::of(&facts).sleep;
        let window = Window {
            start: jiff::civil::time(9, 0, 0, 0),
            end: jiff::civil::time(16, 15, 0, 0),
        };
        assert_eq!(sleep, Some(SleepSchedule::ResponsibleAdult(window)));
    }

    /// Rows whose times a Bash import made up, 1 ms apart from 21:14 UTC on November 28.
    fn made_up(count: i32) -> Vec<History> {
        let import = date(2026, 11, 28).at(21, 14, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        (0..count)
            .map(|millis| {
                let at = import.timestamp() + jiff::SignedDuration::from_millis(millis.into());
                History::import().shell("bash").timestamp(at).command("make").build().into()
            })
            .collect()
    }

    /// A row that fish imported with the time that its history file recorded for it.
    fn fish(day: Date, command: &str) -> History {
        let at = day.at(9, 30, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap().timestamp();
        History::import().shell("fish").timestamp(at).command(command).build().into()
    }

    /// The check finds a counted row without reading the year's rows if a row lacks an import
    /// default. If every row has the import defaults, the year's counted rows are read.
    #[rstest]
    #[case::a_recorded_row(vec![row(date(2026, 3, 1), 10, "ls", AuthorKind::User)], None)]
    #[case::a_recorded_row_after_an_import(
        [made_up(500), vec![row(date(2026, 12, 1), 10, "ls", AuthorKind::User)]].concat(),
        None
    )]
    #[case::no_rows(vec![], Some(vec![]))]
    #[case::made_up_rows(made_up(500), Some(vec![]))]
    #[case::recorded_times(
        vec![fish(date(2026, 2, 3), "cargo build"), fish(date(2026, 2, 4), "git push")],
        Some(vec!["cargo build", "git push"])
    )]
    #[tokio::test]
    async fn rows_are_read_only_if_every_row_looks_imported(
        settings: (Settings, TempDir),
        year: WrappedYear,
        #[case] rows: Vec<History>,
        #[case] read: Option<Vec<&str>>,
    ) {
        let (settings, _dir) = settings;
        let db = Sqlite::in_memory(settings.local_timeout).await.unwrap();
        db.save_bulk(&rows).await.unwrap();

        let counted = CountedRows::of(&db, &year).await.unwrap();
        let commands = match &counted {
            CountedRows::Unread => None,
            CountedRows::Read(rows) => Some(rows.iter().map(|row| row.command.as_str()).collect()),
        };
        assert_eq!(commands, read);
        assert_eq!(counted.is_empty(), read.is_some_and(|read| read.is_empty()));
    }

    /// The facts of the year are the same whether the check read the rows or not.
    #[rstest]
    #[tokio::test]
    async fn unread_rows_load_the_same_facts(settings: (Settings, TempDir), year: WrappedYear) {
        let (settings, _dir) = settings;
        let settings = Arc::new(settings);
        let db = database(&settings).await;

        let counted = CountedRows::of(&db, &year).await.unwrap();
        assert!(matches!(counted, CountedRows::Unread));
        let facts = counted.load_facts(&settings, &db, year.clone()).await.unwrap();
        let read = facts_from(&settings, &db, year).await;
        assert_eq!(facts.history.user.commands, read.history.user.commands);
        assert_eq!(facts.history.agent.commands, read.history.agent.commands);
        assert_eq!(facts.activity, read.activity);
    }

    #[rstest]
    #[tokio::test]
    async fn load_facts_without_threads_db(settings: (Settings, TempDir), year: WrappedYear) {
        let (settings, _dir) = settings;
        let settings = Arc::new(settings);
        assert!(!settings.threads_db_path().exists());
        let db = database(&settings).await;

        let facts = facts_from(&settings, &db, year).await;
        assert!(facts.threads.is_none());
        assert!(facts.manners.is_none());
        assert!(facts.slang.is_none());
        assert!(!settings.threads_db_path().exists());
    }

    /// Writes a threads database for `settings` with a root thread whose user prompts are `texts`,
    /// a minute apart from `start`.
    #[cfg(feature = "ai")]
    async fn seed_threads(settings: &Settings, start: jiff::Timestamp, texts: &[&str]) {
        use atuin_client::ai_session::{
            AiSessionDatabase, HarnessKind, HarnessSession, Message, NativeSessionId, SourceId,
        };
        use atuin_common::harnesstools::session::{Content, Role};
        use atuin_domain::record::RecordId;

        let threads_db = AiSessionDatabase::open(settings.threads_db_path()).await.unwrap();
        for (minute, text) in (0..).zip(texts) {
            let message = Message::builder()
                .id(RecordId(atuin_common::utils::uuid_v7()))
                .session(HarnessSession {
                    harness: HarnessKind::ClaudeCode,
                    session: NativeSessionId::from("root".to_owned()),
                })
                .source_id(SourceId::from(format!("root-{minute}")))
                .timestamp(start + jiff::SignedDuration::from_mins(minute))
                .role(Role::User)
                .content(vec![Content::Text((*text).to_owned())])
                .build();
            threads_db.append(&message).await.unwrap();
        }
    }

    /// Writes a threads database for `settings` with one thread of `harness`, which started at
    /// `start` and ran `commands` in its shell tool, a minute apart.
    #[cfg(feature = "ai")]
    async fn seed_tool_calls(
        settings: &Settings,
        harness: atuin_client::ai_session::HarnessKind,
        start: jiff::Timestamp,
        commands: &[String],
    ) {
        use atuin_client::ai_session::{
            AiSessionDatabase, HarnessSession, Message, NativeSessionId, SourceId,
        };
        use atuin_common::harnesstools::session::{Content, Role, ToolCallId, ToolResult, ToolUse};
        use atuin_domain::record::RecordId;

        let threads_db = AiSessionDatabase::open(settings.threads_db_path()).await.unwrap();
        let session = HarnessSession {
            harness,
            session: NativeSessionId::from("thread".to_owned()),
        };
        let message = |index: i64, role, content| {
            Message::builder()
                .id(RecordId(atuin_common::utils::uuid_v7()))
                .session(session.clone())
                .source_id(SourceId::from(format!("thread-{index}")))
                .timestamp(start + jiff::SignedDuration::from_mins(index))
                .role(role)
                .content(content)
                .build()
        };
        for (index, command) in (0_i64..).zip(commands) {
            let call = ToolCallId::from(format!("call-{index}"));
            let tool_use = Content::ToolUse(ToolUse {
                id: call.clone(),
                name: "Bash".to_owned(),
                input: serde_json::json!({"command": command}),
            });
            let result = Content::ToolResult(ToolResult {
                call,
                output: serde_json::Value::from("ok"),
                error: index % 4 == 0,
            });
            let used = message(2 * index, Role::Assistant, vec![tool_use]);
            threads_db.append(&used).await.unwrap();
            let replied = message(2 * index + 1, Role::Tool, vec![result]);
            threads_db.append(&replied).await.unwrap();
        }
    }

    /// Commands of many programs, for a thread that is to give an age.
    #[cfg(feature = "ai")]
    fn many_commands() -> Vec<String> {
        let programs =
            ["git status", "cargo build", "make test", "docker ps", "grep -r x .", "ssh box"];
        (0..60).map(|index| programs[index % programs.len()].to_owned()).collect()
    }

    /// A user with threads and no history gets the agents' commands in the totals, the top
    /// commands, the failure rate, and the age, and nothing else that history gives.
    #[cfg(feature = "ai")]
    #[rstest]
    #[tokio::test]
    async fn threads_without_history_give_the_agent_facts(
        settings: (Settings, TempDir),
        year: WrappedYear,
    ) {
        use atuin_client::ai_session::HarnessKind;

        let (settings, _dir) = settings;
        let start =
            date(2026, 3, 3).at(14, 20, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap().timestamp();
        seed_tool_calls(&settings, HarnessKind::Codex, start, &many_commands()).await;
        let settings = Arc::new(settings);
        let db = Sqlite::in_memory(settings.local_timeout).await.unwrap();

        let facts = facts_from(&settings, &db, year).await;

        let history = &facts.history;
        assert_eq!((history.user.commands, history.agent.commands), (0, 60));
        assert_eq!(history.agent.top.len(), 5);
        assert_eq!(history.agent.failures, 15);
        assert_eq!(history.agent.with_exit, 60);
        assert_eq!(history.tools.agent["git"], 10);
        assert_eq!(facts.activity.active_days(), 0, "the agents' commands aren't activity");
        let verdicts = Verdicts::of(&facts);
        assert!(verdicts.comparison.is_some());
        assert!(verdicts.age.is_some());
    }

    /// A user with history and the threads of a harness without hooks gets a comparison with the
    /// agents, and the threads of a harness with hooks add nothing.
    #[cfg(feature = "ai")]
    #[rstest]
    #[tokio::test]
    async fn threads_of_a_harness_without_hooks_give_the_comparison(
        settings: (Settings, TempDir),
        year: WrappedYear,
    ) {
        use atuin_client::ai_session::HarnessKind;

        use crate::command::client::wrapped::verdict::CommandsArchetype;

        let (settings, _dir) = settings;
        let start =
            date(2026, 3, 3).at(14, 20, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap().timestamp();
        seed_tool_calls(&settings, HarnessKind::Codex, start, &many_commands()).await;
        let settings = Arc::new(settings);
        let db = Sqlite::in_memory(settings.local_timeout).await.unwrap();
        let rows: Vec<History> =
            (1..=20).map(|day| row(date(2026, 4, day), 10, "ls", AuthorKind::User)).collect();
        db.save_bulk(&rows).await.unwrap();

        let facts = facts_from(&settings, &db, year.clone()).await;
        assert_eq!((facts.history.user.commands, facts.history.agent.commands), (20, 60));
        assert_ne!(Verdicts::of(&facts).commands, Some(CommandsArchetype::Artisan));

        let hooked = row(date(2026, 1, 1), 9, "ls", AuthorKind::Agent);
        let mut hooked: History = hooked;
        hooked.author = "codex".to_owned();
        db.save_bulk(&[hooked]).await.unwrap();
        let facts = facts_from(&settings, &db, year).await;
        assert_eq!(facts.history.agent.commands, 1, "the hooks recorded the agent all year");
    }

    /// The user's `[security] redact_patterns` redact the commands that the threads hold, and the
    /// commands with secrets are dropped.
    #[cfg(feature = "ai")]
    #[rstest]
    #[tokio::test]
    async fn thread_commands_are_redacted_and_screened(
        settings: (Settings, TempDir),
        year: WrappedYear,
    ) {
        use atuin_client::ai_session::HarnessKind;

        let (mut settings, _dir) = settings;
        settings.security.redact_patterns = vec![regex::Regex::new(r"ACME-\d+").unwrap()];
        let start =
            date(2026, 3, 3).at(14, 20, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap().timestamp();
        let mut commands: Vec<String> =
            ["ACME-123 --go", "make", "git status"].repeat(3).into_iter().map(Into::into).collect();
        commands.push("export AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE".to_owned());
        seed_tool_calls(&settings, HarnessKind::Codex, start, &commands).await;
        let settings = Arc::new(settings);
        let db = Sqlite::in_memory(settings.local_timeout).await.unwrap();

        let facts = facts_from(&settings, &db, year).await;

        let top: Vec<_> = facts.history.agent.top.iter().map(|top| top.command.as_str()).collect();
        assert_eq!(top, ["****", "git status", "make"]);
        assert_eq!(facts.history.agent.commands, 9);
    }

    #[cfg(feature = "ai")]
    #[rstest]
    #[tokio::test]
    async fn load_facts_reads_threads_db(settings: (Settings, TempDir), year: WrappedYear) {
        let (settings, _dir) = settings;
        let prompt_at =
            date(2026, 3, 3).at(14, 20, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap().timestamp();
        seed_threads(&settings, prompt_at, &["please fix the build"]).await;
        let settings = Arc::new(settings);
        let db = database(&settings).await;

        let facts = facts_from(&settings, &db, year).await;
        assert_eq!(facts.history.tools.threads, HashMap::from([("claude", 1)]));
        assert_eq!(facts.threads.map(|threads| threads.started), Some(1));
        assert_eq!(facts.manners.map(|manners| manners.prompts), Some(1));
        assert!(facts.slang.is_some());
        assert_eq!(facts.activity.days_per_slot()[14 * 4 + 1], 1);
        assert_eq!(facts.activity.active_days(), 2);
    }

    /// The user's `[security] redact_patterns` reach the history facts, the manners quotes, and
    /// `--explain-quotes`.
    #[cfg(feature = "ai")]
    #[rstest]
    #[tokio::test]
    async fn user_redact_patterns_apply_to_every_load(
        settings: (Settings, TempDir),
        year: WrappedYear,
    ) {
        let (mut settings, _dir) = settings;
        settings.security.redact_patterns = vec![regex::Regex::new(r"ACME-\d+").unwrap()];
        let start =
            date(2026, 3, 3).at(14, 20, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap().timestamp();
        seed_threads(&settings, start, &["you're useless, ACME-123 is broken"]).await;
        let settings = Arc::new(settings);
        let db = Sqlite::in_memory(settings.local_timeout).await.unwrap();
        db.save_bulk(&[row(date(2026, 3, 1), 10, "deploy ACME-123", AuthorKind::User)])
            .await
            .unwrap();

        let facts = facts_from(&settings, &db, year.clone()).await;
        let first = facts.history.first_command.unwrap().command;
        let quote = facts.manners.unwrap().berated_quote.unwrap().text;
        let mut out = Vec::new();
        explain_quotes(&settings, &year, &mut out).await.unwrap();
        let out = String::from_utf8(out).unwrap();

        assert_eq!(first, "deploy ****");
        assert_eq!(quote, "you're useless, **** is broken");
        assert!(out.contains("you're useless, **** is broken") && !out.contains("ACME-"), "{out}");
    }

    /// `--explain-quotes` reads the prompts of the year from the threads database, and lists the
    /// candidates and the misses of each quote.
    #[cfg(feature = "ai")]
    #[rstest]
    #[tokio::test]
    async fn explain_quotes_reads_threads_db(settings: (Settings, TempDir), year: WrappedYear) {
        let (settings, _dir) = settings;
        let start =
            date(2026, 3, 3).at(14, 20, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap().timestamp();
        let texts = ["you're useless", "please run the tests", "thank you!", "USE THE NEW API"];
        seed_threads(&settings, start, &texts).await;

        let mut out = Vec::new();
        explain_quotes(&settings, &year, &mut out).await.unwrap();
        let out = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "Read 4 prompts. The totals count 1 as berating and 2 as kind.");
        for expected in [
            "  1. \"you're useless\" (2026-03-03)",
            "     qualified by insult \"you're useless\", harsh verdict \"useless\"",
            "     qualified by gratitude \"thank you\"",
            "     ranked as thanks or praise, 1 kind phrase, 1 \"!\", 10 characters",
            "     qualified by polite request \"please\"",
        ] {
            assert!(lines.contains(&expected), "{expected:?} in {out}");
        }
    }

    /// Without a threads database, `--explain-quotes` lists nothing and creates no database.
    #[cfg(feature = "ai")]
    #[rstest]
    #[tokio::test]
    async fn explain_quotes_without_threads_db(settings: (Settings, TempDir), year: WrappedYear) {
        let (settings, _dir) = settings;

        let mut out = Vec::new();
        explain_quotes(&settings, &year, &mut out).await.unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("Read 0 prompts."), "{out}");
        assert!(!settings.threads_db_path().exists());
    }
}
