//! Choices and their answers (W/player/script.rs:135-141, W/player/playback/reel.rs:229-284).
//!
//! A screen's answers are the options picked at its choices, in the order the composer meets
//! the choices: each pick inlines its option's `then`, where the next choice may sit.

use std::slice;

use atuin_wrapped_film::wire::{ChoiceOption, Prose, Step};

/// Where the selection starts: the first option without an action, else the first, so a held
/// Enter can't set an action off.
pub(super) fn start(options: &[ChoiceOption]) -> usize {
    options.iter().position(|option| option.action.is_none()).unwrap_or(0)
}

/// The options of the first choice in `steps` that `picks` don't answer.
pub(super) fn unanswered<'s>(
    steps: &'s [Step],
    picks: &mut slice::Iter<'_, usize>,
) -> Option<&'s [ChoiceOption]> {
    for step in steps {
        let Step::Choice { options } = step else {
            continue;
        };
        let Some(option) = picks.next().and_then(|&pick| options.get(pick)) else {
            return Some(options);
        };
        if let Some(options) = unanswered(&option.then, picks) {
            return Some(options);
        }
    }
    None
}

/// The first game `picks` lead to in `steps`: its target and allowed time.
pub(super) fn game<'s>(
    steps: &'s [Step],
    picks: &mut slice::Iter<'_, usize>,
) -> Option<(&'s str, u32)> {
    for step in steps {
        match step {
            Step::Game { target, allowed_ms } => return Some((target, *allowed_ms)),
            Step::Choice { options } => {
                let option = options.get(*picks.next()?)?;
                if let Some(game) = game(&option.then, picks) {
                    return Some(game);
                }
            }
            _ => {}
        }
    }
    None
}

/// The option the last of `picks` picked.
fn last_picked<'s>(
    steps: &'s mut [Step],
    picks: &mut slice::Iter<'_, usize>,
) -> Option<&'s mut ChoiceOption> {
    for step in steps {
        let Step::Choice { options } = step else {
            continue;
        };
        let option = options.get_mut(*picks.next()?)?;
        if picks.as_slice().is_empty() {
            return Some(option);
        }
        if let Some(option) = last_picked(&mut option.then, picks) {
            return Some(option);
        }
    }
    None
}

/// Puts `report` a blank row below the last pick's choice, before its option's steps (her
/// `action_done`, W/player/playback/reel.rs:130-138).
pub(super) fn insert_report(steps: &mut [Step], picks: &[usize], report: Prose) {
    if let Some(option) = last_picked(steps, &mut picks.iter()) {
        option.then.splice(0..0, [Step::Blank, Step::Line { prose: report }]);
    }
}

/// Every pick of `picks` in `steps` with its option, in order.
pub(super) fn picked<'s>(steps: &'s [Step], picks: &[usize]) -> Vec<(usize, &'s ChoiceOption)> {
    let mut found = Vec::with_capacity(picks.len());
    walk_picks(steps, &mut picks.iter(), &mut found);
    found
}

fn walk_picks<'s>(
    steps: &'s [Step],
    picks: &mut slice::Iter<'_, usize>,
    found: &mut Vec<(usize, &'s ChoiceOption)>,
) {
    for step in steps {
        let Step::Choice { options } = step else {
            continue;
        };
        let Some((&pick, option)) = picks.next().and_then(|pick| Some((pick, options.get(*pick)?)))
        else {
            return;
        };
        found.push((pick, option));
        walk_picks(&option.then, picks, found);
    }
}
