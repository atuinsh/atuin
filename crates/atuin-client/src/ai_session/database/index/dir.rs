//! The directory that holds the search indexes of a database.

use std::path::{Path, PathBuf};
use std::{fs, io};

use atuin_common::panic::OnThreadPanicAbort;
use atuin_common::path::AbsPathBuf;
use derive_more::{AsRef, Deref};
use tracing::warn;
use uuid::Uuid;

use super::Commit;

/// The directory that holds the search indexes of a database.
#[derive(Clone, Debug, PartialEq, Eq, AsRef, Deref)]
#[as_ref(Path)]
#[deref(forward)]
pub struct IndexDir(PathBuf);

impl IndexDir {
    /// The directory for the database at `path`.
    ///
    /// SQLite follows a link to a database, so the directory is beside the file that the link leads
    /// to.
    pub fn of(path: &Path) -> Self {
        let database = AbsPathBuf::canonicalize(path).map_or_else(|_| path.to_owned(), Into::into);
        Self(database.with_added_extension("search"))
    }

    /// Delete every index except the one that belongs to `keep`.
    pub(super) fn retire(&self, keep: Option<&Commit>) {
        for err in self.delete_indexes(keep) {
            warn!(?err, "could not retire a thread search index");
        }
    }

    /// Delete every index if a panic on this thread aborts the process while the guard is held.
    ///
    /// Tantivy panics on some damage, and a build that aborts can't catch that. Each search would
    /// then end its process until the daemon next checks the index. Without an index, searches
    /// read the database, and the daemon builds a new one. If one of Tantivy's own threads panics in
    /// the daemon, the daemon finds the damage when it next starts and checks the files.
    pub fn retire_on_abort(&self) -> OnThreadPanicAbort {
        let dir = self.clone();
        OnThreadPanicAbort::new(Box::new(move || {
            // The thread that panicked may hold a lock that logging needs.
            let _ = dir.delete_indexes(None);
        }))
    }

    /// Delete every index except the one that belongs to `keep`, and return what went wrong.
    fn delete_indexes(&self, keep: Option<&Commit>) -> Vec<io::Error> {
        let keep = keep.map(|commit| commit.path(self));
        let Ok(entries) = self.read_dir() else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_prefix("index-"))
                    .is_some_and(|id| Uuid::parse_str(id).is_ok())
            })
            .map(|entry| entry.path())
            .filter(|path| Some(path) != keep.as_ref())
            .filter_map(|path| fs::remove_dir_all(path).err())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::none(false)]
    #[case::one(true)]
    fn retiring_deletes_all_indexes_but_the_kept_one(#[case] keeps: bool) {
        let home = tempfile::tempdir().unwrap();
        let dir = IndexDir::of(&home.path().join("threads.db"));
        let [current, old] = [(); 2].map(|()| Commit {
            directory: Uuid::now_v7(),
            generation: 1,
            through: 1,
            reindexing: false,
        });
        let other = dir.join("index-other");
        for path in [&current.path(&dir), &old.path(&dir), &other] {
            fs::create_dir_all(path).unwrap();
        }

        dir.retire(keeps.then_some(&current));

        assert_eq!(current.path(&dir).exists(), keeps);
        assert!(!old.path(&dir).exists());
        assert!(other.exists(), "only indexes are deleted");
    }
}
