//! When in the day the user was active, with the sleep schedule archetype.

use std::fmt::Display;

use jiff::civil::Time;

use super::archetype::{Archetype, Badge};
use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::facts::sample::SampledCommand;
use crate::command::client::wrapped::player::palette::Floods;
use crate::command::client::wrapped::player::prose::{Prose, prose};
use crate::command::client::wrapped::player::script::{
    Ending, Reveals, Scene, Step, Ticker, TickerEntry,
};
use crate::command::client::wrapped::player::timing::BEAT_SHORT;
use crate::command::client::wrapped::verdict::{SleepSchedule, Verdicts, Window};

/// The scene that reveals the user's sleep schedule, or `None` if the user wasn't active enough
/// for one.
///
/// The schedule comes from the user's commands and prompts, so a user without agents has one too.
/// Before the reveal, a ticker cycles through a sample of the user's commands with their times.
pub fn scene(facts: &Facts, verdicts: &Verdicts) -> Option<Scene> {
    let schedule = verdicts.sleep?;
    let mut steps = vec![
        Step::Heading(prose!("Sleep schedule")),
        Step::Blank,
        Step::Line(prose!("We analyzed your activity to determine your sleep schedule.")),
    ];
    let sampled = &facts.history.sampled_commands;
    if !sampled.is_empty() {
        steps.extend([Step::Blank, Step::Pause(BEAT_SHORT), ticker(sampled)]);
    }
    steps.extend(reveal(schedule).steps_revealing(Reveals::SleepSchedule));
    Some(Scene {
        name: "sleep schedule",
        steps,
        ending: Ending::WaitForKey,
    })
}

/// A ticker of the sampled commands, each after the time of day when it ran.
fn ticker(sampled: &[SampledCommand]) -> Step {
    let entry = |sampled: &SampledCommand| TickerEntry {
        label: clock(sampled.time).to_string(),
        code: sampled.command.clone(),
    };
    Step::Ticker(Ticker {
        entries: sampled.iter().map(entry).collect(),
    })
}

/// The name and the flood of the sleep schedule.
pub fn badge(schedule: SleepSchedule) -> Badge {
    let name = match schedule {
        SleepSchedule::NightOwl(_) => "Night Owl",
        SleepSchedule::EarlyBird(_) => "Early Bird",
        SleepSchedule::ResponsibleAdult(_) => "Responsible Adult",
        SleepSchedule::NeedsHelp(_) | SleepSchedule::AllHours => "Needs Help",
    };
    Badge {
        name,
        flood: Floods::full_color().sleep,
    }
}

fn reveal(schedule: SleepSchedule) -> Archetype {
    let Badge { name, flood } = badge(schedule);
    match schedule {
        SleepSchedule::NightOwl(window) => Archetype {
            name,
            flood,
            setup: active(window),
            punchline: prose!("|At least you don't have to hunt for your mouse."),
        },
        SleepSchedule::EarlyBird(window) => Archetype {
            name,
            flood,
            setup: active(window),
            punchline: prose!("|Hope you don't have worms."),
        },
        SleepSchedule::ResponsibleAdult(window) => Archetype {
            name,
            flood,
            setup: active(window),
            punchline: prose!("|Suspicious."),
        },
        SleepSchedule::NeedsHelp(window) => Archetype {
            name,
            flood,
            setup: active(window),
            punchline: prose!("|Consider contacting your nearest hospital."),
        },
        SleepSchedule::AllHours => Archetype {
            name,
            flood,
            setup: prose!("||You were active at all hours of the day."),
            punchline: prose!("|Consider contacting your nearest hospital."),
        },
    }
}

/// The line that tells when in the day the user was typically active.
fn active(window: Window) -> Prose {
    prose!(
        "||You were typically active from **{start}** to **{end}**.",
        start = clock(window.start),
        end = clock(window.end),
    )
}

/// `time` as a reader of the scene would write it, such as `9:15am` or `12:00pm`.
fn clock(time: Time) -> impl Display {
    time.strftime("%-I:%M%P")
}

#[cfg(test)]
mod tests {
    use clap::ValueEnum as _;
    use jiff::civil::{Time, date, time};
    use jiff::tz::TimeZone;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use rstest::{fixture, rstest};
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::facts::sample::SampledCommand;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::compose::{
        LINE_ROOM, Playhead, column_width, compose, compose_before,
    };
    use crate::command::client::wrapped::player::draw::{PROMPT_REVEAL_SLEEP, prompt_line};
    use crate::command::client::wrapped::player::palette::{ColorDepth, Palette};
    use crate::command::client::wrapped::player::script::{Ending, Engulf};
    use crate::command::client::wrapped::player::ticker::{
        TICKER_COMMAND_WIDTH, TICKER_ROWS, TimedTicker,
    };
    use crate::command::client::wrapped::player::timing::BEAT_SHORT;

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    fn window(start: Time, end: Time) -> Window {
        Window { start, end }
    }

    /// The scene for `schedule`, with the rest of the facts from a demo profile.
    fn scene_of(schedule: Option<SleepSchedule>, year: WrappedYear) -> Option<Scene> {
        let facts = DemoProfile::Typical.facts(year);
        let verdicts = Verdicts {
            sleep: schedule,
            ..Verdicts::of(&facts)
        };
        scene(&facts, &verdicts)
    }

    /// The steps of the scene's first screen, which the reveal's flood engulfs.
    fn first_screen(scene: &Scene) -> &[Step] {
        let engulf = scene.steps.iter().position(|step| matches!(step, Step::Engulf(_)));
        &scene.steps[..engulf.expect("the reveal engulfs the first screen")]
    }

    /// The text of the steps, with a heading after `#`, a new screen as `---`, and a new screen
    /// that a flood engulfs as `~~~`.
    fn texts(scene: &Scene) -> Vec<String> {
        let text = |step: &Step| match step {
            Step::Heading(prose) => Some(format!("# {prose}")),
            Step::Line(prose) | Step::Reveal { prose, .. } => Some(prose.to_string()),
            Step::NewScreen => Some("---".to_owned()),
            Step::Engulf(_) => Some("~~~".to_owned()),
            _ => None,
        };
        scene.steps.iter().filter_map(text).collect()
    }

    #[rstest]
    #[case::night_owl(
        SleepSchedule::NightOwl(window(time(21, 15, 0, 0), time(1, 30, 0, 0))),
        "NIGHT OWL",
        "You were typically active from 9:15pm to 1:30am.",
        "At least you don't have to hunt for your mouse."
    )]
    #[case::early_bird(
        SleepSchedule::EarlyBird(window(time(5, 45, 0, 0), time(14, 0, 0, 0))),
        "EARLY BIRD",
        "You were typically active from 5:45am to 2:00pm.",
        "Hope you don't have worms."
    )]
    #[case::responsible_adult(
        SleepSchedule::ResponsibleAdult(window(time(9, 15, 0, 0), time(18, 0, 0, 0))),
        "RESPONSIBLE ADULT",
        "You were typically active from 9:15am to 6:00pm.",
        "Suspicious."
    )]
    #[case::needs_help(
        SleepSchedule::NeedsHelp(window(time(6, 0, 0, 0), time(2, 0, 0, 0))),
        "NEEDS HELP",
        "You were typically active from 6:00am to 2:00am.",
        "Consider contacting your nearest hospital."
    )]
    #[case::all_hours(
        SleepSchedule::AllHours,
        "NEEDS HELP",
        "You were active at all hours of the day.",
        "Consider contacting your nearest hospital."
    )]
    fn sleep_variants(
        year: WrappedYear,
        #[case] schedule: SleepSchedule,
        #[case] name: &str,
        #[case] setup: &str,
        #[case] punchline: &str,
    ) {
        let scene = scene_of(Some(schedule), year).expect("the user has a sleep schedule");

        assert_eq!(texts(&scene), [
            "# Sleep schedule",
            "We analyzed your activity to determine your sleep schedule.",
            "~~~",
            "Your sleep schedule:",
            name,
            setup,
            punchline,
        ]);
        let engulf = scene.steps.iter().find_map(|step| match step {
            Step::Engulf(engulf) => Some(*engulf),
            _ => None,
        });
        assert_eq!(
            engulf,
            Some(Engulf {
                flood: Floods::full_color().sleep,
                reveals: Reveals::SleepSchedule,
            })
        );
        let landing = scene.steps.iter().find_map(|step| match step {
            Step::Reveal { flood, .. } => Some(*flood),
            _ => None,
        });
        assert_eq!(landing, Some(None), "the name sweeps the flood again");
        assert_eq!(scene.ending, Ending::WaitForKey);
    }

    #[rstest]
    #[case::midnight(time(0, 0, 0, 0), "12:00am")]
    #[case::early(time(1, 30, 0, 0), "1:30am")]
    #[case::morning(time(9, 15, 0, 0), "9:15am")]
    #[case::noon(time(12, 0, 0, 0), "12:00pm")]
    #[case::afternoon(time(13, 45, 0, 0), "1:45pm")]
    #[case::late(time(23, 45, 0, 0), "11:45pm")]
    fn sleep_time_format_cases(year: WrappedYear, #[case] at: Time, #[case] expected: &str) {
        let schedule = SleepSchedule::ResponsibleAdult(window(at, at));
        let scene = scene_of(Some(schedule), year).expect("the user has a sleep schedule");

        let expected = format!("You were typically active from {expected} to {expected}.");
        assert!(texts(&scene).contains(&expected), "{:#?}", texts(&scene));
    }

    #[rstest]
    fn sleep_needs_a_schedule(year: WrappedYear) {
        assert!(scene_of(None, year).is_none());
    }

    /// Each line of the archetype's text fits in the text column, so that no word is left on a
    /// line of its own.
    #[rstest]
    fn archetype_lines_fit(
        #[values(
            SleepSchedule::NightOwl(window(time(22, 45, 0, 0), time(12, 45, 0, 0))),
            SleepSchedule::EarlyBird(window(time(22, 45, 0, 0), time(12, 45, 0, 0))),
            SleepSchedule::ResponsibleAdult(window(time(22, 45, 0, 0), time(12, 45, 0, 0))),
            SleepSchedule::NeedsHelp(window(time(22, 45, 0, 0), time(12, 45, 0, 0))),
            SleepSchedule::AllHours
        )]
        schedule: SleepSchedule,
    ) {
        let Archetype {
            setup, punchline, ..
        } = reveal(schedule);
        for text in [setup.to_string(), punchline.to_string()] {
            for line in text.lines() {
                assert!(line.width() <= usize::from(LINE_ROOM), "{line:?}");
            }
        }
    }

    /// A user without agent history still has a sleep schedule from the commands that the user
    /// typed.
    #[rstest]
    fn sleep_without_agents(year: WrappedYear) {
        let facts = DemoProfile::Solo.facts(year);
        assert!(scene(&facts, &Verdicts::of(&facts)).is_some());
    }

    /// Without sampled commands, the first screen has the heading and the line about the
    /// analysis, and no ticker.
    #[rstest]
    fn no_commands_means_no_ticker(year: WrappedYear) {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.history.sampled_commands.clear();
        let scene = scene(&facts, &Verdicts::of(&facts)).expect("the user has a sleep schedule");

        let first = first_screen(&scene);
        assert!(matches!(first, [Step::Heading(_), Step::Blank, Step::Line(_)]), "{first:#?}");
    }

    /// The ticker shows the sampled commands in the order of the sample, each after the time of
    /// day when it ran. The ticker starts below a blank row, a beat after the line above it.
    #[rstest]
    fn ticker_shows_the_sampled_commands(year: WrappedYear) {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.history.sampled_commands = vec![
            SampledCommand {
                command: "git pull".to_owned(),
                time: time(9, 14, 0, 0),
            },
            SampledCommand {
                command: "cargo build --release".to_owned(),
                time: time(23, 2, 0, 0),
            },
        ];
        let scene = scene(&facts, &Verdicts::of(&facts)).expect("the user has a sleep schedule");

        let first = first_screen(&scene);
        let [.., Step::Line(_), Step::Blank, Step::Pause(pause), Step::Ticker(ticker)] = first
        else {
            panic!("the first screen doesn't end on a ticker: {first:#?}");
        };
        assert_eq!(*pause, BEAT_SHORT);
        let labels: Vec<&str> = ticker.entries.iter().map(|entry| entry.label.as_str()).collect();
        let codes: Vec<&str> = ticker.entries.iter().map(|entry| entry.code.as_str()).collect();
        assert_eq!(labels, ["9:14am", "11:02pm"]);
        assert_eq!(codes, ["git pull", "cargo build --release"]);
    }

    /// On the smallest screen, the first screen of every demo profile shows the whole ticker. The
    /// reveal prompt sits one blank row below the ticker, and the screen's bottom row stays clear.
    #[rstest]
    fn sleep_screen_fits(year: WrappedYear) {
        let area = Rect::new(0, 0, 80, 24);
        for &profile in DemoProfile::value_variants() {
            let facts = profile.facts(year.clone());
            let scene = scene(&facts, &Verdicts::of(&facts)).expect("every profile sleeps");
            let screen = scene.screens().next().expect("the scene has a first screen");
            let engulf = scene.engulf_after(&screen);
            let composition = compose_before(&scene.steps[screen], &[], engulf, area);

            let [ticker] = composition.tickers.as_slice() else {
                panic!("{profile:?} has no ticker");
            };
            assert_eq!(ticker.rect.height, TICKER_ROWS, "{profile:?}");
            let prompt = composition.reveal_prompt.expect("an engulf follows the first screen");
            assert_eq!(prompt.text, PROMPT_REVEAL_SLEEP, "{profile:?}");
            assert_eq!(prompt.rect.y, ticker.rect.bottom() + 1, "{profile:?}");
            assert!(prompt.rect.y < prompt_line(area).y, "{profile:?} reaches the bottom row");
        }
    }

    /// The text of each row of `ticker` once the ticker is full.
    fn full_rows(ticker: &TimedTicker, area: Rect) -> Vec<String> {
        let mut buf = Buffer::empty(area);
        ticker.draw(&Playhead::COMPLETE, &Palette::new(ColorDepth::TrueColor), &mut buf);
        let row = |y| {
            let text: String =
                (ticker.rect.left()..ticker.rect.right()).map(|x| buf[(x, y)].symbol()).collect();
            text.trim_end().to_owned()
        };
        (ticker.rect.top()..ticker.rect.bottom()).map(row).collect()
    }

    /// A sample of fewer commands than the ticker has rows shows a row for each command, in the
    /// order of the sample, without a gap. A sample without commands shows no ticker.
    #[rstest]
    fn ticker_has_a_row_for_each_of_a_few_commands(
        year: WrappedYear,
        #[values(0, 1, 4)] count: usize,
    ) {
        let area = Rect::new(0, 0, 80, 24);
        let mut facts = DemoProfile::Artisan.facts(year);
        let sampled = |command: &str, hour| SampledCommand {
            command: command.to_owned(),
            time: time(hour, 30, 0, 0),
        };
        facts.history.sampled_commands =
            vec![sampled("make", 6), sampled("git pull", 9), sampled("ls", 12), sampled("w", 13)];
        facts.history.sampled_commands.truncate(count);
        let scene = scene(&facts, &Verdicts::of(&facts)).expect("the user has a sleep schedule");
        let composition = compose(first_screen(&scene), &[], area);

        let shown: Vec<String> =
            composition.tickers.iter().flat_map(|ticker| full_rows(ticker, area)).collect();
        let expected: Vec<String> = facts
            .history
            .sampled_commands
            .iter()
            .map(|sampled| format!("{:>7}  {}", clock(sampled.time).to_string(), sampled.command))
            .collect();
        assert_eq!(shown, expected);
    }

    /// The long `claude -p` command of `AgentHeavy` is cut with an ellipsis, and the ticker is
    /// centered in the text column.
    #[rstest]
    fn agent_heavy_ticker_is_centered_and_clipped(year: WrappedYear) {
        let area = Rect::new(0, 0, 80, 24);
        let facts = DemoProfile::AgentHeavy.facts(year);
        let scene = scene(&facts, &Verdicts::of(&facts)).expect("the user has a sleep schedule");
        let composition = compose(first_screen(&scene), &[], area);
        let [ticker] = composition.tickers.as_slice() else {
            panic!("the first screen has no ticker");
        };

        let column_width = column_width(area.width);
        let column_x = (area.width - column_width) / 2;
        let margin = (column_width - ticker.rect.width) / 2;
        assert_eq!(ticker.rect.x, column_x + margin, "{:?}", ticker.rect);
        let long = ticker.lines.iter().find(|line| line.code.starts_with("claude -p \"the tests"));
        let long = long.expect("the long `claude -p` command is in the sample");
        assert!(long.code.ends_with('…'), "{}", long.code);
        assert_eq!(long.code.width(), usize::from(TICKER_COMMAND_WIDTH));
    }
}
