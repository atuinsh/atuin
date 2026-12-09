//! The outro, which says goodbye before the summary card.

use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::player::prose::prose;
use crate::command::client::wrapped::player::script::{Ending, Scene, Step};
use crate::command::client::wrapped::player::timing::AUTO_ADVANCE;
use crate::command::client::wrapped::verdict::Verdicts;

/// The scene that ends the year, and that moves on to the summary card by itself.
pub fn scene(facts: &Facts, _verdicts: &Verdicts) -> Scene {
    Scene {
        name: "outro",
        steps: vec![
            Step::Line(prose!("That's it for {year}.", year = facts.year.year)),
            Step::Blank,
            Step::Line(prose!("||We hope you enjoyed the trip down memory lane.")),
            Step::Blank,
            Step::Line(prose!("||See you next year.")),
        ],
        ending: Ending::AutoAdvance(AUTO_ADVANCE),
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use rstest::{fixture, rstest};

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::prose::{Piece, Role};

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

    /// The outro names the year of the film, types like any other line and moves on by itself.
    #[rstest]
    #[case::this_year(2026)]
    #[case::an_earlier_year(2024)]
    fn outro_says_goodbye_and_advances(#[case] covered: i32) {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        let facts = DemoProfile::Typical.facts(WrappedYear::resolve(Some(covered), &now).unwrap());
        let scene = scene(&facts, &Verdicts::of(&facts));

        assert_eq!(lines(&scene), [
            format!("That's it for {covered}."),
            "We hope you enjoyed the trip down memory lane.".to_owned(),
            "See you next year.".to_owned(),
        ]);
        assert_eq!(scene.ending, Ending::AutoAdvance(AUTO_ADVANCE));
    }

    /// The year reads as plain text, as it does in the totals scene.
    #[rstest]
    fn outro_year_is_plain(year: WrappedYear) {
        let facts = DemoProfile::Typical.facts(year);
        let scene = scene(&facts, &Verdicts::of(&facts));
        let Step::Line(first) = &scene.steps[0] else {
            panic!("the outro starts with a line: {:?}", scene.steps[0]);
        };
        for piece in first.pieces() {
            if let Piece::Text { role, .. } = piece {
                assert_eq!(*role, Role::Plain, "{first}");
            }
        }
    }

    /// Every profile gets the outro, with or without agents.
    #[rstest]
    fn every_profile_has_the_outro(year: WrappedYear) {
        use clap::ValueEnum as _;
        for &profile in DemoProfile::value_variants() {
            let facts = profile.facts(year.clone());
            let scene = scene(&facts, &Verdicts::of(&facts));
            assert_eq!(scene.name, "outro", "{profile:?}");
            assert!(!scene.steps.is_empty(), "{profile:?}");
        }
    }

    /// Every line fits on a row of the narrowest supported terminal, so that none wraps.
    #[rstest]
    fn outro_lines_fit_the_narrowest_terminal(year: WrappedYear) {
        use unicode_width::UnicodeWidthStr as _;

        use crate::command::client::wrapped::player::timing::MIN_WIDTH;

        let facts = DemoProfile::Typical.facts(year);
        for line in lines(&scene(&facts, &Verdicts::of(&facts))) {
            assert!(line.width() <= usize::from(MIN_WIDTH), "{line}");
        }
    }
}
