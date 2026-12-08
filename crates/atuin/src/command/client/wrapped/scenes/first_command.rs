//! The first command that the user ran in the year.

use std::fmt::{self, Display};
use std::time::Duration;

use atuin_client::history::HistoryImported;
use atuin_common::string::ellipsis::{Indicator, Pos};
use atuin_common::string::{EllipsizeExt as _, Measure};

use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::facts::history::FirstCommand;
use crate::command::client::wrapped::player::compose::{BOX_ROOM, LINE_ROOM};
use crate::command::client::wrapped::player::prose::{Prose, prose};
use crate::command::client::wrapped::player::script::{Ending, Scene, Step, Wrap};
use crate::command::client::wrapped::verdict::Verdicts;

/// The columns that the directory can take up, which keep "You ran it from DIRECTORY." on one
/// line. The words around the directory take up 17 columns.
const DIRECTORY_ROOM: u16 = LINE_ROOM - 17;

/// The scene that shows the first command of the year, or `None` if the user didn't run any.
pub fn scene(facts: &Facts, _verdicts: &Verdicts) -> Option<Scene> {
    let first = facts.history.first_command.as_ref()?;
    let mut steps = vec![
        Step::Line(prose!("The first command you ran in {year} was|", year = facts.year.year)),
        Step::Boxed {
            prose: prose!("`{command}`", command = OneLine(&first.command)),
            wrap: Wrap::Words,
        },
        Step::Line(prose!(
            "||on **{day}**, at **{time}**.",
            day = first.at.strftime("%B %-d"),
            time = first.at.strftime("%-I:%M%P"),
        )),
    ];
    for line in [outcome(first), directory(&first.cwd)].into_iter().flatten() {
        steps.extend([Step::Blank, Step::Line(line)]);
    }
    Some(Scene {
        name: "first command",
        steps,
        ending: Ending::WaitForKey,
    })
}

/// How the command ended, which is `None` if its exit code is unknown.
fn outcome(first: &FirstCommand) -> Option<Prose> {
    let exit = first.exit?;
    let outcome = match (exit, first.duration) {
        (0, Some(duration)) => prose!("||It completed in **{took}**.", took = Took(duration)),
        (0, None) => prose!("||It completed successfully."),
        (_, Some(duration)) => prose!(
            "||It *failed* in **{took}** with exit code **{code}**.",
            took = Took(duration),
            code = exit,
        ),
        (_, None) => prose!("||It *failed* with exit code **{code}**.", code = exit),
    };
    Some(outcome)
}

/// Where the command ran, which is `None` if the directory is unknown.
fn directory(cwd: &str) -> Option<Prose> {
    if cwd.is_empty() || cwd == HistoryImported::UNKNOWN_CWD {
        return None;
    }
    let room = Measure::Columns(usize::from(DIRECTORY_ROOM));
    Some(prose!(
        "||You ran it from `{dir}`.",
        dir = cwd.ellipsize(room, Pos::Middle, Indicator::UNICODE),
    ))
}

/// The first line of a command, cut to fit in a box on one line.
struct OneLine<'a>(&'a str);

impl Display for OneLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let command = self.0.trim();
        let room = usize::from(BOX_ROOM);
        let Some((first, _)) = command.split_once(['\n', '\r']) else {
            let shown = command.ellipsize(Measure::Columns(room), Pos::End, Indicator::UNICODE);
            return write!(f, "{shown}");
        };
        // The ellipsis stands for the lines that the box leaves out, and for any part of the
        // first line that doesn't fit.
        let first = first.trim_end();
        let shown = first.ellipsize(Measure::Columns(room - 1), Pos::End, Indicator::new(""));
        write!(f, "{shown}…")
    }
}

/// How long a command took, in words that are as precise as the length warrants.
struct Took(Duration);

impl Display for Took {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const HUNDREDTH: u128 = 10_000_000;
        const TENTH: u128 = 10 * HUNDREDTH;
        const SECOND: u128 = 10 * TENTH;
        const MINUTE: u128 = 60 * SECOND;

        let nanos = self.0.as_nanos();
        let rounded = |unit: u128| (nanos + unit / 2) / unit;
        let hundredths = rounded(HUNDREDTH);
        if hundredths == 0 {
            return f.write_str("under 0.01 seconds");
        }
        if hundredths < 100 {
            return write!(f, "0.{hundredths:02} seconds");
        }
        let tenths = rounded(TENTH);
        if tenths < 600 {
            return write!(f, "{}.{} seconds", tenths / 10, tenths % 10);
        }
        let seconds = rounded(SECOND);
        let pair = if seconds < 3600 {
            Pair {
                larger: Count::new(seconds / 60, "minute"),
                smaller: Count::new(seconds % 60, "second"),
            }
        } else {
            let minutes = rounded(MINUTE);
            Pair {
                larger: Count::new(minutes / 60, "hour"),
                smaller: Count::new(minutes % 60, "minute"),
            }
        };
        write!(f, "{pair}")
    }
}

/// A whole number of a unit, such as "1 minute" or "2 minutes".
struct Count {
    number: u128,
    unit: &'static str,
}

impl Count {
    const fn new(number: u128, unit: &'static str) -> Self {
        Self { number, unit }
    }
}

impl Display for Count {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plural = if self.number == 1 {
            ""
        } else {
            "s"
        };
        write!(f, "{} {}{plural}", self.number, self.unit)
    }
}

/// Two counts, such as "3 minutes and 12 seconds", which leave out `smaller` if it's zero.
struct Pair {
    larger: Count,
    smaller: Count,
}

impl Display for Pair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.larger)?;
        if self.smaller.number > 0 {
            write!(f, " and {}", self.smaller)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use jiff::Timestamp;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use ratatui::layout::Rect;
    use rstest::{fixture, rstest};
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::compose::compose;
    use crate::command::client::wrapped::player::prose::{Piece, Role};
    use crate::command::client::wrapped::player::timing::BEAT_LONG;

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// `git status`, which completed in 40 ms at 9:41am on January 2.
    #[fixture]
    fn first(year: WrappedYear) -> FirstCommand {
        FirstCommand {
            command: "git status".to_owned(),
            at: date(2026, 1, 2).at(9, 41, 0, 0).to_zoned_datetime(year.tz).unwrap(),
            duration: Some(Duration::from_millis(40)),
            exit: Some(0),
            cwd: "~/code/atuin".to_owned(),
        }
    }

    /// The scene for `first`, with the rest of the facts from a demo profile.
    fn scene_of(first: FirstCommand, year: WrappedYear) -> Scene {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.history.first_command = Some(first);
        scene(&facts, &Verdicts::of(&facts)).expect("the year has a first command")
    }

    /// The text of the scene's lines and boxes, with the text of a box in brackets.
    fn texts(scene: &Scene) -> Vec<String> {
        let text = |step: &Step| match step {
            Step::Line(prose) => Some(prose.to_string()),
            Step::Boxed { prose, .. } => Some(format!("[{prose}]")),
            _ => None,
        };
        scene.steps.iter().filter_map(text).collect()
    }

    fn boxed(scene: &Scene) -> &Prose {
        let mut boxes = scene.steps.iter().filter_map(|step| match step {
            Step::Boxed { prose, .. } => Some(prose),
            _ => None,
        });
        boxes.next().expect("the command is boxed")
    }

    /// The rows that `step` takes up on the smallest screen.
    fn rows(step: Step) -> usize {
        let composition = compose(&[step], &[], Rect::new(0, 0, 80, 24));
        let rows: HashSet<u16> = composition.cells.iter().map(|cell| cell.y).collect();
        rows.len()
    }

    #[rstest]
    fn first_command_completed_variant(first: FirstCommand, year: WrappedYear) {
        let scene = scene_of(first, year);

        assert_eq!(texts(&scene), [
            "The first command you ran in 2026 was",
            "[git status]",
            "on January 2, at 9:41am.",
            "It completed in 0.04 seconds.",
            "You ran it from ~/code/atuin.",
        ]);
        assert_eq!(boxed(&scene).pieces(), [Piece::Text {
            text: "git status".to_owned(),
            role: Role::Code,
        }]);
        assert_eq!(scene.ending, Ending::WaitForKey);
    }

    /// The scene waits a long beat between the boxed command and its date.
    #[rstest]
    fn first_command_waits_long_before_date(first: FirstCommand, year: WrappedYear) {
        let scene = scene_of(first, year);
        let composition = compose(&scene.steps, &[], Rect::new(0, 0, 80, 24));
        let mut rows: Vec<u16> = composition.cells.iter().map(|cell| cell.y).collect();
        rows.sort_unstable();
        rows.dedup();
        // The rows of text are the line before the box, the command and the date.
        let [_, command, date, ..] = rows[..] else {
            panic!("{rows:?}");
        };
        let row_cells =
            |y: u16| composition.cells.iter().filter(move |cell| cell.y == y).map(|cell| cell.at);
        let typed = row_cells(command).max().expect("the command has cells");
        let dated = row_cells(date).min().expect("the date has cells");
        let pause = dated.saturating_sub(typed);
        assert!(pause >= BEAT_LONG, "{pause:?}");
    }

    #[rstest]
    fn first_command_failed_variant(mut first: FirstCommand, year: WrappedYear) {
        first.duration = Some(Duration::from_millis(2_340));
        first.exit = Some(127);

        assert_eq!(texts(&scene_of(first, year)), [
            "The first command you ran in 2026 was",
            "[git status]",
            "on January 2, at 9:41am.",
            "It failed in 2.3 seconds with exit code 127.",
            "You ran it from ~/code/atuin.",
        ]);
    }

    #[rstest]
    #[case::completed_in_unknown_time(Some(0), None, Some("It completed successfully."))]
    #[case::failed_in_unknown_time(Some(1), None, Some("It failed with exit code 1."))]
    #[case::unknown_exit(None, Some(Duration::from_secs(1)), None)]
    #[case::nothing_known(None, None, None)]
    fn outcome_cases(
        mut first: FirstCommand,
        year: WrappedYear,
        #[case] exit: Option<i64>,
        #[case] duration: Option<Duration>,
        #[case] expected: Option<&str>,
    ) {
        first.exit = exit;
        first.duration = duration;

        let texts = texts(&scene_of(first, year));
        let outcome = texts.iter().find(|text| text.starts_with("It "));
        assert_eq!(outcome.map(String::as_str), expected, "{texts:#?}");
    }

    /// The `…` hugs the last character that the box keeps of a command that is cut at a space.
    #[rstest]
    #[case::one_line(format!("{} rest", "x".repeat(66)))]
    #[case::lines(format!("{} rest\nsecond", "x".repeat(66)))]
    fn ellipsis_hugs_the_command(#[case] command: String) {
        assert_eq!(OneLine(&command).to_string(), format!("{}…", "x".repeat(66)));
    }

    #[rstest]
    #[case::unknown("unknown")]
    #[case::empty("")]
    fn unknown_directory_is_left_out(
        mut first: FirstCommand,
        year: WrappedYear,
        #[case] cwd: &str,
    ) {
        first.cwd = cwd.to_owned();

        let texts = texts(&scene_of(first, year));
        assert_eq!(texts.last().map(String::as_str), Some("It completed in 0.04 seconds."));
    }

    #[rstest]
    #[case::morning("2026-01-02T09:41:00Z", "UTC", "on January 2, at 9:41am.")]
    #[case::after_midnight("2026-01-01T00:05:00Z", "UTC", "on January 1, at 12:05am.")]
    #[case::after_noon("2026-03-14T12:30:00Z", "UTC", "on March 14, at 12:30pm.")]
    #[case::local_time("2026-01-02T02:30:00Z", "America/New_York", "on January 1, at 9:30pm.")]
    fn date_cases(
        mut first: FirstCommand,
        year: WrappedYear,
        #[case] at: &str,
        #[case] tz: &str,
        #[case] expected: &str,
    ) {
        let tz = TimeZone::get(tz).unwrap();
        first.at = at.parse::<Timestamp>().unwrap().to_zoned_datetime(tz);

        assert_eq!(texts(&scene_of(first, year))[2], expected);
    }

    #[rstest]
    #[case::zero(Duration::ZERO, "under 0.01 seconds")]
    #[case::rounds_down_to_zero(Duration::from_micros(4_999), "under 0.01 seconds")]
    #[case::rounds_up_to_a_hundredth(Duration::from_millis(5), "0.01 seconds")]
    #[case::hundredths(Duration::from_millis(40), "0.04 seconds")]
    #[case::just_under_a_second(Duration::from_millis(994), "0.99 seconds")]
    #[case::rounds_up_to_a_second(Duration::from_millis(996), "1.0 seconds")]
    #[case::tenths(Duration::from_millis(2_340), "2.3 seconds")]
    #[case::just_under_a_minute(Duration::from_millis(59_940), "59.9 seconds")]
    #[case::rounds_up_to_a_minute(Duration::from_millis(59_960), "1 minute")]
    #[case::a_minute_and_a_second(Duration::from_secs(61), "1 minute and 1 second")]
    #[case::minutes_and_seconds(Duration::from_secs(192), "3 minutes and 12 seconds")]
    #[case::whole_minutes(Duration::from_mins(5), "5 minutes")]
    #[case::just_under_an_hour(Duration::from_secs(3_599), "59 minutes and 59 seconds")]
    #[case::an_hour(Duration::from_hours(1), "1 hour")]
    #[case::an_hour_and_a_minute(Duration::from_mins(61), "1 hour and 1 minute")]
    #[case::hours_and_minutes(Duration::from_secs(8_000), "2 hours and 13 minutes")]
    #[case::days(Duration::from_hours(72), "72 hours")]
    fn duration_format_cases(#[case] duration: Duration, #[case] expected: &str) {
        assert_eq!(Took(duration).to_string(), expected);
    }

    #[rstest]
    #[case::long_line("curl -fsSL https://example.com/install.sh ".repeat(8), "curl -fsSL")]
    #[case::wide_graphemes("echo 你好世界 ".repeat(12), "echo 你好世界")]
    #[case::many_lines("for i in 1 2 3\ndo\n  echo $i\ndone".to_owned(), "for i in 1 2 3")]
    fn long_command_is_cut_to_one_line(
        mut first: FirstCommand,
        year: WrappedYear,
        #[case] command: String,
        #[case] start: &str,
    ) {
        first.command = command;

        let scene = scene_of(first, year);
        let command = boxed(&scene);
        let text = command.to_string();
        assert!(text.starts_with(start), "{text:?}");
        assert!(text.ends_with('…'), "{text:?}");
        assert!(text.width() <= usize::from(BOX_ROOM), "{text:?}");
        assert_eq!(
            rows(Step::Boxed {
                prose: command.clone(),
                wrap: Wrap::Words
            }),
            1,
            "{text:?}"
        );
    }

    #[rstest]
    #[case::long_path(format!("~/{}", "deeply/nested/".repeat(10)))]
    #[case::wide_path(format!("~/{}", "文件夹/".repeat(30)))]
    fn long_directory_fits_on_one_line(
        mut first: FirstCommand,
        year: WrappedYear,
        #[case] cwd: String,
    ) {
        first.cwd = cwd;

        let scene = scene_of(first, year);
        let Some(Step::Line(directory)) = scene.steps.last() else {
            panic!("the scene ends with the directory: {:#?}", scene.steps);
        };
        let text = directory.to_string();
        assert!(text.starts_with("You ran it from ~/"), "{text:?}");
        assert!(text.contains('…'), "{text:?}");
        assert_eq!(rows(Step::Line(directory.clone())), 1, "{text:?}");
    }
}
