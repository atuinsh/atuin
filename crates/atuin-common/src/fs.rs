pub mod lock;
pub mod private;
#[cfg(feature = "fs-watcher")]
pub mod tree_watcher;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Whether this process can write to the file at `path`. The file is left unchanged.
#[must_use]
pub fn can_write(path: &Path) -> bool {
    std::fs::OpenOptions::new().write(true).open(path).is_ok()
}

/// A path that is removed when this type is dropped.
pub struct RemoveOnDropPath<P: AsRef<Path> = PathBuf>(
    /// The path to the file.
    pub P,
);

impl<P: AsRef<Path>> Drop for RemoveOnDropPath<P> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// Not using `derive_more` as it causes Clippy to emit an incorrect "this trait bound is already
// specified in the where clause" warning.
impl<P: AsRef<Path>> AsRef<Path> for RemoveOnDropPath<P> {
    fn as_ref(&self) -> &Path {
        self
    }
}

// Not using `derive_more` for this as it would require adding a `P: Deref<Target = Path>` bound to
// the struct.
impl<P: AsRef<Path>> std::ops::Deref for RemoveOnDropPath<P> {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

/// Write `contents` to a new file at `path`, atomically and never over an existing file: the data
/// goes to a temporary file beside it first, which is then moved into place only if nothing is
/// there (`renameat2(RENAME_NOREPLACE)` or a hard link on unix, `MoveFileExW` without
/// `MOVEFILE_REPLACE_EXISTING` on Windows; see [`tempfile::NamedTempFile::persist_noclobber`]),
/// so a reader (or a watcher) only ever sees the whole file, and a file that appears at `path`
/// meanwhile is left alone. Fails with [`std::io::ErrorKind::AlreadyExists`] when `path` exists.
///
/// Where the filesystem can do neither, `path` is created with `O_EXCL` and written in place:
/// still never over another file, though a reader may then see it before it is whole.
///
/// The temporary file's name starts with `.` and ends in `.tmp`, so a watcher filtering on the
/// final file's extension never picks it up.
///
/// On Unix, the new file is readable by its owner alone.
pub fn write_new(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    write_new_as(path, contents, NewFileMode::Private)
}

/// [`write_new`], giving the new file the permissions that a shell or an editor would give it.
///
/// On Unix, the permissions are `0o666 & !umask`, where `umask` is the umask that the process
/// started with. Atuin changes its own umask, so a file that it creates gets the user's usual
/// permissions this way.
pub fn write_new_with_umask(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    write_new_as(path, contents, NewFileMode::Umask)
}

/// The permissions of a file that [`write_new_as`] creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewFileMode {
    Private,
    Umask,
}

/// The process's original umask bits when `Umask::install` has recorded them.
#[cfg(unix)]
fn original_umask() -> Option<u32> {
    #[cfg(feature = "os")]
    {
        crate::os::umask::Umask::original().map(crate::os::umask::Umask::bits)
    }
    #[cfg(not(feature = "os"))]
    {
        None
    }
}

fn write_new_as(path: &Path, contents: &[u8], mode: NewFileMode) -> std::io::Result<()> {
    #[cfg(unix)]
    let umask = original_umask();
    #[cfg(not(unix))]
    let umask = None;
    write_new_as_with_umask(path, contents, mode, umask)
}

fn write_new_as_with_umask(
    path: &Path,
    contents: &[u8],
    mode: NewFileMode,
    original_umask: Option<u32>,
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind, Write as _};

    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(Error::new(ErrorKind::InvalidInput, "not a file path"));
    };
    if path.exists() {
        return Err(ErrorKind::AlreadyExists.into());
    }
    let mut prefix = std::ffi::OsString::from(".");
    prefix.push(name);
    prefix.push(".");
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix).suffix(".tmp");
    #[cfg(unix)]
    let explicit_mode = match mode {
        NewFileMode::Private => None,
        NewFileMode::Umask => match original_umask {
            Some(umask) => Some(0o666 & !umask),
            None => {
                use std::os::unix::fs::PermissionsExt as _;

                // The kernel applies the process's current umask to the mode of a new file.
                builder.permissions(std::fs::Permissions::from_mode(0o666));
                None
            }
        },
    };
    let mut tmp = builder.tempfile_in(dir)?;
    tmp.write_all(contents)?;
    #[cfg(unix)]
    if let Some(target) = explicit_mode {
        use std::os::unix::fs::PermissionsExt as _;

        tmp.as_file().set_permissions(std::fs::Permissions::from_mode(target))?;
    }
    tmp.as_file().sync_all()?;
    persist_new(tmp, path, contents, mode, original_umask)
}

/// Creates `dir` and its missing parents with the permissions `mode`, regardless of the process's
/// umask, and returns the directories that it created, outermost first.
///
/// A directory that appears meanwhile counts as one that existed.
#[cfg(unix)]
pub fn create_dir_all_with_mode(dir: &Path, mode: u32) -> std::io::Result<Vec<PathBuf>> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};

    // The missing directories are known only innermost first, and have to be created outermost
    // first.
    let missing: Vec<&Path> =
        dir.ancestors().take_while(|dir| !dir.as_os_str().is_empty() && !dir.exists()).collect();
    let mut created = Vec::with_capacity(missing.len());
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(mode);
    for dir in missing.into_iter().rev() {
        match builder.create(dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => continue,
            Err(err) => return Err(err),
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))?;
        created.push(dir.to_path_buf());
    }
    Ok(created)
}

/// The path that `path` leads to through the symbolic links at its end, as the path of a link
/// names it. A link to a file that doesn't exist yet leads to that file's path.
///
/// The directories along the way stay as `path` and the links name them.
pub fn follow_links(mut path: PathBuf) -> std::io::Result<PathBuf> {
    use std::io::ErrorKind;

    /// As many links as Linux follows before it gives up with `ELOOP`.
    const MAX_LINKS: usize = 40;

    for _ in 0..=MAX_LINKS {
        let link = match std::fs::read_link(&path) {
            Ok(link) => link,
            // `InvalidInput` means that `path` is not a link.
            Err(err) if matches!(err.kind(), ErrorKind::InvalidInput | ErrorKind::NotFound) => {
                return Ok(path);
            }
            Err(err) => return Err(err),
        };
        // A relative link is relative to the link's directory, and an absolute one replaces the
        // whole path.
        path.pop();
        path.push(link);
    }
    Err(std::io::Error::other("too many symbolic links lead on"))
}

/// Why [`replace`] failed, and whether the file was replaced all the same.
#[derive(Debug, thiserror::Error)]
pub enum ReplaceError {
    /// Nothing was replaced: the file at the path is as it was (and no temporary file is left).
    /// [`std::io::ErrorKind::Interrupted`] when the file changed since it was read.
    #[error(transparent)]
    NotReplaced(std::io::Error),
    /// The new file was moved into place, but its directory could not be synced after: the file
    /// holds the new content, though a crash before the directory reaches the disk could still
    /// bring back the old one.
    #[error("the file was replaced, but syncing its directory failed: {0}")]
    Unsynced(std::io::Error),
}

impl ReplaceError {
    /// Whether the file holds the new content: the replace happened.
    #[must_use]
    pub const fn replaced(&self) -> bool {
        matches!(self, Self::Unsynced(_))
    }
}

/// Replace the file at `path` with `contents`, atomically: the data goes to a temporary file in the
/// same directory (named as [`write_new`] names it, so no watcher takes it for the file), is
/// synced, and is then renamed over `path` (`rename(2)`; `MoveFileExW` with
/// `MOVEFILE_REPLACE_EXISTING` on Windows), so a reader sees the old file or the new one, never
/// half of either. The directory is synced after, on unix, so the rename survives a crash.
///
/// `still` is handed what is at `path` just before the rename, read after the temporary file is
/// written: the replace goes ahead only when it says the file is still the one the caller read,
/// else fails with [`std::io::ErrorKind::Interrupted`] and leaves `path` alone. It narrows, but
/// can't close, the window for a writer appending meanwhile; callers check that no writer has the
/// file open first.
///
/// The error says whether the file was replaced ([`ReplaceError::replaced`]): only a failure to
/// sync the directory comes after the rename, and leaves the new file in place.
///
/// The file keeps its path, not its inode: a reader that holds it open goes on reading the old
/// content, and one following it by path finds it replaced (`atuin_common::io`'s readers read
/// it again from its start).
pub fn replace(
    path: &Path,
    contents: &[u8],
    still: impl FnOnce(&[u8]) -> bool,
) -> Result<(), ReplaceError> {
    replace_syncing(path, contents, still, sync_dir)
}

/// Syncs the entries of directory `dir` to disk so that renames and creations survive a crash.
///
/// Does nothing on platforms that cannot open a directory as a file.
///
/// # Errors
///
/// Fails when `dir` cannot be opened or synced.
pub fn sync_dir(dir: &Path) -> std::io::Result<()> {
    if cfg!(unix) {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Syncs every regular file and subdirectory under `dir`, and `dir` itself.
///
/// Symbolic links are not followed.
///
/// # Errors
///
/// Fails when a directory cannot be read, or when a file or directory cannot be opened or synced.
pub fn sync_tree(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            sync_tree(&entry.path())?;
        } else if file_type.is_file() && cfg!(unix) {
            // TODO(windows): `FlushFileBuffers` rejects read-only handles on Windows.
            std::fs::File::open(entry.path())?.sync_all()?;
        }
    }
    sync_dir(dir)
}

/// Whether `a` and `b` name the same file, after following symbolic links.
///
/// On Unix, two hard links to one file also name the same file. A path that can't be inspected,
/// such as one that doesn't exist, names the same file only as an identical path.
#[must_use]
pub fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;

        matches!(
            (std::fs::metadata(a), std::fs::metadata(b)),
            (Ok(meta_a), Ok(meta_b)) if meta_a.dev() == meta_b.dev() && meta_a.ino() == meta_b.ino()
        )
    }
    #[cfg(not(unix))]
    {
        use crate::path::AbsPathBuf;

        matches!(
            (AbsPathBuf::canonicalize(a), AbsPathBuf::canonicalize(b)),
            (Ok(canon_a), Ok(canon_b)) if canon_a == canon_b
        )
    }
}

/// The paths directly inside `dir` whose extension is `extension`, in no particular order.
///
/// Yields nothing when `dir` can't be read.
pub fn files_with_extension<E: AsRef<OsStr>>(
    dir: &Path,
    extension: E,
) -> impl Iterator<Item = PathBuf> + use<E> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(move |path| path.extension() == Some(extension.as_ref()))
}

/// [`replace`], syncing the directory with `sync`.
pub(crate) fn replace_syncing(
    path: &Path,
    contents: &[u8],
    still: impl FnOnce(&[u8]) -> bool,
    sync: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), ReplaceError> {
    use std::io::{Error, ErrorKind, Write as _};

    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(ReplaceError::NotReplaced(Error::new(
            ErrorKind::InvalidInput,
            "not a file path",
        )));
    };
    let written = (|| {
        let mut prefix = std::ffi::OsString::from(".");
        prefix.push(name);
        prefix.push(".");
        let mut tmp = tempfile::Builder::new().prefix(&prefix).suffix(".tmp").tempfile_in(dir)?;
        tmp.write_all(contents)?;
        // The file's permissions, not the temporary file's private ones.
        let permissions = std::fs::metadata(path)?.permissions();
        tmp.as_file().set_permissions(permissions)?;
        tmp.as_file().sync_all()?;
        if !still(&std::fs::read(path)?) {
            return Err(Error::new(ErrorKind::Interrupted, "the file changed since it was read"));
        }
        // A failed rename leaves the file as it was, and removes the temporary file.
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(())
    })();
    written.map_err(ReplaceError::NotReplaced)?;
    sync(dir).map_err(ReplaceError::Unsynced)
}

/// Move `tmp`, holding `contents`, to `path` if nothing is there; see [`write_new`].
fn persist_new(
    tmp: tempfile::NamedTempFile,
    path: &Path,
    contents: &[u8],
    mode: NewFileMode,
    original_umask: Option<u32>,
) -> std::io::Result<()> {
    use std::io::ErrorKind;

    match tmp.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists || path.exists() => {
            Err(ErrorKind::AlreadyExists.into())
        }
        // Neither a no-replace rename nor a hard link here (the temporary file is removed as
        // `e` drops).
        Err(_) => copy_new(path, contents, mode, original_umask),
    }
}

/// Create `path`, which must not exist, and write `contents` to it; a file left half-written is
/// removed again.
fn copy_new(
    path: &Path,
    contents: &[u8],
    mode: NewFileMode,
    original_umask: Option<u32>,
) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    let explicit_mode = {
        use std::os::unix::fs::OpenOptionsExt as _;

        match mode {
            NewFileMode::Private => {
                options.mode(0o600);
                None
            }
            NewFileMode::Umask => match original_umask {
                Some(umask) => {
                    let target = 0o666 & !umask;
                    options.mode(target);
                    Some(target)
                }
                None => {
                    options.mode(0o666);
                    None
                }
            },
        }
    };
    #[cfg(not(unix))]
    let _ = (mode, original_umask);

    let mut file = options.open(path)?;
    let written = (|| {
        file.write_all(contents)?;
        file.sync_all()?;
        #[cfg(unix)]
        if let Some(target) = explicit_mode {
            use std::os::unix::fs::PermissionsExt as _;

            file.set_permissions(std::fs::Permissions::from_mode(target))?;
        }
        Ok(())
    })();
    if written.is_err() {
        drop(file);
        let _ = std::fs::remove_file(path);
    }
    written
}

/// The newest modification time of any file under `root`. Symlinks are not followed, and entries
/// that can't be read are skipped. Returns `None` when there are no files.
#[must_use]
pub fn newest_modified(root: PathBuf) -> Option<SystemTime> {
    newest_modified_where(root, |_| true)
}

/// The newest modification time of the files under `root` that `keep` accepts. Symlinks are not
/// followed, and entries that can't be read are skipped. Returns `None` when no file is accepted.
#[must_use]
pub fn newest_modified_where(
    root: PathBuf,
    mut keep: impl FnMut(&std::fs::DirEntry) -> bool,
) -> Option<SystemTime> {
    let mut newest = None;
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file() && keep(&entry) {
                let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
                newest = newest.max(modified);
            }
        }
    }
    newest
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rstest::rstest;

    use super::*;
    use crate::path::PathBufExt as _;

    #[rstest]
    fn files_with_extension_finds_only_that_extension() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.conf", "b.conf", "c.sh", "conf", "d.conf.bak"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }

        let mut found: Vec<_> = files_with_extension(dir.path(), "conf")
            .take(8)
            .map(|path| path.file_name().unwrap().to_owned())
            .collect();
        found.sort();

        assert_eq!(found, ["a.conf", "b.conf"]);
        assert_eq!(files_with_extension(&dir.path().join("missing"), "conf").count(), 0);
    }

    /// Every missing directory gets the mode, also one that the umask would narrow, and a
    /// directory that existed keeps its own.
    #[cfg(unix)]
    #[rstest]
    fn create_dir_all_with_mode_sets_the_mode_of_each_created_directory() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::tempdir().unwrap();
        let existing = root.path().join("existing");
        std::fs::create_dir(&existing).unwrap();
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = existing.join("a/b");

        let created = create_dir_all_with_mode(&dir, 0o777).unwrap();

        assert_eq!(created, [existing.join("a"), dir.clone()]);
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&existing), 0o700);
        assert_eq!(mode(&existing.join("a")), 0o777);
        assert_eq!(mode(&dir), 0o777);
        assert!(create_dir_all_with_mode(&dir, 0o777).unwrap().is_empty());
    }

    /// A replace moves a new file into place (a new inode, so readers following the path see it
    /// replaced) without leaving a temporary file; a replace whose file changed since it was read
    /// leaves the file alone.
    #[rstest]
    #[case::unchanged(true)]
    #[case::changed(false)]
    fn replace_moves_a_whole_new_file_into_place_only_if_unchanged(#[case] unchanged: bool) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        std::fs::write(&path, b"one\ntwo\n").unwrap();
        #[cfg(unix)]
        let before = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&path).unwrap());

        let replaced = replace(&path, b"three\n", |current| {
            assert_eq!(current, b"one\ntwo\n");
            unchanged
        });
        if unchanged {
            replaced.unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"three\n");
            #[cfg(unix)]
            assert_ne!(
                std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&path).unwrap()),
                before
            );
        } else {
            let Err(ReplaceError::NotReplaced(e)) = replaced else {
                panic!("not replaced: {replaced:?}");
            };
            assert_eq!(e.kind(), std::io::ErrorKind::Interrupted);
            assert_eq!(std::fs::read(&path).unwrap(), b"one\ntwo\n");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temporary file left");
        // Nothing to replace.
        let gone = dir.path().join("gone.jsonl");
        assert!(matches!(replace(&gone, b"x", |_| true), Err(ReplaceError::NotReplaced(_))));
        assert!(!gone.exists());
    }

    /// A directory that can't be synced once the new file is in place fails the replace as one
    /// that happened: the file holds the new content, which the caller must not take for the old.
    #[rstest]
    fn a_replace_whose_directory_fails_to_sync_says_it_replaced_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        std::fs::write(&path, b"one\n").unwrap();
        let failed =
            replace_syncing(&path, b"two\n", |_| true, |_| Err(std::io::Error::other("injected")))
                .unwrap_err();
        assert!(matches!(failed, ReplaceError::Unsynced(_)), "{failed:?}");
        assert!(failed.replaced());
        assert_eq!(std::fs::read(&path).unwrap(), b"two\n");
        // Failing before the rename, it did not.
        let failed = replace_syncing(&path, b"three\n", |_| false, |_| Ok(())).unwrap_err();
        assert!(!failed.replaced());
        assert_eq!(std::fs::read(&path).unwrap(), b"two\n");
    }

    #[rstest]
    fn write_new_writes_a_new_file_and_never_replaces_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        write_new(&path, b"one").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"one");

        let err = write_new(&path, b"two").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
        // No temporary file is left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// A file that appears at the path after the check, while the temporary file is written, is
    /// never replaced, however the temporary file is moved into place.
    #[rstest]
    fn a_file_that_appears_meanwhile_is_never_replaced() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        let mut tmp = tempfile::Builder::new().prefix(".a.").tempfile_in(dir.path()).unwrap();
        tmp.write_all(b"mine").unwrap();
        std::fs::write(&path, b"theirs").unwrap();

        let err = persist_new(tmp, &path, b"mine", NewFileMode::Private, None).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

        let err = copy_new(&path, b"mine", NewFileMode::Private, None).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");

        let other = dir.path().join("b.jsonl");
        copy_new(&other, b"mine", NewFileMode::Private, None).unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"mine");
    }

    #[cfg(unix)]
    #[rstest]
    #[case::private(NewFileMode::Private, Some(0o022), 0o600)]
    #[case::umask_000(NewFileMode::Umask, Some(0o000), 0o666)]
    #[case::umask_022(NewFileMode::Umask, Some(0o022), 0o644)]
    #[case::umask_027(NewFileMode::Umask, Some(0o027), 0o640)]
    fn write_new_and_copy_new_honor_mode_and_original_umask(
        #[case] file_mode: NewFileMode,
        #[case] recorded_umask: Option<u32>,
        #[case] expected: u32,
    ) {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let via_temp = dir.path().join("via-temp");
        let via_copy = dir.path().join("via-copy");

        write_new_as_with_umask(&via_temp, b"one", file_mode, recorded_umask).unwrap();
        copy_new(&via_copy, b"one", file_mode, recorded_umask).unwrap();

        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&via_temp), expected);
        assert_eq!(mode(&via_copy), expected);
    }

    #[rstest]
    fn sync_dir_and_sync_tree_succeed_on_nested_directories() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("sub");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(dir.path().join("root.txt"), b"a").unwrap();
        std::fs::write(nested.joined("leaf.txt"), b"b").unwrap();

        sync_dir(dir.path()).unwrap();
        sync_tree(dir.path()).unwrap();
    }

    #[rstest]
    fn same_file_compares_files_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();

        assert!(same_file(&a, &a));
        assert!(!same_file(&a, &b));
        assert!(same_file(&dir.path().join("missing"), &dir.path().join("missing")));
        assert!(!same_file(&dir.path().join("missing-a"), &dir.path().join("missing-b")));

        #[cfg(unix)]
        {
            let symlink = dir.path().join("sym");
            let hardlink = dir.path().join("hard");
            std::os::unix::fs::symlink(&a, &symlink).unwrap();
            std::fs::hard_link(&a, &hardlink).unwrap();
            assert!(same_file(&a, &symlink));
            assert!(same_file(&a, &hardlink));
            assert!(!same_file(&b, &symlink));
        }
    }

    /// A new file gets the permissions that the umask leaves, unlike the private file of
    /// [`write_new`].
    #[cfg(target_os = "linux")]
    #[rstest]
    fn write_new_with_umask_gives_the_umasks_permissions() {
        use std::os::unix::fs::PermissionsExt as _;

        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let umask = status
            .lines()
            .find_map(|line| line.strip_prefix("Umask:"))
            .map(|umask| u32::from_str_radix(umask.trim(), 8).unwrap())
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (shared, private) = (dir.path().join("shared"), dir.path().join("private"));

        write_new_with_umask(&shared, b"one").unwrap();
        write_new(&private, b"one").unwrap();

        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&shared), 0o666 & !umask);
        assert_eq!(mode(&private), 0o600);
    }

    /// Links lead to their file, also when the file doesn't exist yet, and relative links are
    /// relative to their directory.
    #[cfg(unix)]
    #[rstest]
    #[case::a_file("file", "file")]
    #[case::a_missing_file("missing", "missing")]
    #[case::an_absolute_link("absolute", "dir/target")]
    #[case::a_relative_link("relative", "dir/target")]
    #[case::two_links("twice", "dir/target")]
    fn follow_links_finds_the_file(#[case] start: &str, #[case] expected: &str) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("dir")).unwrap();
        std::fs::write(root.join("file"), "").unwrap();
        std::os::unix::fs::symlink(root.join("dir/target"), root.join("absolute")).unwrap();
        std::os::unix::fs::symlink("dir/target", root.join("relative")).unwrap();
        std::os::unix::fs::symlink("../relative", root.join("dir/up")).unwrap();
        std::os::unix::fs::symlink("dir/up", root.join("twice")).unwrap();

        let followed = follow_links(root.join(start)).unwrap();

        assert_eq!(
            crate::path::AbsPathBuf::canonicalize(followed.parent().unwrap()).unwrap(),
            crate::path::AbsPathBuf::canonicalize(root.join(expected).parent().unwrap()).unwrap()
        );
        assert_eq!(followed.file_name(), Path::new(expected).file_name());
    }

    #[cfg(unix)]
    #[rstest]
    fn follow_links_stops_at_a_loop() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("b", dir.path().join("a")).unwrap();
        std::os::unix::fs::symlink("a", dir.path().join("b")).unwrap();

        assert!(follow_links(dir.path().join("a")).is_err());
    }

    #[rstest]
    fn newest_modified_finds_the_newest_file_in_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old.jsonl"), dir.path().join("a/b/new.jsonl"));
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        std::fs::write(&old, "").unwrap();
        std::fs::write(&new, "").unwrap();
        let (then, later) = (
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_000),
            SystemTime::UNIX_EPOCH + Duration::from_secs(2_000),
        );
        std::fs::File::options().write(true).open(&old).unwrap().set_modified(then).unwrap();
        std::fs::File::options().write(true).open(&new).unwrap().set_modified(later).unwrap();

        assert_eq!(newest_modified(dir.path().to_path_buf()), Some(later));
    }

    #[rstest]
    #[case::missing(false)]
    #[case::empty(true)]
    fn newest_modified_is_none_without_files(#[case] exists: bool) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sessions");
        if exists {
            std::fs::create_dir_all(root.join("project")).unwrap();
        }
        assert_eq!(newest_modified(root), None);
    }
}
