//! The reveal of an archetype, which ends several scenes.

use std::fmt::Display;
use std::iter;

use atuin_common::string::Uppercase;

use crate::command::client::wrapped::player::prose::{Prose, prose};
use crate::command::client::wrapped::player::script::{Engulf, Flood, Reveals, Step};

/// An archetype as a scene reveals it: its name on a flood, and then what it says about the
/// viewer, as a setup and a punchline.
///
/// The name can be any value that a reveal names, such as a terminal age.
pub struct Archetype<Name = &'static str> {
    pub name: Name,
    pub flood: Flood,
    pub setup: Prose,
    pub punchline: Prose,
}

/// The name of an archetype and the flood that comes with the archetype, which the summary card
/// shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Badge {
    pub name: &'static str,
    pub flood: Flood,
}

/// The words around the name in the reveal of one kind.
struct Wording {
    /// The line above the name, if the name lands on a line of its own.
    label: Option<Prose>,
    /// The words that type before the name, on the name's line.
    lead: Option<Prose>,
    /// The words that land after the name.
    end: &'static str,
}

impl Wording {
    /// The wording of `reveals`, which ends the words before the name with a beat.
    fn of(reveals: Reveals) -> Self {
        match reveals {
            Reveals::Archetype => Self::label(prose!("Archetype:|")),
            Reveals::SleepSchedule => Self::label(prose!("Your sleep schedule:|")),
            Reveals::TerminalAge => Self {
                label: None,
                lead: Some(prose!("Your terminal age is |")),
                end: ".",
            },
        }
    }

    /// A label on a line of its own, above the name.
    const fn label(label: Prose) -> Self {
        Self {
            label: Some(label),
            lead: None,
            end: "",
        }
    }

    /// The steps that type the words and land `name` among them.
    fn steps(self, name: impl Display) -> impl Iterator<Item = Step> {
        let reveal = Step::Reveal {
            lead: self.lead,
            prose: prose!("**{revealed}**{end}", revealed = name, end = self.end),
            flood: None,
        };
        self.label.map(Step::Line).into_iter().chain(iter::once(reveal))
    }
}

impl<Name: Display> Archetype<Name> {
    /// The steps that reveal the archetype on a screen of its own, with its name in capitals.
    ///
    /// The screen before the archetype's ends on the prompt that names the reveal. The
    /// archetype's flood then engulfs that screen, and the archetype's screen starts on the bare
    /// flood. The reveal is of the [`Reveals::Archetype`] kind.
    pub fn steps(self) -> impl Iterator<Item = Step> {
        self.steps_revealing(Reveals::Archetype)
    }

    /// The steps of [`Archetype::steps`], with the prompt and the words around the name set by
    /// `reveals`.
    pub fn steps_revealing(self, reveals: Reveals) -> impl Iterator<Item = Step> {
        let story = [Step::Blank, Step::Line(self.setup), Step::Blank, Step::Line(self.punchline)];
        reveal_name(self.name, self.flood, reveals).chain(story)
    }
}

/// The steps that engulf the screen in `flood` and then land `name` in capitals on a screen of its
/// own.
///
/// `reveals` sets the prompt and the words around the name.
pub fn reveal_name(
    name: impl Display,
    flood: Flood,
    reveals: Reveals,
) -> impl Iterator<Item = Step> {
    let engulf = Step::Engulf(Engulf { flood, reveals });
    iter::once(engulf).chain(Wording::of(reveals).steps(Uppercase(name)))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use ratatui::layout::Rect;
    use rstest::{fixture, rstest};

    use super::super::{age, failures, manners, sleep, totals};
    use super::Archetype;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::facts::Facts;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::draw::{
        PROMPT_CHOOSE, PROMPT_REVEAL_AGE, PROMPT_REVEAL_ARCHETYPE, PROMPT_REVEAL_SLEEP,
    };
    use crate::command::client::wrapped::player::palette::Floods;
    use crate::command::client::wrapped::player::playback::{Input, Player, Shine, Transition};
    use crate::command::client::wrapped::player::prose::{Beat, Piece, prose};
    use crate::command::client::wrapped::player::script::{Ending, Engulf, Reveals, Scene, Step};
    use crate::command::client::wrapped::verdict::Verdicts;

    /// A function that makes a scene from the facts.
    type Build = fn(&Facts, &Verdicts) -> Option<Scene>;

    /// Longer than any screen of the demo takes to play.
    const LONG: Duration = Duration::from_secs(60);

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// The stats before each archetype end on the prompt that names the reveal, with or without
    /// agent history. The prompt shines, and Space then engulfs the stats in the archetype's
    /// flood.
    #[rstest]
    #[case::totals(DemoProfile::Typical, totals::scene, PROMPT_REVEAL_ARCHETYPE)]
    #[case::totals_without_agents(DemoProfile::Solo, totals::scene, PROMPT_REVEAL_ARCHETYPE)]
    #[case::failures(DemoProfile::Typical, failures::scene, PROMPT_REVEAL_ARCHETYPE)]
    #[case::failures_against_a_frontier_model(
        DemoProfile::Solo,
        failures::scene,
        PROMPT_REVEAL_ARCHETYPE
    )]
    #[case::sleep(DemoProfile::AgentHeavy, sleep::scene, PROMPT_REVEAL_SLEEP)]
    #[case::sleep_without_agents(DemoProfile::Solo, sleep::scene, PROMPT_REVEAL_SLEEP)]
    #[case::manners(DemoProfile::AgentHeavy, manners::scene, PROMPT_REVEAL_ARCHETYPE)]
    #[case::terminal_age(DemoProfile::Typical, age::scene, PROMPT_REVEAL_AGE)]
    fn stats_before_an_archetype_name_the_reveal(
        year: WrappedYear,
        #[case] profile: DemoProfile,
        #[case] build: Build,
        #[case] named: &str,
    ) {
        let facts = profile.facts(year);
        let scene = build(&facts, &Verdicts::of(&facts)).expect("the profile has the scene");
        let before = Scene {
            name: "before",
            steps: vec![Step::Line(prose!("Before"))],
            ending: Ending::WaitForKey,
        };
        let mut player = Player::new(vec![before, scene], Rect::new(0, 0, 80, 24));
        player.tick(LONG);
        player.input(Input::Next);
        player.tick(LONG);
        if player.view().prompt.map(|prompt| prompt.text) == Some(PROMPT_CHOOSE) {
            player.input(Input::Confirm);
            player.tick(LONG);
            if player.view().prompt.map(|prompt| prompt.text) != Some(named) {
                // An answered guess that moves on by itself names the reveal only when the viewer
                // comes back to it.
                player.input(Input::Left);
                player.tick(LONG);
            }
        }
        assert_eq!(player.view().prompt.map(|prompt| prompt.text), Some(named));
        assert_eq!(player.view().prompt.map(|prompt| prompt.shine), Some(Shine::Sweeps));

        player.input(Input::Next);
        let transition = player.view().leaving.map(|leaving| leaving.transition);
        assert!(matches!(transition, Some(Transition::Engulf(_))), "{transition:?}");
    }

    /// Each kind of reveal names itself in the words before the name, which end on a short beat,
    /// and on the prompt before the engulf.
    #[rstest]
    #[case::archetype(Reveals::Archetype, &["Archetype:", "NIGHT OWL"], PROMPT_REVEAL_ARCHETYPE)]
    #[case::sleep_schedule(
        Reveals::SleepSchedule,
        &["Your sleep schedule:", "NIGHT OWL"],
        PROMPT_REVEAL_SLEEP
    )]
    #[case::terminal_age(Reveals::TerminalAge, &["Your terminal age is NIGHT OWL."], PROMPT_REVEAL_AGE)]
    fn each_kind_of_reveal_names_itself(
        #[case] reveals: Reveals,
        #[case] lines: &[&str],
        #[case] prompt: &str,
    ) {
        let archetype = Archetype {
            name: "Night Owl",
            flood: Floods::full_color().sleep,
            setup: prose!("You work late."),
            punchline: prose!("Go to bed."),
        };
        let steps: Vec<Step> = archetype.steps_revealing(reveals).collect();
        let [
            Step::Engulf(Engulf {
                reveals: engulfing, ..
            }),
            named @ ..,
            Step::Blank,
            Step::Line(_),
            Step::Blank,
            Step::Line(_),
        ] = steps.as_slice()
        else {
            panic!("the reveal starts with an engulf and ends with its story: {steps:#?}");
        };
        assert_eq!(*engulfing, reveals);
        let named_lines: Vec<String> = named.iter().map(line_text).collect();
        assert_eq!(named_lines, lines);
        let before_name = match named {
            [
                ..,
                Step::Reveal {
                    lead: Some(lead), ..
                },
            ] => lead,
            [.., Step::Line(label), Step::Reveal { lead: None, .. }] => label,
            _ => panic!("the name lands after the words before it: {named:#?}"),
        };
        let beat = Some(&Piece::Beat(Beat::Short));
        assert_eq!(before_name.pieces().last(), beat, "a short beat comes before the name");

        let mut stats = Scene {
            name: "stats",
            steps: vec![Step::Line(prose!("Stats"))],
            ending: Ending::WaitForKey,
        };
        stats.steps.extend(steps);
        let mut player = Player::new(vec![stats], Rect::new(0, 0, 80, 24));
        player.tick(LONG);
        assert_eq!(player.view().prompt.map(|shown| shown.text), Some(prompt));
    }

    /// The text of a line that a step shows, with a reveal's lead before the reveal.
    fn line_text(step: &Step) -> String {
        match step {
            Step::Line(prose) => prose.to_string(),
            Step::Reveal { lead, prose, .. } => {
                lead.iter().chain([prose]).map(ToString::to_string).collect()
            }
            other => panic!("{other:#?} doesn't show a line"),
        }
    }
}
