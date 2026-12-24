//! Per-session state file for [`super::recent_activity`].

use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use atuin_common::fs::private;
use atuin_common::path::PathBufExt as _;

/// How long before the last summary an item can start and still be missing from it, in ms.
///
/// An item starts when its window becomes active. Capture stores the item only after the first
/// read of the window. The first read waits up to 5 s for the window to settle. Each summary asks
/// again for this stretch before the last summary, and leaves out the items that the last summary
/// showed.
pub(super) const STORE_DELAY_MS: i64 = 10_000;

/// What a session's state file remembers of the session's last summary.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct State {
    /// When the daemon answered for the last summary.
    pub(super) at_ms: i64,
    /// The items that the last summaries recorded and that started within [`STORE_DELAY_MS`] of
    /// [`Self::at_ms`].
    pub(super) shown: Vec<Shown>,
}

/// One item recorded in [`State::shown`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Shown {
    pub(super) at_ms: i64,
    pub(super) key: String,
}

/// Borrowed reference to an item being written into the state file.
#[derive(Debug, Clone, Copy)]
pub(super) struct RecordedItem<'a> {
    pub(super) at_ms: i64,
    pub(super) key: &'a str,
}

impl State {
    /// The earliest start of an item that the next summary can show.
    pub(super) fn earliest_new_ms(&self) -> i64 {
        self.at_ms.saturating_sub(STORE_DELAY_MS)
    }

    /// Whether a summary can show an item with `(at_ms, key)`: whether it started late enough and
    /// was not already recorded.
    pub(super) fn is_new(&self, at_ms: i64, key: &str) -> bool {
        at_ms >= self.earliest_new_ms()
            && !self.shown.iter().any(|shown| shown.at_ms == at_ms && shown.key == key)
    }

    /// Reads the state that `text` holds: the time of the last summary on the first line, then one
    /// line `<started ms> <key>` per item recorded.
    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let at_ms = lines.next()?.trim().parse().ok()?;
        let shown = lines
            .map(|line| {
                let (at_ms, key) = line.split_once(' ')?;
                Some(Shown {
                    at_ms: at_ms.parse().ok()?,
                    key: key.to_owned(),
                })
            })
            .collect::<Option<_>>()?;
        Some(Self { at_ms, shown })
    }
}

/// Returns the file that keeps what the last summary in `session` recorded.
///
/// Returns `None` when `session` does not contain any safe filename character, because such
/// sessions would share one file.
pub(super) fn state_path(session: &str) -> Option<PathBuf> {
    const PREFIX: &str = "atuin-prompt-context-";
    let mut name = String::with_capacity(PREFIX.len() + session.len());
    name.push_str(PREFIX);
    name.extend(session.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')));
    (name.len() > PREFIX.len()).then(|| std::env::temp_dir().joined(name))
}

/// Reads the state that the file `state` holds, if it exists and parses cleanly.
pub(super) fn read_state(state: &Path) -> Option<State> {
    let mut text = String::new();
    private::open_options().read(true).open(state).ok()?.read_to_string(&mut text).ok()?;
    State::parse(&text)
}

/// Writes `at_ms` and the recent items within [`STORE_DELAY_MS`] into `state`.
///
/// Preserves items from `earlier` and adds items from `recorded` whose `at_ms` is within
/// [`STORE_DELAY_MS`] of `at_ms`, so that the next summary does not repeat them.
pub(super) fn write_state<'a>(
    state: &Path,
    at_ms: i64,
    earlier: Option<&State>,
    recorded: impl IntoIterator<Item = RecordedItem<'a>>,
) -> io::Result<()> {
    let from_ms = at_ms.saturating_sub(STORE_DELAY_MS);
    let mut text = Vec::with_capacity(256);
    writeln!(text, "{at_ms}")?;
    for shown in earlier.iter().flat_map(|earlier| &earlier.shown) {
        if shown.at_ms >= from_ms {
            writeln!(text, "{} {}", shown.at_ms, shown.key)?;
        }
    }
    for item in recorded {
        if item.at_ms >= from_ms {
            writeln!(text, "{} {}", item.at_ms, item.key)?;
        }
    }
    private::open_options().write(true).create(true).truncate(true).open(state)?.write_all(&text)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::plain("4b3c9f6e-2a1d-4e8b", "atuin-prompt-context-4b3c9f6e-2a1d-4e8b")]
    #[case::path_like("../a/b_c", "atuin-prompt-context-ab_c")]
    fn the_state_file_keeps_only_safe_characters(#[case] session: &str, #[case] name: &str) {
        assert_eq!(state_path(session), Some(std::env::temp_dir().joined(name)));
    }

    /// Sessions without safe filename characters would share one file, so they don't get a state
    /// file.
    #[rstest]
    #[case::slashes("///")]
    #[case::empty("")]
    fn a_session_without_safe_characters_has_no_state_file(#[case] session: &str) {
        assert_eq!(state_path(session), None);
    }

    proptest! {
        #[rstest]
        fn write_state_and_parse_round_trip(
            at_ms in STORE_DELAY_MS..1_000_000_000_000i64,
            earlier_offsets in prop::collection::vec((0i64..=STORE_DELAY_MS * 2, "[a-zA-Z0-9_-]{1,24}"), 0..6),
            new_offsets in prop::collection::vec((0i64..=STORE_DELAY_MS * 2, "[a-zA-Z0-9_-]{1,24}"), 0..6),
        ) {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("state");
            let earlier = State {
                at_ms: at_ms - 1,
                shown: earlier_offsets
                    .iter()
                    .map(|(offset, key)| Shown {
                        at_ms: at_ms - offset,
                        key: key.clone(),
                    })
                    .collect(),
            };
            let recorded: Vec<Shown> = new_offsets
                .iter()
                .map(|(offset, key)| Shown {
                    at_ms: at_ms - offset,
                    key: key.clone(),
                })
                .collect();

            write_state(
                &path,
                at_ms,
                Some(&earlier),
                recorded.iter().map(|s| RecordedItem { at_ms: s.at_ms, key: &s.key }),
            )
            .unwrap();

            let parsed = read_state(&path).unwrap();
            let cutoff = at_ms.saturating_sub(STORE_DELAY_MS);
            let expected_shown: Vec<Shown> = earlier
                .shown
                .into_iter()
                .chain(recorded)
                .filter(|shown| shown.at_ms >= cutoff)
                .collect();
            prop_assert_eq!(parsed, State { at_ms, shown: expected_shown });
        }
    }
}
