//! The scene that leads into the highlights of the year.

use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::player::prose::prose;
use crate::command::client::wrapped::player::script::{Ending, Scene, Step};
use crate::command::client::wrapped::player::timing::AUTO_ADVANCE;
use crate::command::client::wrapped::verdict::Verdicts;

/// The scene that announces the highlights, or `None` for a year without any commands or threads.
pub fn scene(facts: &Facts, _verdicts: &Verdicts) -> Option<Scene> {
    let history = &facts.history;
    if history.user.commands == 0 && history.agent.commands == 0 && facts.threads.is_none() {
        return None;
    }
    Some(Scene {
        name: "highlights",
        steps: vec![
            Step::Line(prose!(
                "In **{year}**, you did a lot in the terminal.",
                year = facts.year.year,
            )),
            Step::Blank,
            Step::Line(prose!("||Here are the highlights.")),
        ],
        ending: Ending::AutoAdvance(AUTO_ADVANCE),
    })
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use rstest::{fixture, rstest};

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::period::WrappedYear;

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// The text of the scene's lines.
    fn lines(scene: &Scene) -> Vec<String> {
        let line = |step: &Step| match step {
            Step::Line(prose) => Some(prose.to_string()),
            _ => None,
        };
        scene.steps.iter().filter_map(line).collect()
    }

    #[rstest]
    fn highlights_advance_by_themselves(year: WrappedYear) {
        let facts = DemoProfile::Typical.facts(year);
        let scene = scene(&facts, &Verdicts::of(&facts)).expect("the year has commands");

        assert_eq!(lines(&scene), [
            "In 2026, you did a lot in the terminal.",
            "Here are the highlights.",
        ]);
        assert_eq!(scene.ending, Ending::AutoAdvance(AUTO_ADVANCE));
    }

    /// `Tie` has no threads, and `Typical` has some.
    #[rstest]
    #[case::nothing(DemoProfile::Tie, 0, 0, None)]
    #[case::user_commands(DemoProfile::Tie, 3, 0, Some(Ending::AutoAdvance(AUTO_ADVANCE)))]
    #[case::agent_commands(DemoProfile::Tie, 0, 3, Some(Ending::AutoAdvance(AUTO_ADVANCE)))]
    #[case::threads(DemoProfile::Typical, 0, 0, Some(Ending::AutoAdvance(AUTO_ADVANCE)))]
    fn highlights_need_activity(
        year: WrappedYear,
        #[case] profile: DemoProfile,
        #[case] user: u64,
        #[case] agent: u64,
        #[case] expected: Option<Ending>,
    ) {
        let mut facts = profile.facts(year);
        facts.history.user.commands = user;
        facts.history.agent.commands = agent;

        let scene = scene(&facts, &Verdicts::of(&facts));
        assert_eq!(scene.map(|scene| scene.ending), expected);
    }
}
