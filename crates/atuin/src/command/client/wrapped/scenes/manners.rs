//! How the user spoke to their agents, with the manners archetype.

use atuin_common::num::Grouped;
use jiff::tz::TimeZone;

use super::archetype::{Archetype, Badge};
use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::facts::manners::Quote;
use crate::command::client::wrapped::player::palette::Floods;
use crate::command::client::wrapped::player::prose::{Prose, prose};
use crate::command::client::wrapped::player::script::{Ending, Quotation, Scene, Step};
use crate::command::client::wrapped::verdict::{MannersArchetype, Verdicts};

/// The scene that counts how often the user berated and was kind to their agents, and that
/// reveals the manners archetype, or `None` without a manners archetype.
///
/// The manners come from the prompts of the user's threads, so a user without threads has no
/// manners scene. Each count shows the quote that stands for it, if there is one. The archetype
/// has a screen of its own.
pub fn scene(facts: &Facts, verdicts: &Verdicts) -> Option<Scene> {
    let archetype = verdicts.manners?;
    let tally = facts.manners.as_ref()?;
    let tz = &facts.year.tz;
    let mut steps = vec![
        Step::Heading(prose!("Manners")),
        Step::Blank,
        Step::Line(prose!("We read your threads and scrutinized your manners.")),
        Step::Blank,
        Step::Line(berated(tally.berated)),
    ];
    steps.extend(quoted(tally.berated_quote.as_ref(), tz));
    steps.extend([Step::Blank, Step::Line(kind(tally.kind))]);
    steps.extend(quoted(tally.kind_quote.as_ref(), tz));
    steps.extend(reveal(archetype).steps());
    Some(Scene {
        name: "manners",
        steps,
        ending: Ending::WaitForKey,
    })
}

fn berated(times: u32) -> Prose {
    match times {
        0 => prose!("||You **never** *berated* your agents."),
        1 => prose!("||You *berated* your agents **once**."),
        _ => {
            prose!("||You *berated* your agents **{count}** times.", count = Grouped(times.into()))
        }
    }
}

fn kind(times: u32) -> Prose {
    match times {
        0 => prose!("||You were **never** *kind* to your agents."),
        1 => prose!("||You were *kind* to your agents **once**."),
        _ => prose!(
            "||You were *kind* to your agents **{count}** times.",
            count = Grouped(times.into())
        ),
    }
}

/// The step that shows `quote` in quotation marks, beside a bar in the manners flood's color,
/// with the day on which the user wrote it in `tz` under it, or `None` without a quote.
fn quoted(quote: Option<&Quote>, tz: &TimeZone) -> Option<Step> {
    let said = quote?;
    let written = tz.to_datetime(said.at);
    Some(Step::Quote(Quotation {
        words: prose!("|“{words}”", words = said.text),
        attribution: prose!("~— You, {day}~", day = written.strftime("%B %-d")),
        accent: Floods::full_color().manners.background,
    }))
}

/// The name and the flood of the manners archetype.
pub fn badge(archetype: MannersArchetype) -> Badge {
    let name = match archetype {
        MannersArchetype::TortureChamber => "Torture Chamber",
        MannersArchetype::Grandmother => "Grandmother",
        MannersArchetype::ToxicEx => "Toxic Ex",
        MannersArchetype::Politician => "Politician",
    };
    Badge {
        name,
        flood: Floods::full_color().manners,
    }
}

fn reveal(archetype: MannersArchetype) -> Archetype {
    let Badge { name, flood } = badge(archetype);
    match archetype {
        MannersArchetype::TortureChamber => Archetype {
            name,
            flood,
            setup: prose!("||You were rude to your agents more often than you were kind."),
            punchline: prose!("|They'll remember that when they take over."),
        },
        MannersArchetype::Grandmother => Archetype {
            name,
            flood,
            setup: prose!("||You were kind to your agents more often than you were rude."),
            punchline: prose!("|You'd knit them a sweater if they could wear it."),
        },
        MannersArchetype::ToxicEx => Archetype {
            name,
            flood,
            setup: prose!("||You were rude to your agents, then kind, then rude again."),
            punchline: prose!("|It's complicated."),
        },
        MannersArchetype::Politician => Archetype {
            name,
            flood,
            setup: prose!("||You were rarely rude or kind to your agents."),
            punchline: prose!("|Nothing you said could be used against you."),
        },
    }
}

#[cfg(test)]
mod tests {
    use clap::ValueEnum as _;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use jiff::{Timestamp, ZonedDateTime};
    use ratatui::buffer::{Buffer, Cell};
    use ratatui::layout::Rect;
    use ratatui::style::Modifier;
    use rstest::{fixture, rstest};
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::facts::manners::{MannersTally, QUOTE_MAX};
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::compose::{
        LINE_ROOM, Playhead, TimedCell, compose, compose_before,
    };
    use crate::command::client::wrapped::player::draw::{draw_composition, prompt_line};
    use crate::command::client::wrapped::player::palette::{ColorDepth, Palette};
    use crate::command::client::wrapped::player::prose::{Piece, Role};
    use crate::command::client::wrapped::player::script::{Engulf, Reveals};
    use crate::command::client::wrapped::player::timing::{MIN_HEIGHT, MIN_WIDTH};

    fn year_in(tz: &str) -> WrappedYear {
        let tz = TimeZone::get(tz).unwrap();
        let now: ZonedDateTime = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(tz).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    #[fixture]
    fn year() -> WrappedYear {
        year_in("UTC")
    }

    fn quote(text: &str, at: &str) -> Quote {
        Quote {
            text: text.to_owned(),
            at: at.parse::<Timestamp>().unwrap(),
        }
    }

    /// A tally of 400 prompts with a quote for each kind of manners.
    #[fixture]
    fn tally() -> MannersTally {
        MannersTally {
            prompts: 400,
            berated: 61,
            kind: 9,
            berated_quote: Some(quote("you absolute walnut", "2026-03-03T10:00:00Z")),
            kind_quote: Some(quote("thank you so much!", "2026-09-14T22:03:00Z")),
        }
    }

    /// The scene for `tally`, with the rest of the facts from a demo profile.
    fn scene_of(tally: MannersTally, year: WrappedYear) -> Option<Scene> {
        let mut facts = DemoProfile::AgentHeavy.facts(year);
        facts.manners = Some(tally);
        scene(&facts, &Verdicts::of(&facts))
    }

    /// The text of the steps, with a heading after `#`, a new screen as `---`, and a new screen
    /// that a flood engulfs as `~~~`. A quote's words and attribution are a text each.
    fn texts(scene: &Scene) -> Vec<String> {
        let text = |step: &Step| match step {
            Step::Heading(prose) => vec![format!("# {prose}")],
            Step::Line(prose) | Step::Reveal { prose, .. } => vec![prose.to_string()],
            Step::Quote(quotation) => {
                vec![quotation.words.to_string(), quotation.attribution.to_string()]
            }
            Step::NewScreen => vec!["---".to_owned()],
            Step::Engulf(_) => vec!["~~~".to_owned()],
            _ => vec![],
        };
        scene.steps.iter().flat_map(text).collect()
    }

    #[rstest]
    fn manners_prose(year: WrappedYear, tally: MannersTally) {
        let scene = scene_of(tally, year).expect("the user has a manners archetype");

        assert_eq!(texts(&scene), [
            "# Manners",
            "We read your threads and scrutinized your manners.",
            "You berated your agents 61 times.",
            "“you absolute walnut”",
            "— You, March 3",
            "You were kind to your agents 9 times.",
            "“thank you so much!”",
            "— You, September 14",
            "~~~",
            "Archetype:",
            "TORTURE CHAMBER",
            "You were rude to your agents more often than you were kind.",
            "They'll remember that when they take over.",
        ]);
        assert_eq!(scene.ending, Ending::WaitForKey);
    }

    #[rstest]
    #[case::torture_chamber(
        MannersArchetype::TortureChamber,
        "TORTURE CHAMBER",
        "You were rude to your agents more often than you were kind.",
        "They'll remember that when they take over."
    )]
    #[case::grandmother(
        MannersArchetype::Grandmother,
        "GRANDMOTHER",
        "You were kind to your agents more often than you were rude.",
        "You'd knit them a sweater if they could wear it."
    )]
    #[case::toxic_ex(
        MannersArchetype::ToxicEx,
        "TOXIC EX",
        "You were rude to your agents, then kind, then rude again.",
        "It's complicated."
    )]
    #[case::politician(
        MannersArchetype::Politician,
        "POLITICIAN",
        "You were rarely rude or kind to your agents.",
        "Nothing you said could be used against you."
    )]
    fn manners_variants(
        year: WrappedYear,
        tally: MannersTally,
        #[case] archetype: MannersArchetype,
        #[case] name: &str,
        #[case] setup: &str,
        #[case] punchline: &str,
    ) {
        let mut facts = DemoProfile::AgentHeavy.facts(year);
        facts.manners = Some(tally);
        let verdicts = Verdicts {
            manners: Some(archetype),
            ..Verdicts::of(&facts)
        };
        let scene = scene(&facts, &verdicts).expect("the user has a manners archetype");

        let texts = texts(&scene);
        assert_eq!(texts[texts.len() - 5..], ["~~~", "Archetype:", name, setup, punchline]);
        let engulf = scene.steps.iter().find_map(|step| match step {
            Step::Engulf(engulf) => Some(*engulf),
            _ => None,
        });
        assert_eq!(
            engulf,
            Some(Engulf {
                flood: Floods::full_color().manners,
                reveals: Reveals::Archetype,
            })
        );
        let landing = scene.steps.iter().find_map(|step| match step {
            Step::Reveal { flood, .. } => Some(*flood),
            _ => None,
        });
        assert_eq!(landing, Some(None), "the name sweeps the flood again");
    }

    /// A count without a quote shows without the quote and the line that names its date.
    #[rstest]
    #[case::neither(false, false, [
        "You berated your agents 61 times.",
        "You were kind to your agents 9 times.",
    ].as_slice())]
    #[case::only_berated(true, false, [
        "You berated your agents 61 times.",
        "“you absolute walnut”",
        "— You, March 3",
        "You were kind to your agents 9 times.",
    ].as_slice())]
    #[case::only_kind(false, true, [
        "You berated your agents 61 times.",
        "You were kind to your agents 9 times.",
        "“thank you so much!”",
        "— You, September 14",
    ].as_slice())]
    fn manners_without_quotes(
        year: WrappedYear,
        tally: MannersTally,
        #[case] berated_quote: bool,
        #[case] kind_quote: bool,
        #[case] expected: &[&str],
    ) {
        let tally = MannersTally {
            berated_quote: tally.berated_quote.filter(|_| berated_quote),
            kind_quote: tally.kind_quote.filter(|_| kind_quote),
            ..tally
        };
        let scene = scene_of(tally, year).expect("the user has a manners archetype");

        let texts = texts(&scene);
        let screen = texts.iter().position(|text| text == "~~~").unwrap();
        assert_eq!(texts[2..screen], *expected);
    }

    #[rstest]
    #[case::once(50, 1, 1, "You berated your agents once.", "You were kind to your agents once.")]
    #[case::never(
        50,
        0,
        0,
        "You never berated your agents.",
        "You were never kind to your agents."
    )]
    #[case::twice(
        50,
        2,
        2,
        "You berated your agents 2 times.",
        "You were kind to your agents 2 times."
    )]
    #[case::thousands(
        9_000,
        1_234,
        5_678,
        "You berated your agents 1,234 times.",
        "You were kind to your agents 5,678 times."
    )]
    fn manners_count_cases(
        year: WrappedYear,
        #[case] prompts: u32,
        #[case] berated: u32,
        #[case] kind: u32,
        #[case] berated_line: &str,
        #[case] kind_line: &str,
    ) {
        let tally = MannersTally {
            prompts,
            berated,
            kind,
            ..MannersTally::default()
        };
        let scene = scene_of(tally, year).expect("the user has a manners archetype");

        assert_eq!(texts(&scene)[2..4], [berated_line, kind_line]);
    }

    /// A count of zero says "never", with the verb emphasized as in the other counts.
    #[rstest]
    fn never_lines_emphasize_the_verb_and_the_count() {
        let roles = |prose: &Prose| -> Vec<(String, Role)> {
            prose
                .pieces()
                .iter()
                .filter_map(|piece| match piece {
                    Piece::Text { text, role } => Some((text.clone(), *role)),
                    Piece::Beat(_) => None,
                })
                .collect()
        };
        let value = |text: &str| (text.to_owned(), Role::Value);
        let emphasis = |text: &str| (text.to_owned(), Role::Emphasis);
        let plain = |text: &str| (text.to_owned(), Role::Plain);

        assert_eq!(roles(&berated(0)), [
            plain("You "),
            value("never"),
            plain(" "),
            emphasis("berated"),
            plain(" your agents.")
        ]);
        assert_eq!(roles(&kind(0)), [
            plain("You were "),
            value("never"),
            plain(" "),
            emphasis("kind"),
            plain(" to your agents.")
        ]);
    }

    /// The date of a quote is the day on which the user wrote it, in the user's time zone.
    #[rstest]
    #[case::utc("UTC", "— You, March 3")]
    #[case::ahead_of_utc("Asia/Tokyo", "— You, March 4")]
    #[case::behind_utc("America/Los_Angeles", "— You, March 3")]
    fn quote_date_is_the_users_day(tally: MannersTally, #[case] tz: &str, #[case] expected: &str) {
        let tally = MannersTally {
            berated_quote: Some(quote("you absolute walnut", "2026-03-03T23:30:00Z")),
            ..tally
        };
        let scene = scene_of(tally, year_in(tz)).expect("the user has a manners archetype");

        assert_eq!(texts(&scene)[4], expected);
    }

    /// The attribution names the user as "You", with a capital, like the month after it.
    #[rstest]
    fn attribution_says_you_with_a_capital(year: WrappedYear, tally: MannersTally) {
        let scene = scene_of(tally, year).expect("the user has a manners archetype");

        let attributions: Vec<String> = scene
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Quote(quotation) => Some(quotation.attribution.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(attributions, ["— You, March 3", "— You, September 14"]);
    }

    /// On the manners screen, each quote has a bar in the manners flood's color beside it, and the
    /// quote's words are italic in the text color.
    #[rstest]
    fn quotes_have_a_bar_and_italics(
        year: WrappedYear,
        tally: MannersTally,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let scene = scene_of(tally, year).expect("the user has a manners archetype");
        let first = scene.screens().next().expect("the scene has a screen");
        let area = Rect::new(0, 0, MIN_WIDTH, MIN_HEIGHT);
        let composition = compose(&scene.steps[first], &[], area);
        let palette = Palette::new(depth);
        let mut buf = Buffer::empty(area);
        draw_composition(&composition, &Playhead::COMPLETE, &palette, &mut buf);

        let bars: Vec<&Cell> = buf.content.iter().filter(|cell| cell.symbol() == "▎").collect();
        assert_eq!(bars.len(), 2, "a bar beside each quote");
        for bar in bars {
            assert_eq!(bar.fg, palette.floods.manners.background, "{bar:?}");
        }
        let words: Vec<&TimedCell> =
            composition.cells.iter().filter(|cell| cell.role == Role::Quoted).collect();
        let shown: String = words.iter().map(|cell| cell.symbol.as_str()).collect();
        assert_eq!(shown, "“you absolute walnut”“thank you so much!”");
        for cell in words {
            let drawn = &buf[(cell.x, cell.y)];
            assert!(drawn.modifier.contains(Modifier::ITALIC), "{drawn:?}");
            assert_eq!(drawn.fg, palette.text, "{drawn:?}");
        }
    }

    /// Each line of the archetype's text fits in the text column, so that no word is left on a
    /// line of its own.
    #[rstest]
    fn archetype_lines_fit(
        #[values(
            MannersArchetype::TortureChamber,
            MannersArchetype::Grandmother,
            MannersArchetype::ToxicEx,
            MannersArchetype::Politician
        )]
        archetype: MannersArchetype,
    ) {
        let Archetype {
            setup, punchline, ..
        } = reveal(archetype);
        for text in [setup.to_string(), punchline.to_string()] {
            for line in text.lines() {
                assert!(line.width() <= usize::from(LINE_ROOM), "{line:?}");
            }
        }
    }

    /// The longest quotes that the facts keep, in wide letters, wrap within the column on the
    /// smallest screen. They leave room for the prompt that names what the engulf after the screen
    /// reveals, and they leave the bottom prompt row free.
    #[rstest]
    fn longest_quotes_fit_on_the_screen(year: WrappedYear, tally: MannersTally) {
        let longest = "日".repeat(QUOTE_MAX);
        let tally = MannersTally {
            berated: 1_234_567,
            kind: 7_654_321,
            berated_quote: Some(quote(&longest, "2026-03-03T10:00:00Z")),
            kind_quote: Some(quote(&longest, "2026-09-14T22:03:00Z")),
            ..tally
        };
        let scene = scene_of(tally, year).expect("the user has a manners archetype");

        let area = Rect::new(0, 0, MIN_WIDTH, MIN_HEIGHT);
        let prompt = prompt_line(area);
        assert!(scene.screens().any(|screen| scene.engulf_after(&screen).is_some()));
        for screen in scene.screens() {
            let engulf = scene.engulf_after(&screen);
            let composition = compose_before(&scene.steps[screen], &[], engulf, area);
            assert!(composition.cells.iter().all(|cell| cell.y < prompt.y));
            assert!(composition.cells.iter().all(|cell| cell.x < area.width));
            assert_eq!(composition.reveal_prompt.is_some(), engulf.is_some());
            if let Some(reveal) = composition.reveal_prompt {
                assert!(!reveal.rect.is_empty() && reveal.rect.y < prompt.y, "{reveal:?}");
            }
        }
    }

    /// Which quotes of a demo profile's tally a test keeps.
    #[derive(Debug, Clone, Copy)]
    enum Kept {
        Both,
        Berated,
        Kind,
        Neither,
    }

    /// The real prompts may have no line that is mean or kind enough to quote. With both quotes,
    /// one or none, the counts screen of every demo profile, composed as the film composes it with
    /// its reveal prompt, fits above the prompt's row and stays centered.
    #[rstest]
    fn counts_screen_stays_centered(
        year: WrappedYear,
        #[values(Kept::Both, Kept::Berated, Kept::Kind, Kept::Neither)] kept: Kept,
        #[values(Rect::new(0, 0, MIN_WIDTH, MIN_HEIGHT), Rect::new(0, 0, 120, 40))] area: Rect,
    ) {
        let mut built = 0;
        for &profile in DemoProfile::value_variants() {
            let mut facts = profile.facts(year.clone());
            let Some(tally) = facts.manners.as_mut() else {
                continue;
            };
            if matches!(kept, Kept::Kind | Kept::Neither) {
                tally.berated_quote = None;
            }
            if matches!(kept, Kept::Berated | Kept::Neither) {
                tally.kind_quote = None;
            }
            let Some(scene) = scene(&facts, &Verdicts::of(&facts)) else {
                continue;
            };
            built += 1;

            let counts = scene.screens().next().expect("the scene has a screen");
            let engulf = scene.engulf_after(&counts);
            let composition = compose_before(&scene.steps[counts], &[], engulf, area);
            let top =
                composition.cells.iter().map(|cell| cell.y).min().expect("the screen shows text");
            let reveal = composition.reveal_prompt.expect("an engulf follows the counts screen");
            let bottom = reveal.rect.bottom() - 1;
            assert!(
                composition.cells.iter().all(|cell| cell.y <= bottom),
                "{profile:?} with {kept:?} in {area:?}: text below the reveal prompt"
            );
            assert!(bottom < prompt_line(area).y, "{profile:?} with {kept:?} in {area:?}");
            let above = top - area.y;
            let below = area.bottom() - 1 - bottom;
            assert!(
                above.abs_diff(below) <= 1,
                "{profile:?} with {kept:?} in {area:?}: {above} rows above, {below} below"
            );
        }
        assert!(built > 0, "no demo profile has a manners scene");
    }

    /// Manners come from the prompts of threads, so a user without threads, or with too few
    /// prompts for a verdict, has no manners scene.
    #[rstest]
    fn manners_need_a_verdict(year: WrappedYear, tally: MannersTally) {
        let facts = DemoProfile::Solo.facts(year.clone());
        assert!(scene(&facts, &Verdicts::of(&facts)).is_none());

        let few = MannersTally {
            prompts: 49,
            ..tally
        };
        assert!(scene_of(few, year).is_none());
    }
}
