//! The hash by which `store.db` looks up the entries of a command.

use xxhash_rust::xxh3::xxh3_64;

/// The 64-bit XXH3 hash of a command, which `history_entries.command_hash` holds.
///
/// `store.db` keeps the hash of every entry, so the hash function can't change without rehashing
/// every entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(transparent)]
pub struct CommandHash(i64);

impl CommandHash {
    /// The hash of `command`.
    #[must_use]
    pub fn of(command: &str) -> Self {
        Self(xxh3_64(command.as_bytes()).cast_signed())
    }
}

/// The hash of the empty command, which a blanked entry holds. SQL statements embed it as a literal.
macro_rules! blank_command_hash_sql {
    () => {
        "3244421341483603138"
    };
}
pub(crate) use blank_command_hash_sql;

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn the_blank_command_hash_is_the_hash_of_the_empty_command() {
        let literal: i64 = blank_command_hash_sql!().parse().unwrap();
        assert_eq!(CommandHash::of(""), CommandHash(literal));
    }

    /// The hash is part of the on-disk format, so it must stay the same in every build.
    ///
    /// The hash of the empty command is the one that the XXH3 specification gives. The hash of
    /// `ls -la` pins the value that existing stores hold.
    #[rstest]
    #[case::empty("", 0x2d06_8005_38d3_94c2)]
    #[case::command("ls -la", 0xe070_5b31_1d3d_0664)]
    fn the_hash_is_stable(#[case] command: &str, #[case] expected: u64) {
        assert_eq!(CommandHash::of(command), CommandHash(expected.cast_signed()));
    }
}
