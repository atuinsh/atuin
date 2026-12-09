//! The user's threads with agents: how many there were, how long the user spent in them, and the
//! longest and the shortest of them.

use std::fmt::{self, Display};
use std::time::Duration;

use atuin_common::num::{Abbreviated, Grouped};
use atuin_common::string::ellipsis::{Indicator, Pos};
use atuin_common::string::{EllipsizeExt as _, Measure};
use jiff::tz::TimeZone;

use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::facts::threads::{ThreadFacts, ThreadSummary};
use crate::command::client::wrapped::player::compose::BOX_ROOM;
use crate::command::client::wrapped::player::prose::{Prose, prose};
use crate::command::client::wrapped::player::script::{Ending, Scene, Step, Wrap};
use crate::command::client::wrapped::verdict::Verdicts;
use crate::command::client::wrapped::wording::{Count, Noun, Talking};

/// The columns that a thread's title can take up.
const TITLE_ROOM: u16 = 60;
const _: () = assert!(TITLE_ROOM <= BOX_ROOM, "a title fits on one line of its box");
/// How a thread's start reads, such as "Tuesday, March 3 at 2:14pm".
const START_FORMAT: &str = "%A, %B %-d at %-I:%M%P";
/// What goes between a thread's start and its harness.
const META_HARNESS: &str = ", in ";

/// The scene that counts the user's threads and the time that the user spent talking in them, or
/// `None` if the user didn't start any threads.
pub fn scene(facts: &Facts, _verdicts: &Verdicts) -> Option<Scene> {
    let threads = facts.threads.as_ref()?;
    Some(Scene {
        name: "threads",
        steps: vec![
            Step::Heading(prose!("Threads")),
            Step::Blank,
            Step::Line(totals(facts, threads)),
            Step::Blank,
            Step::Line(prose!(
                "||You spent **{talking}** talking to agents.",
                talking = Talking::new(threads.talking),
            )),
        ],
        ending: Ending::WaitForKey,
    })
}

/// The scene that shows the user's longest and shortest threads, or `None` without a longest
/// thread: if the user didn't start any threads, or if the threads all have the same length.
///
/// When the longest thread is also the shortest, because the user started only one thread, the
/// scene shows it once. The two threads share one screen, which fits them at the smallest size
/// that the film plays at.
pub fn longest_shortest(facts: &Facts, _verdicts: &Verdicts) -> Option<Scene> {
    let threads = facts.threads.as_ref()?;
    let longest = threads.longest.as_ref()?;
    let tz = &facts.year.tz;
    let mut steps = Vec::new();
    if let Some(shortest) = threads.shortest.as_ref().filter(|&shortest| shortest != longest) {
        steps.extend(thread(prose!("Your *longest* thread was:|"), longest, tz));
        steps.extend([Step::Blank, Step::Blank]);
        steps.extend(thread(prose!("||Your *shortest* thread was:|"), shortest, tz));
    } else {
        let label = prose!("Your *longest* thread was also your *shortest*:|");
        steps.extend(thread(label, longest, tz));
    }
    Some(Scene {
        name: "longest and shortest threads",
        steps,
        ending: Ending::WaitForKey,
    })
}

/// How many threads the user started, with their messages and tokens.
///
/// The line leaves out the tokens if none were counted, because some harnesses don't record them.
fn totals(facts: &Facts, counts: &ThreadFacts) -> Prose {
    let started = u64::from(counts.started);
    if counts.tokens == 0 {
        return prose!(
            "In {year}, you started **{threads}** agent {thread},\nwith a total of **{messages}** \
             {message}.",
            year = facts.year.year,
            threads = Grouped(started),
            thread = Noun::new(started, "thread"),
            messages = Grouped(counts.messages),
            message = Noun::new(counts.messages, "message"),
        );
    }
    prose!(
        "In {year}, you started **{threads}** agent {thread},\nwith a total of **{messages}** \
         {message} and **{tokens}** {token}.",
        year = facts.year.year,
        threads = Grouped(started),
        thread = Noun::new(started, "thread"),
        messages = Grouped(counts.messages),
        message = Noun::new(counts.messages, "message"),
        tokens = Abbreviated(counts.tokens),
        token = Noun::new(counts.tokens, "token"),
    )
}

/// The steps that show a thread: `label`, a box with the thread's title and the line that says
/// when the thread started in `tz`, and a sentence with the thread's counts and span.
fn thread(label: Prose, summary: &ThreadSummary, tz: &TimeZone) -> [Step; 5] {
    [
        Step::Line(label),
        Step::Blank,
        Step::Boxed {
            prose: prose!(
                "{title}\n~{meta}~",
                title = Title(&summary.title),
                meta = Meta { summary, tz },
            ),
            wrap: Wrap::Words,
        },
        Step::Blank,
        Step::Line(sentence(summary)),
    ]
}

/// The sentence that counts a thread's messages and tokens, and that says how long the thread
/// went on.
///
/// The sentence leaves out the tokens if none were counted, and breaks before "and went on for".
fn sentence(summary: &ThreadSummary) -> Prose {
    if summary.tokens == 0 {
        return prose!(
            "|It contained **{messages}** {message}\nand went on for **{span}**.",
            messages = Grouped(summary.messages),
            message = Noun::new(summary.messages, "message"),
            span = Span(summary.span),
        );
    }
    prose!(
        "|It contained **{messages}** {message}, used **{tokens}** {token},\nand went on for \
         **{span}**.",
        messages = Grouped(summary.messages),
        message = Noun::new(summary.messages, "message"),
        tokens = Abbreviated(summary.tokens),
        token = Noun::new(summary.tokens, "token"),
        span = Span(summary.span),
    )
}

/// The line under a thread's title: when the thread started, and the harness that it ran in.
///
/// A thread without a harness shows its start alone.
struct Meta<'a> {
    summary: &'a ThreadSummary,
    tz: &'a TimeZone,
}

impl Display for Meta<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let start = self.tz.to_datetime(self.summary.start).strftime(START_FORMAT);
        write!(f, "{start}")?;
        self.summary.harness.map_or(Ok(()), |harness| write!(f, "{META_HARNESS}{harness}"))
    }
}

/// A thread's title on one line, cut with `…` to fit in [`TITLE_ROOM`] columns.
///
/// A title of several lines shows its first line, and `…` stands for the lines that it leaves out.
struct Title<'a>(&'a str);

impl Display for Title<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut lines = self.0.trim().split(['\n', '\r']);
        let first = lines.next().unwrap_or_default().trim_end();
        if lines.next().is_none() {
            let room = Measure::Columns(usize::from(TITLE_ROOM));
            return write!(f, "{}", first.ellipsize(room, Pos::End, Indicator::UNICODE));
        }
        let room = Measure::Columns(usize::from(TITLE_ROOM - 1));
        write!(f, "{}…", first.ellipsize(room, Pos::End, Indicator::new("")))
    }
}

/// The time from a thread's first message to its last.
///
/// The span reads like [`Talking`], except that a span below a minute reads in seconds.
struct Span(Duration);

impl Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.as_secs() {
            0 => f.write_str("no time at all"),
            seconds @ 1..60 => write!(f, "{}", Count::new(seconds, "second")),
            _ => write!(f, "{}", Talking::new(self.0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use ratatui::layout::Rect;
    use rstest::{fixture, rstest};
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::facts::threads::ThreadFacts;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::compose::{LINE_ROOM, compose};
    use crate::command::client::wrapped::player::draw::prompt_line;
    use crate::command::client::wrapped::player::prose::{Piece, Role};
    use crate::command::client::wrapped::player::script::Ending;
    use crate::command::client::wrapped::player::timing::{MIN_HEIGHT, MIN_WIDTH};

    #[fixture]
    fn year() -> WrappedYear {
        year_in("UTC")
    }

    fn year_in(tz: &str) -> WrappedYear {
        let tz = TimeZone::get(tz).unwrap();
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(tz).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    fn at(instant: &str) -> Timestamp {
        instant.parse().unwrap()
    }

    /// A long thread with every part: a harness and tokens.
    fn longest() -> ThreadSummary {
        ThreadSummary {
            title: "Refactor the sync engine".to_owned(),
            messages: 412,
            tokens: 9_800_000,
            start: at("2026-03-03T14:14:00Z"),
            span: Duration::from_mins((3 * 24 + 4) * 60 + 12),
            harness: Some("Claude Code"),
        }
    }

    /// A short thread of another harness.
    fn shortest() -> ThreadSummary {
        ThreadSummary {
            title: "What does this regex do?".to_owned(),
            messages: 2,
            tokens: 1_900,
            start: at("2026-09-30T00:05:00Z"),
            span: Duration::from_secs(41),
            harness: Some("Codex"),
        }
    }

    /// A year of threads with counts in the thousands.
    #[fixture]
    fn threads() -> ThreadFacts {
        ThreadFacts {
            started: 1_234,
            messages: 45_678,
            tokens: 987_654_321,
            talking: Duration::from_secs((41 * 60 + 12) * 60 + 59),
            longest: Some(longest()),
            shortest: Some(shortest()),
        }
    }

    /// Facts with `threads`, and the rest from a demo profile.
    fn facts_with(threads: Option<ThreadFacts>, year: WrappedYear) -> Facts {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.threads = threads;
        facts
    }

    /// The text of the steps, with a heading after `#`, a box's text in brackets, a blank row as
    /// an empty text, and a new screen as `---`.
    fn texts(scene: &Scene) -> Vec<String> {
        let text = |step: &Step| match step {
            Step::Heading(prose) => Some(format!("# {prose}")),
            Step::Line(prose) => Some(prose.to_string()),
            Step::Boxed { prose, .. } => Some(format!("[{prose}]")),
            Step::Blank => Some(String::new()),
            Step::NewScreen => Some("---".to_owned()),
            _ => None,
        };
        scene.steps.iter().filter_map(text).collect()
    }

    /// The prose with its markup, without its beats.
    fn marked(prose: &Prose) -> String {
        let piece = |piece: &Piece| match piece {
            Piece::Text { text, role } => {
                let mark = match role {
                    Role::Emphasis => "*",
                    Role::Value => "**",
                    Role::Code => "`",
                    Role::Muted => "~",
                    _ => "",
                };
                format!("{mark}{text}{mark}")
            }
            Piece::Beat(_) => String::new(),
        };
        prose.pieces().iter().map(piece).collect()
    }

    fn threads_scene(threads: ThreadFacts, year: WrappedYear) -> Scene {
        let facts = facts_with(Some(threads), year);
        scene(&facts, &Verdicts::of(&facts)).expect("the user has threads")
    }

    fn longest_shortest_scene(threads: ThreadFacts, year: WrappedYear) -> Scene {
        let facts = facts_with(Some(threads), year);
        longest_shortest(&facts, &Verdicts::of(&facts)).expect("the user has threads")
    }

    #[rstest]
    fn threads_prose(year: WrappedYear, threads: ThreadFacts) {
        let scene = threads_scene(threads, year);

        assert_eq!(texts(&scene), [
            "# Threads",
            "",
            "In 2026, you started 1,234 agent threads,\nwith a total of 45,678 messages and 988M \
             tokens.",
            "",
            "You spent 41 hours and 12 minutes talking to agents.",
        ]);
        assert_eq!(scene.ending, Ending::WaitForKey);
    }

    #[rstest]
    #[case::one_of_each(
        1,
        1,
        1,
        "In 2026, you started 1 agent thread,\nwith a total of 1 message and 1 token."
    )]
    #[case::without_tokens(
        3,
        40,
        0,
        "In 2026, you started 3 agent threads,\nwith a total of 40 messages."
    )]
    #[case::tokens_below_a_thousand(
        3,
        40,
        940,
        "In 2026, you started 3 agent threads,\nwith a total of 40 messages and 940 tokens."
    )]
    #[case::twelve_digits(
        999_999,
        123_456_789,
        123_456_789_012,
        "In 2026, you started 999,999 agent threads,\nwith a total of 123,456,789 messages and \
         123B tokens."
    )]
    fn threads_count_cases(
        year: WrappedYear,
        threads: ThreadFacts,
        #[case] started: u32,
        #[case] messages: u64,
        #[case] tokens: u64,
        #[case] expected: &str,
    ) {
        let threads = ThreadFacts {
            started,
            messages,
            tokens,
            ..threads
        };
        let texts = texts(&threads_scene(threads, year));
        assert_eq!(texts[2], expected, "{texts:#?}");
        for line in texts[2].lines() {
            assert!(line.width() <= usize::from(LINE_ROOM), "{line:?}");
        }
    }

    /// The token total is a value, abbreviated.
    #[rstest]
    fn token_total_is_an_abbreviated_value(year: WrappedYear, threads: ThreadFacts) {
        let Step::Line(totals) = &threads_scene(threads, year).steps[2] else {
            panic!("the totals are a line");
        };
        assert!(marked(totals).ends_with("**45,678** messages and **988M** tokens."), "{totals}");
    }

    /// A thread's span reads like the time spent talking, with seconds below a minute.
    #[rstest]
    #[case::nothing(0, "no time at all")]
    #[case::a_second(1, "1 second")]
    #[case::seconds(41, "41 seconds")]
    #[case::last_second(59, "59 seconds")]
    #[case::a_minute(60, "1 minute")]
    #[case::minutes_drop_seconds(61, "1 minute")]
    #[case::hours_and_minutes((5 * 60 + 37) * 60, "5 hours and 37 minutes")]
    #[case::days(((3 * 24 + 4) * 60 + 12) * 60, "3 days, 4 hours and 12 minutes")]
    fn span_format_cases(#[case] seconds: u64, #[case] expected: &str) {
        assert_eq!(Span(Duration::from_secs(seconds)).to_string(), expected);
    }

    #[rstest]
    fn threads_scenes_need_threads(year: WrappedYear) {
        let facts = facts_with(None, year);
        let verdicts = Verdicts::of(&facts);

        assert!(scene(&facts, &verdicts).is_none());
        assert!(longest_shortest(&facts, &verdicts).is_none());
    }

    #[rstest]
    fn longest_shortest_prose(year: WrappedYear, threads: ThreadFacts) {
        let scene = longest_shortest_scene(threads, year);

        assert_eq!(texts(&scene), [
            "Your longest thread was:",
            "",
            "[Refactor the sync engine\nTuesday, March 3 at 2:14pm, in Claude Code]",
            "",
            "It contained 412 messages, used 9.8M tokens,\nand went on for 3 days, 4 hours and 12 \
             minutes.",
            "",
            "",
            "Your shortest thread was:",
            "",
            "[What does this regex do?\nWednesday, September 30 at 12:05am, in Codex]",
            "",
            "It contained 2 messages, used 1.9K tokens,\nand went on for 41 seconds.",
        ]);
        assert_eq!(scene.ending, Ending::WaitForKey);
    }

    /// "longest" and "shortest" are emphasized, the meta line is muted, and the counts and the
    /// span are values.
    #[rstest]
    fn longest_shortest_markup(year: WrappedYear, threads: ThreadFacts) {
        let scene = longest_shortest_scene(threads, year);

        let marked: Vec<String> = scene
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Line(prose) | Step::Boxed { prose, .. } => Some(marked(prose)),
                _ => None,
            })
            .collect();
        assert_eq!(marked, [
            "Your *longest* thread was:",
            "Refactor the sync engine\n~Tuesday, March 3 at 2:14pm, in Claude Code~",
            "It contained **412** messages, used **9.8M** tokens,\nand went on for **3 days, 4 \
             hours and 12 minutes**.",
            "Your *shortest* thread was:",
            "What does this regex do?\n~Wednesday, September 30 at 12:05am, in Codex~",
            "It contained **2** messages, used **1.9K** tokens,\nand went on for **41 seconds**.",
        ]);
    }

    /// The box and the sentence of a thread, for each mix of the parts that a thread can lack.
    #[rstest]
    #[case::every_part(
        longest(),
        "[Refactor the sync engine\nTuesday, March 3 at 2:14pm, in Claude Code]",
        "It contained 412 messages, used 9.8M tokens,\nand went on for 3 days, 4 hours and 12 \
         minutes."
    )]
    #[case::no_harness(
        ThreadSummary { harness: None, ..longest() },
        "[Refactor the sync engine\nTuesday, March 3 at 2:14pm]",
        "It contained 412 messages, used 9.8M tokens,\nand went on for 3 days, 4 hours and 12 \
         minutes."
    )]
    #[case::only_the_start(
        ThreadSummary { harness: None, ..longest() },
        "[Refactor the sync engine\nTuesday, March 3 at 2:14pm]",
        "It contained 412 messages, used 9.8M tokens,\nand went on for 3 days, 4 hours and 12 \
         minutes."
    )]
    #[case::no_tokens(
        ThreadSummary { tokens: 0, ..longest() },
        "[Refactor the sync engine\nTuesday, March 3 at 2:14pm, in Claude Code]",
        "It contained 412 messages\nand went on for 3 days, 4 hours and 12 minutes."
    )]
    #[case::seconds_span(
        ThreadSummary { span: Duration::from_secs(41), ..longest() },
        "[Refactor the sync engine\nTuesday, March 3 at 2:14pm, in Claude Code]",
        "It contained 412 messages, used 9.8M tokens,\nand went on for 41 seconds."
    )]
    #[case::hours_span(
        ThreadSummary { span: Duration::from_mins(5 * 60 + 37), ..longest() },
        "[Refactor the sync engine\nTuesday, March 3 at 2:14pm, in Claude Code]",
        "It contained 412 messages, used 9.8M tokens,\nand went on for 5 hours and 37 minutes."
    )]
    #[case::days_span(
        ThreadSummary { span: Duration::from_mins((12 * 24 + 1) * 60 + 1), ..longest() },
        "[Refactor the sync engine\nTuesday, March 3 at 2:14pm, in Claude Code]",
        "It contained 412 messages, used 9.8M tokens,\nand went on for 12 days, 1 hour and 1 \
         minute."
    )]
    #[case::singular_counts(
        ThreadSummary { messages: 1, tokens: 1, span: Duration::ZERO, ..longest() },
        "[Refactor the sync engine\nTuesday, March 3 at 2:14pm, in Claude Code]",
        "It contained 1 message, used 1 token,\nand went on for no time at all."
    )]
    #[case::one_second(
        ThreadSummary { messages: 1, tokens: 0, span: Duration::from_secs(1), ..longest() },
        "[Refactor the sync engine\nTuesday, March 3 at 2:14pm, in Claude Code]",
        "It contained 1 message\nand went on for 1 second."
    )]
    #[case::billions_of_tokens(
        ThreadSummary { messages: 6_212, tokens: 6_300_000_000, ..longest() },
        "[Refactor the sync engine\nTuesday, March 3 at 2:14pm, in Claude Code]",
        "It contained 6,212 messages, used 6.3B tokens,\nand went on for 3 days, 4 hours and 12 \
         minutes."
    )]
    fn thread_reads_with_its_date_and_harness(
        year: WrappedYear,
        threads: ThreadFacts,
        #[case] summary: ThreadSummary,
        #[case] boxed: &str,
        #[case] sentence: &str,
    ) {
        let threads = ThreadFacts {
            longest: Some(summary),
            ..threads
        };

        let texts = texts(&longest_shortest_scene(threads, year));
        assert_eq!(texts[2], boxed, "{texts:#?}");
        assert_eq!(texts[4], sentence, "{texts:#?}");
        for line in sentence.lines() {
            assert!(line.width() <= usize::from(LINE_ROOM), "{line:?}");
        }
    }

    /// The start reads in the user's time zone.
    #[rstest]
    #[case::utc("UTC", "Tuesday, March 3 at 11:30pm")]
    #[case::ahead_of_utc("Asia/Tokyo", "Wednesday, March 4 at 8:30am")]
    #[case::behind_utc("America/Los_Angeles", "Tuesday, March 3 at 3:30pm")]
    fn start_is_in_the_users_time_zone(
        threads: ThreadFacts,
        #[case] tz: &str,
        #[case] expected: &str,
    ) {
        let threads = ThreadFacts {
            longest: Some(ThreadSummary {
                start: at("2026-03-03T23:30:00Z"),
                harness: None,
                ..longest()
            }),
            ..threads
        };

        let texts = texts(&longest_shortest_scene(threads, year_in(tz)));
        assert_eq!(texts[2], format!("[Refactor the sync engine\n{expected}]"));
    }

    /// A user whose threads all have as many messages sees the one thread that is both the
    /// longest and the shortest once.
    #[rstest]
    fn one_thread_is_the_longest_and_the_shortest(year: WrappedYear, threads: ThreadFacts) {
        let only = ThreadSummary {
            title: "Say hello".to_owned(),
            messages: 1,
            tokens: 1,
            span: Duration::ZERO,
            ..longest()
        };
        let threads = ThreadFacts {
            started: 1,
            longest: Some(only.clone()),
            shortest: Some(only),
            ..threads
        };

        let scene = longest_shortest_scene(threads, year);
        let Step::Line(label) = &scene.steps[0] else {
            panic!("the scene starts with its label");
        };
        assert_eq!(marked(label), "Your *longest* thread was also your *shortest*:");
        assert_eq!(texts(&scene), [
            "Your longest thread was also your shortest:",
            "",
            "[Say hello\nTuesday, March 3 at 2:14pm, in Claude Code]",
            "",
            "It contained 1 message, used 1 token,\nand went on for no time at all.",
        ]);
    }

    /// Both threads, with the longest titles that can show and the largest counts, fit on one
    /// screen of the smallest size, and leave the prompt's row free.
    #[rstest]
    fn longest_and_shortest_fit_at_80x24(year: WrappedYear, threads: ThreadFacts) {
        let widest = |title: &str| ThreadSummary {
            title: title.repeat(100),
            messages: u64::MAX,
            tokens: u64::MAX,
            start: at("2026-09-30T12:59:00Z"),
            span: Duration::from_mins((1_234 * 24 + 23) * 60 + 59),
            harness: Some("Hermes Agent"),
        };
        let threads = ThreadFacts {
            longest: Some(widest("日")),
            shortest: Some(widest("x")),
            ..threads
        };
        let scene = longest_shortest_scene(threads, year);

        let metas = texts(&scene)
            .into_iter()
            .filter_map(|text| Some(text.strip_suffix(']')?.lines().nth(1)?.width()))
            .collect::<Vec<_>>();
        let meta = "Wednesday, September 30 at 12:59pm, in Hermes Agent";
        assert_eq!(metas, [meta.width(), meta.width()]);
        assert!(meta.width() <= usize::from(BOX_ROOM));
        let screens: Vec<_> = scene.screens().collect();
        assert_eq!(screens.len(), 1, "{:#?}", texts(&scene));
        let area = Rect::new(0, 0, MIN_WIDTH, MIN_HEIGHT);
        let composition = compose(&scene.steps[screens[0].clone()], &[], area);
        let prompt = prompt_line(area);
        assert!(composition.cells.iter().all(|cell| cell.y < prompt.y));
        for frame in &composition.frames {
            assert!(frame.rect.bottom() <= prompt.y, "{frame:?}");
            assert!(frame.rect.right() <= area.right(), "{frame:?}");
        }
        assert_eq!(composition.frames.len(), 2);
        for frame in &composition.frames {
            assert_eq!(frame.rect.height, 4, "the title and the meta line take a row each");
        }
    }

    /// A title is cut to one line of 60 columns, with `…` for what it leaves out, and never
    /// between the parts of a grapheme.
    #[rstest]
    #[case::short("Fix the build".to_owned(), "Fix the build".to_owned())]
    #[case::exactly_the_room("x".repeat(60), "x".repeat(60))]
    #[case::ascii("x".repeat(200), format!("{}…", "x".repeat(59)))]
    #[case::wide("日本語".repeat(70), format!("{}…", "日本語".repeat(10).chars().take(29).collect::<String>()))]
    #[case::emoji("🦀".repeat(100), format!("{}…", "🦀".repeat(29)))]
    #[case::combining("e\u{301}".repeat(100), format!("{}…", "e\u{301}".repeat(59)))]
    #[case::hugs_the_last_word(
        "Migrate every service from REST to gRPC, then back to REST when the benchmarks come in"
            .to_owned(),
        "Migrate every service from REST to gRPC, then back to REST…".to_owned()
    )]
    #[case::lines_hug_the_last_word(
        "Migrate every service from REST to gRPC, then back to REST when the benchmarks come\nin"
            .to_owned(),
        "Migrate every service from REST to gRPC, then back to REST…".to_owned()
    )]
    #[case::lines("Fix the build\nIt fails on main".to_owned(), "Fix the build…".to_owned())]
    #[case::long_first_line(
        format!("{}\nsecond line", "x".repeat(200)),
        format!("{}…", "x".repeat(59))
    )]
    fn long_titles_are_clipped(
        year: WrappedYear,
        threads: ThreadFacts,
        #[case] title: String,
        #[case] expected: String,
    ) {
        let threads = ThreadFacts {
            longest: Some(ThreadSummary { title, ..longest() }),
            ..threads
        };

        let texts = texts(&longest_shortest_scene(threads, year));
        let shown = texts[2].trim_start_matches('[').lines().next().unwrap_or_default();
        assert_eq!(shown, expected);
        assert!(expected.width() <= usize::from(TITLE_ROOM), "{expected:?}");
    }
}
