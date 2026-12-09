//! Facts about the user's AI agent threads.

#[cfg(feature = "ai")]
use std::collections::HashMap;
use std::time::Duration;

#[cfg(feature = "ai")]
use atuin_client::ai_session::{
    AiSessionDatabase, DbError, Message, Session, SessionFilter, UserPrompt,
};
#[cfg(feature = "ai")]
use atuin_common::harnesstools::Harness as _;
#[cfg(feature = "ai")]
use atuin_common::harnesstools::session::Role;
#[cfg(feature = "ai")]
use atuin_common::secrets::Redactor;
#[cfg(feature = "ai")]
use futures_util::TryStreamExt as _;
use jiff::Timestamp;

#[cfg(feature = "ai")]
use super::thread_title;
#[cfg(feature = "ai")]
use crate::command::client::wrapped::content::tool_years::harness_tool;
#[cfg(feature = "ai")]
use crate::command::client::wrapped::period::WrappedYear;

/// The longest gap between two messages that still counts as time spent talking.
#[cfg_attr(not(feature = "ai"), allow(dead_code, reason = "only the thread facts use it"))]
pub const TALK_GAP_CAP: Duration = Duration::from_secs(600);

/// What the user did in threads during the year.
///
/// `talking` covers all non-subagent messages of the year, while `started`, `messages` and
/// `tokens` cover only the threads that started in the year. `longest` and `shortest` come from
/// the root threads that started in the year, and are `None` if several of those threads all have
/// the same length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadFacts {
    /// The threads that the user started, not counting subagents, forks and continuations.
    pub started: u32,
    pub messages: u64,
    pub tokens: u64,
    pub talking: Duration,
    pub longest: Option<ThreadSummary>,
    pub shortest: Option<ThreadSummary>,
}

/// A thread that the user started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSummary {
    pub title: String,
    pub messages: u64,
    pub tokens: u64,
    /// When the thread's first message was written.
    pub start: Timestamp,
    /// The time from the thread's first message to its last.
    pub span: Duration,
    /// The display name of the harness that ran the thread, or `None` for a harness that Atuin
    /// doesn't know.
    pub harness: Option<&'static str>,
}

/// The threads facts and the prompts that they were counted from.
#[cfg(feature = "ai")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedThreads {
    pub facts: ThreadFacts,
    pub prompts: Vec<UserPrompt>,
    /// The threads that the user started, by the `TOOL_YEARS` entry of the agent that ran them.
    pub agent_threads: HashMap<&'static str, u64>,
}

/// Read the threads of the year, or `None` if the user started no thread in it.
#[cfg(feature = "ai")]
pub async fn load_threads(
    db: &AiSessionDatabase,
    year: &WrappedYear,
    redactor: &Redactor,
) -> Result<Option<LoadedThreads>, DbError> {
    let sessions = db
        .list_sessions(&SessionFilter {
            updated_since: Some(year.start),
            ..SessionFilter::default()
        })
        .await?;
    let started: Vec<&Session> =
        sessions.iter().filter(|session| year.contains(session.started_at)).collect();
    let roots = || started.iter().copied().filter(|session| session.is_root());

    let started_roots = u32::try_from(roots().count()).unwrap_or(u32::MAX);
    if started_roots == 0 {
        return Ok(None);
    }

    let until = year.end + jiff::SignedDuration::from_nanos(1);
    let talking = db.active_time(year.start, until, TALK_GAP_CAP).await?;
    let prompts = db.user_prompts(year.start, until).try_collect().await?;
    let messages = db.started_message_count(year.start, until).await?;

    let mut facts = ThreadFacts {
        started: started_roots,
        messages,
        tokens: started.iter().map(|session| tokens(session)).sum(),
        talking,
        longest: None,
        shortest: None,
    };
    if let Some(extremes) = Extremes::of(roots()) {
        let longest = summarize(db, extremes.longest, redactor).await?;
        facts.shortest = Some(if std::ptr::eq(extremes.longest, extremes.shortest) {
            longest.clone()
        } else {
            summarize(db, extremes.shortest, redactor).await?
        });
        facts.longest = Some(longest);
    }
    Ok(Some(LoadedThreads {
        facts,
        prompts,
        agent_threads: agent_threads(roots()),
    }))
}

/// The number of `sessions` that each agent ran, by the agent's `TOOL_YEARS` entry.
#[cfg(feature = "ai")]
fn agent_threads<'a>(sessions: impl Iterator<Item = &'a Session>) -> HashMap<&'static str, u64> {
    let mut threads = HashMap::new();
    for tool in sessions.filter_map(|session| harness_tool(session.handle.harness)) {
        *threads.entry(tool).or_default() += 1;
    }
    threads
}

/// The longest and the shortest of some threads, by their messages.
#[cfg(feature = "ai")]
struct Extremes<'a> {
    longest: &'a Session,
    shortest: &'a Session,
}

#[cfg(feature = "ai")]
impl<'a> Extremes<'a> {
    /// The longest and the shortest of `sessions`, the earlier one of a tie, or `None` if there
    /// aren't any sessions, or if several sessions all have the same length.
    fn of(sessions: impl Iterator<Item = &'a Session> + Clone) -> Option<Self> {
        let several = sessions.clone().nth(1).is_some();
        let longest = sessions
            .clone()
            .max_by_key(|session| (session.message_count, std::cmp::Reverse(session.started_at)))?;
        let shortest =
            sessions.min_by_key(|session| (session.message_count, session.started_at))?;
        let tied = several && longest.message_count == shortest.message_count;
        (!tied).then_some(Self { longest, shortest })
    }
}

/// The tokens that the session used, of every kind that it counts.
#[cfg(feature = "ai")]
fn tokens(session: &Session) -> u64 {
    let usage = &session.usage;
    [usage.input, usage.output, usage.cache_read, usage.cache_write]
        .into_iter()
        .flatten()
        .fold(0, u64::saturating_add)
}

#[cfg(feature = "ai")]
async fn summarize(
    db: &AiSessionDatabase,
    session: &Session,
    redactor: &Redactor,
) -> Result<ThreadSummary, DbError> {
    let title = match session.title.as_deref().map(str::trim).filter(|title| !title.is_empty()) {
        Some(title) => redactor.redact(title).into_owned(),
        None => title_from_prompts(db, session)
            .await?
            .map_or_else(|| "Untitled".to_owned(), |prompt| redactor.redact_owned(prompt)),
    };
    Ok(ThreadSummary {
        title,
        messages: session.message_count,
        tokens: tokens(session),
        start: session.started_at,
        // The session's update time is the time of its newest message.
        span: Duration::try_from(session.updated_at.duration_since(session.started_at))
            .unwrap_or_default(),
        harness: session.handle.harness.harness().map(|harness| harness.display_name()),
    })
}

/// The title that the session takes from its first prompt that can be a title, or `None` if none
/// of its prompts can.
#[cfg(feature = "ai")]
async fn title_from_prompts(
    db: &AiSessionDatabase,
    session: &Session,
) -> Result<Option<String>, DbError> {
    let titles = db
        .messages(&session.handle)
        .try_filter_map(|message| async move { Ok(prompt_title(&message)) });
    std::pin::pin!(titles).try_next().await
}

/// The title that `message` gives its thread, or `None` if the message isn't the user's or can't
/// be a title.
#[cfg(feature = "ai")]
fn prompt_title(message: &Message) -> Option<String> {
    if message.role != Role::User {
        return None;
    }
    thread_title::from_prompt(&message.text())
}

#[cfg(all(test, feature = "ai"))]
mod tests {
    use atuin_client::ai_session::{
        AiSessionDatabase, HarnessKind, HarnessSession, Message, NativeSessionId, SourceId,
    };
    use atuin_common::harnesstools::session::{Content, ParentKind, Role, Usage};
    use atuin_common::secrets::BuiltinSecrets;
    use atuin_domain::record::RecordId;
    use jiff::Timestamp;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use rstest::{fixture, rstest};

    use super::*;
    use crate::command::client::wrapped::period::WrappedYear;

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    struct Thread {
        id: &'static str,
        harness: HarnessKind,
        parent: Option<&'static str>,
        /// Whether the thread is a fork of its parent instead of a subagent.
        fork: bool,
        /// The prefix of the thread's source ids, which a fork shares with its parent to repeat
        /// the parent's lines.
        source: &'static str,
        start: Timestamp,
        messages: u32,
        title: Option<&'static str>,
        usage: Option<Usage>,
        text: Option<&'static str>,
        /// The texts of the user's prompts in order, which take the place of `text`.
        prompts: Vec<String>,
    }

    impl Thread {
        fn new(id: &'static str, start: Timestamp, messages: u32) -> Self {
            Self {
                id,
                harness: HarnessKind::ClaudeCode,
                parent: None,
                fork: false,
                source: id,
                start,
                messages,
                title: None,
                usage: None,
                text: None,
                prompts: Vec::new(),
            }
        }
    }

    fn in_year(year: &WrappedYear, days: i64) -> Timestamp {
        year.start + jiff::SignedDuration::from_hours(24 * days)
    }

    async fn store(db: &AiSessionDatabase, thread: &Thread) {
        let handle = HarnessSession {
            harness: thread.harness,
            session: NativeSessionId::from(thread.id.to_owned()),
        };
        for index in 0..thread.messages {
            let mut message = Message::builder()
                .id(RecordId(atuin_common::utils::uuid_v7()))
                .session(handle.clone())
                .source_id(SourceId::from(format!("{}-{index}", thread.source)))
                .timestamp(thread.start + jiff::SignedDuration::from_secs(i64::from(index) * 60))
                .role(if index % 2 == 0 {
                    Role::User
                } else {
                    Role::Assistant
                })
                .content(vec![Content::Text(text(thread, index))])
                .build();
            if let Some(parent) = thread.parent {
                message.parent = Some(HarnessSession {
                    harness: thread.harness,
                    session: NativeSessionId::from(parent.to_owned()),
                });
                message.parent_kind = Some(if thread.fork {
                    ParentKind::Fork
                } else {
                    ParentKind::Subagent
                });
            }
            message.session_title = thread.title.map(str::to_owned);
            if index == 0 {
                message.usage = thread.usage;
                message.turn_id = Some(format!("turn-{}", thread.id));
            }
            db.append(&message).await.unwrap();
        }
    }

    /// The text of the thread's `index`-th message, in which the user wrote every other message.
    fn text(thread: &Thread, index: u32) -> String {
        let prompt = usize::try_from(index / 2).unwrap();
        match thread.prompts.get(prompt) {
            Some(prompt) if index.is_multiple_of(2) => prompt.clone(),
            _ => thread.text.map_or_else(|| format!("message {index}"), str::to_owned),
        }
    }

    async fn database(threads: &[Thread]) -> AiSessionDatabase {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        for thread in threads {
            store(&db, thread).await;
        }
        db
    }

    /// Each root thread of the year counts for the agent that ran it. A thread of a harness
    /// without a known tool counts for no agent.
    #[rstest]
    #[tokio::test]
    async fn load_threads_counts_threads_by_agent(year: WrappedYear) {
        let thread = |id, harness, days| Thread {
            harness,
            ..Thread::new(id, in_year(&year, days), 2)
        };
        let mut subagent = thread("agent-1", HarnessKind::ClaudeCode, 3);
        subagent.parent = Some("a");
        let before = year.start - jiff::SignedDuration::from_hours(24 * 10);
        let old = Thread {
            harness: HarnessKind::Codex,
            ..Thread::new("old", before, 2)
        };
        let db = database(&[
            thread("a", HarnessKind::ClaudeCode, 2),
            thread("b", HarnessKind::ClaudeCode, 4),
            thread("c", HarnessKind::Codex, 5),
            thread("d", HarnessKind::Unknown, 6),
            subagent,
            old,
        ])
        .await;

        let loaded = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap();

        assert_eq!(loaded.facts.started, 4);
        assert_eq!(loaded.agent_threads, HashMap::from([("claude", 2), ("codex", 1)]));
    }

    #[rstest]
    #[tokio::test]
    async fn load_threads_counts_roots_started_in_year(year: WrappedYear) {
        let before = year.start - jiff::SignedDuration::from_hours(24 * 10);
        let mut subagent = Thread::new("agent-1", in_year(&year, 3), 4);
        subagent.parent = Some("a");
        let db = database(&[
            Thread::new("a", in_year(&year, 2), 2),
            Thread::new("b", in_year(&year, 9), 3),
            Thread::new("old", before, 5),
            subagent,
        ])
        .await;

        let loaded = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap();
        assert_eq!(loaded.facts.started, 2);
        assert_eq!(loaded.facts.messages, 2 + 3 + 4);
        assert_eq!(loaded.prompts.len(), 1 + 2);
        assert!(loaded.facts.talking > Duration::ZERO);
    }

    /// A fork repeats its parent's first lines under its own session, so only its new lines count.
    #[rstest]
    #[tokio::test]
    async fn forked_lines_count_once(year: WrappedYear) {
        let parent = Thread::new("a", in_year(&year, 2), 4);
        let fork = Thread {
            parent: Some("a"),
            fork: true,
            source: "a",
            ..Thread::new("a-fork", in_year(&year, 2), 6)
        };
        let db = database(&[parent, fork]).await;

        let loaded = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap();
        assert_eq!(loaded.facts.messages, 6);
        assert_eq!(loaded.prompts.len(), 3);
        assert_eq!(loaded.facts.talking, Duration::from_mins(5));
    }

    #[rstest]
    #[tokio::test]
    async fn no_threads_in_year_is_none(year: WrappedYear) {
        let before = year.start - jiff::SignedDuration::from_hours(24);
        let db = database(&[Thread::new("old", before, 3)]).await;
        assert_eq!(
            load_threads(&db, &year, &Redactor::default()).await.unwrap().map(|l| l.facts),
            None
        );
    }

    #[rstest]
    #[tokio::test]
    async fn longest_and_shortest_by_message_count(year: WrappedYear) {
        let mut big = Thread::new("big", in_year(&year, 1), 6);
        big.title = Some("The big one");
        let mut small = Thread::new("small", in_year(&year, 2), 1);
        small.title = Some("The small one");
        let db = database(&[big, Thread::new("mid", in_year(&year, 3), 3), small]).await;

        let facts = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap().facts;
        let longest = facts.longest.unwrap();
        let shortest = facts.shortest.unwrap();
        assert_eq!((longest.title.as_str(), longest.messages), ("The big one", 6));
        assert_eq!((shortest.title.as_str(), shortest.messages), ("The small one", 1));
    }

    #[rstest]
    #[tokio::test]
    async fn untitled_thread_uses_preview(year: WrappedYear) {
        let db = database(&[Thread::new("a", in_year(&year, 1), 1)]).await;
        let facts = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap().facts;
        assert_eq!(facts.longest.unwrap().title, "message 0");
    }

    #[rstest]
    #[tokio::test]
    async fn titles_are_redacted(year: WrappedYear) {
        let mut thread = Thread::new("a", in_year(&year, 1), 1);
        thread.title = Some("deploy with AKIAIOSFODNN7EXAMPLE");
        let db = database(&[thread]).await;
        let facts = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap().facts;
        let title = facts.longest.unwrap().title;
        assert!(title.starts_with("deploy with "), "{title}");
        assert!(!title.contains("AKIAIOSFODNN7EXAMPLE"), "{title}");
    }

    #[rstest]
    #[tokio::test]
    async fn tokens_sum_all_kinds(year: WrappedYear) {
        let mut thread = Thread::new("a", in_year(&year, 1), 2);
        thread.usage = Some(Usage {
            input: Some(1),
            output: Some(20),
            cache_read: Some(300),
            cache_write: Some(4000),
            reasoning: Some(50_000),
        });
        let db = database(&[thread]).await;
        let facts = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap().facts;
        assert_eq!(facts.tokens, 4321);
        assert_eq!(facts.longest.unwrap().tokens, 4321);
    }

    #[rstest]
    #[case::empty("")]
    #[case::whitespace("  \n ")]
    #[tokio::test]
    async fn blank_title_and_preview_is_untitled(year: WrappedYear, #[case] blank: &'static str) {
        let mut thread = Thread::new("a", in_year(&year, 1), 1);
        thread.title = Some(blank);
        thread.text = Some(blank);
        let db = database(&[thread]).await;
        let facts = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap().facts;
        assert_eq!(facts.longest.unwrap().title, "Untitled");
    }

    /// A thread's summary has its first message's time, the time to its last message and the
    /// harness's display name.
    #[rstest]
    #[tokio::test]
    async fn summary_has_its_start_span_and_harness(year: WrappedYear) {
        let start = in_year(&year, 40);
        let db = database(&[Thread::new("a", start, 3)]).await;

        let longest = load_threads(&db, &year, &Redactor::default())
            .await
            .unwrap()
            .unwrap()
            .facts
            .longest
            .unwrap();
        assert_eq!(longest.start, start);
        assert_eq!(longest.span, Duration::from_mins(2));
        assert_eq!(longest.harness, Some("Claude Code"));
    }

    /// A thread of one message has a span of zero.
    #[rstest]
    #[tokio::test]
    async fn one_message_spans_no_time(year: WrappedYear) {
        let db = database(&[Thread::new("a", in_year(&year, 1), 1)]).await;
        let longest = load_threads(&db, &year, &Redactor::default())
            .await
            .unwrap()
            .unwrap()
            .facts
            .longest
            .unwrap();
        assert_eq!(longest.span, Duration::ZERO);
    }

    /// When threads tie for the longest, the earlier one is the longest.
    #[rstest]
    #[tokio::test]
    async fn ties_pick_the_earlier_thread(year: WrappedYear) {
        let mut late = Thread::new("late", in_year(&year, 5), 4);
        late.title = Some("late");
        let mut early = Thread::new("early", in_year(&year, 1), 4);
        early.title = Some("early");
        let mut short = Thread::new("short", in_year(&year, 3), 2);
        short.title = Some("short");
        let db = database(&[late, early, short]).await;

        let facts = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap().facts;
        assert_eq!(facts.longest.unwrap().title, "early");
        assert_eq!(facts.shortest.unwrap().title, "short");
    }

    /// Several threads of one length have neither a longest nor a shortest thread.
    #[rstest]
    #[tokio::test]
    async fn threads_of_one_length_have_no_longest(year: WrappedYear, #[values(2, 3)] count: i64) {
        let threads: Vec<Thread> = (0..count)
            .map(|day| {
                Thread::new(["a", "b", "c"][usize::try_from(day).unwrap()], in_year(&year, day), 2)
            })
            .collect();
        let db = database(&threads).await;

        let facts = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap().facts;
        assert_eq!(facts.longest, None);
        assert_eq!(facts.shortest, None);
    }

    /// A single thread is both the longest and the shortest.
    #[rstest]
    #[tokio::test]
    async fn one_thread_is_the_longest_and_the_shortest(year: WrappedYear) {
        let mut only = Thread::new("only", in_year(&year, 1), 3);
        only.title = Some("only");
        let db = database(&[only]).await;

        let facts = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap().facts;
        assert_eq!(facts.longest.as_ref().unwrap().title, "only");
        assert_eq!(facts.shortest, facts.longest);
    }

    /// A paste that is too long to count as conversation.
    fn paste() -> String {
        "error[E0308]: mismatched types at src/lib.rs:42\n".repeat(50)
    }

    /// A thread without a title takes its title from the first short prompt that the user typed,
    /// which skips pastes, pasted output and blocks such as code fences, or is "Untitled".
    #[rstest]
    #[case::first_prompt(vec!["fix the flaky test".to_owned(), "thanks".to_owned()], "fix the flaky test")]
    #[case::after_a_paste(vec![paste(), "why does this fail?".to_owned()], "why does this fail?")]
    #[case::after_a_short_trace(
        vec![
            "error[E0308]: mismatched types\n --> src/lib.rs:42:5\nwhy?".to_owned(),
            "fix the types".to_owned(),
        ],
        "fix the types"
    )]
    #[case::after_a_code_block(
        vec!["```\nfn main() {}\n```".to_owned(), "now add a test".to_owned()],
        "now add a test"
    )]
    #[case::every_prompt_a_paste(vec![paste(), paste()], "Untitled")]
    #[tokio::test]
    async fn untitled_thread_skips_pasted_prompts(
        year: WrappedYear,
        #[case] prompts: Vec<String>,
        #[case] title: &str,
    ) {
        let mut thread = Thread::new("a", in_year(&year, 1), 4);
        thread.prompts = prompts;
        let db = database(&[thread]).await;

        let facts = load_threads(&db, &year, &Redactor::default()).await.unwrap().unwrap().facts;
        assert_eq!(facts.longest.unwrap().title, title);
    }

    /// A redactor with a pattern of the user's own, as `[security] redact_patterns` configures.
    #[fixture]
    fn acme() -> Redactor {
        Redactor::new(vec![regex::Regex::new(r"ACME-\d+").unwrap()], BuiltinSecrets::On)
    }

    #[rstest]
    #[case::title(|thread: &mut Thread| thread.title = Some("ship ACME-123"), "ship ****")]
    #[tokio::test]
    async fn user_redact_patterns_apply_to_the_thread(
        year: WrappedYear,
        acme: Redactor,
        #[case] customize: fn(&mut Thread),
        #[case] title: &str,
    ) {
        let mut thread = Thread::new("a", in_year(&year, 1), 2);
        customize(&mut thread);
        let db = database(&[thread]).await;

        let longest =
            load_threads(&db, &year, &acme).await.unwrap().unwrap().facts.longest.unwrap();
        assert_eq!(longest.title, title);
    }
}
