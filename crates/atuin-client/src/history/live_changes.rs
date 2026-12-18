//! Changes to live history that an index over live history needs to apply. See
//! [`LiveHistoryChanges`].

use std::collections::HashSet;

use super::HistoryId;

/// Changes to live history, collected for an index that keeps a copy of live history.
///
/// Collecting stops once the changes are too many to apply in place. The index should then be
/// rebuilt from live history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveHistoryChanges {
    /// Changes that are few enough to apply in place.
    Listed {
        /// The ids of rows that were inserted into live history. Some of these rows may have been
        /// removed again since.
        created: Vec<HistoryId>,
        /// The commands of rows that were removed or replaced. Each of these commands should be
        /// read again from live history.
        changed_commands: HashSet<String>,
    },
    /// More than [`Self::MAX_CREATED`] created rows or [`Self::MAX_CHANGED_COMMANDS`] changed
    /// commands.
    TooMany,
}

impl Default for LiveHistoryChanges {
    fn default() -> Self {
        Self::Listed {
            created: Vec::new(),
            changed_commands: HashSet::new(),
        }
    }
}

impl LiveHistoryChanges {
    /// The most created rows that are listed.
    pub const MAX_CREATED: usize = 20_000;

    /// The most changed commands that are listed. Each changed command costs the index one query.
    pub const MAX_CHANGED_COMMANDS: usize = 500;

    /// Lists the commands of `commands` as changed.
    #[must_use]
    pub fn from_changed_commands(commands: impl IntoIterator<Item = String>) -> Self {
        let mut changes = Self::default();
        for command in commands {
            changes.record_changed_command(command);
        }
        changes
    }

    /// Returns whether live history is unchanged.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Listed {
                created,
                changed_commands,
            } => created.is_empty() && changed_commands.is_empty(),
            Self::TooMany => false,
        }
    }

    /// Records that the row with `id` was inserted into live history.
    pub fn record_created(&mut self, id: HistoryId) {
        if let Self::Listed { created, .. } = self {
            created.push(id);
            if created.len() > Self::MAX_CREATED {
                *self = Self::TooMany;
            }
        }
    }

    /// Records that a row of `command` was removed from live history or replaced.
    pub fn record_changed_command(&mut self, command: String) {
        if let Self::Listed {
            changed_commands, ..
        } = self
        {
            changed_commands.insert(command);
            if changed_commands.len() > Self::MAX_CHANGED_COMMANDS {
                *self = Self::TooMany;
            }
        }
    }

    /// Adds the changes of `other` to these changes.
    pub fn extend(&mut self, other: Self) {
        match other {
            Self::Listed {
                created,
                changed_commands,
            } => {
                for id in created {
                    self.record_created(id);
                }
                for command in changed_commands {
                    self.record_changed_command(command);
                }
            }
            Self::TooMany => *self = Self::TooMany,
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::{HistoryId, LiveHistoryChanges};

    fn id(n: u128) -> HistoryId {
        HistoryId::new(uuid::Uuid::from_u128(n))
    }

    #[rstest]
    #[case::created_at_the_limit(LiveHistoryChanges::MAX_CREATED, 0, false)]
    #[case::created_over_the_limit(LiveHistoryChanges::MAX_CREATED + 1, 0, true)]
    #[case::commands_at_the_limit(0, LiveHistoryChanges::MAX_CHANGED_COMMANDS, false)]
    #[case::commands_over_the_limit(0, LiveHistoryChanges::MAX_CHANGED_COMMANDS + 1, true)]
    fn listing_stops_past_the_limits(
        #[case] created: usize,
        #[case] commands: usize,
        #[case] too_many: bool,
        #[values(false, true)] split: bool,
    ) {
        let mut first = LiveHistoryChanges::default();
        let mut second = LiveHistoryChanges::default();
        for n in 0..created {
            let half = if split && n % 2 == 1 {
                &mut second
            } else {
                &mut first
            };
            half.record_created(id(u128::try_from(n).unwrap()));
        }
        for n in 0..commands {
            let half = if split && n % 2 == 1 {
                &mut second
            } else {
                &mut first
            };
            half.record_changed_command(format!("echo {n}"));
        }
        first.extend(second);

        assert_eq!(first == LiveHistoryChanges::TooMany, too_many);
    }

    #[rstest]
    fn repeated_commands_count_once() {
        let changes = LiveHistoryChanges::from_changed_commands(std::iter::repeat_n(
            "echo same".to_owned(),
            LiveHistoryChanges::MAX_CHANGED_COMMANDS + 1,
        ));
        assert_eq!(changes, LiveHistoryChanges::Listed {
            created: Vec::new(),
            changed_commands: ["echo same".to_owned()].into(),
        });
        assert!(!changes.is_empty());
        assert!(LiveHistoryChanges::default().is_empty());
        assert!(!LiveHistoryChanges::TooMany.is_empty());
    }
}
