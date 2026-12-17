//! The certificate of Atuin's own that signs the helper on macOS, and the signed copy of the
//! helper that Atuin runs.
//!
//! macOS ties the Accessibility permission to the helper's code signature and to its path. A
//! copy of the helper at a fixed path, signed again with the same certificate after every
//! update, keeps the permission across updates.
//!
//! The certificate's key lives in a keychain of its own, and a password file next to the
//! keychain unlocks it, so Atuin signs without asking the user. Any program that runs as the
//! user can therefore sign itself as the helper and inherit the permission. Three measures
//! narrow that risk. The key cannot be exported. Only `codesign` may use the key without a
//! prompt. The hardened runtime keeps other code from loading into the signed helper.
//!
//! - [`certificate`]: the creation and the removal of the certificate, which `atuin setup` runs.
//! - [`copy`]: the signed copy of the helper, which the daemon keeps up to date.

mod certificate;
mod copy;

use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use atuin_common::fs::lock::{LockError, LockMode, LockOptions};
use atuin_common::fs::private;
use atuin_common::string::TrimExt as _;
use parking_lot::Mutex;
use tokio::process::Command;
use tracing::warn;

use self::certificate::Keychain;
use self::copy::{ShippedHash, TempFile};

const SECURITY: &str = "/usr/bin/security";
const CODESIGN: &str = "/usr/bin/codesign";

/// Holds the SHA-1 fingerprint of the certificate. Creation writes this file last, so it marks a
/// complete certificate.
const FINGERPRINT: &str = "signing.fingerprint";
/// Holds the stamp of the signed copy, which names what the copy was made from.
const STAMP: &str = "atuin-desktop-capture.stamp";
/// Holds the file name of the signed copy, which certificate creation picks for the user.
const NAME: &str = "signing.name";
/// The scratch directory of certificate creation.
const SCRATCH: &str = "signing.tmp";
/// The advisory lock file that serializes certificate management and helper signing.
const LOCK: &str = "signing.lock";

/// The length in ASCII hex digits of a SHA-1 certificate fingerprint.
const SHA1_HEX_LEN: usize = 40;

#[derive(Debug, thiserror::Error)]
pub enum SigningError {
    #[error("could not {action} {path}: {source}")]
    Io {
        action: IoAction,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not run {program}: {source}")]
    Spawn {
        program: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("`{program} {step}` failed: {message}")]
    Failed {
        program: &'static str,
        step: &'static str,
        message: String,
    },
    #[error("`security find-certificate` did not print a SHA-1 fingerprint")]
    NoFingerprint,
    #[error("{path} must hold one file name, but it holds {name:?}")]
    BadName {
        path: PathBuf,
        name: String,
    },
}

/// What a [`SigningError::Io`] failed to do with its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum IoAction {
    #[display("read")]
    Read,
    #[display("write")]
    Write,
    #[display("create")]
    Create,
    #[display("remove")]
    Remove,
    /// Replace the target file with a newly written file.
    #[display("replace")]
    Replace,
    /// Copy the shipped helper to the file.
    #[display("copy the helper to")]
    CopyTo,
    /// Acquire the signing lock file.
    #[display("lock")]
    Lock,
}

impl SigningError {
    fn io(action: IoAction, path: impl Into<PathBuf>) -> impl FnOnce(io::Error) -> Self {
        move |source| Self::Io {
            action,
            path: path.into(),
            source,
        }
    }
}

/// An exclusive advisory lock on [`LOCK`], released when dropped.
struct SigningLock {
    _file: std::fs::File,
}

/// A complete certificate: its SHA-1 fingerprint, and the path of the copy that it signs.
struct Certificate {
    fingerprint: String,
    copy: PathBuf,
}

/// The signing files in one directory: the certificate, and the signed copy of the helper.
#[derive(Debug, Clone)]
pub struct Signing {
    dir: PathBuf,
    /// The hash of the shipped helper that [`signed_copy`](Self::signed_copy) last read.
    shipped: Arc<Mutex<Option<ShippedHash>>>,
    /// Whether [`signed_copy`](Self::signed_copy) has removed the temporary files that ended processes
    /// left behind.
    swept: Arc<AtomicBool>,
}

impl Signing {
    #[must_use]
    pub fn in_dir(dir: PathBuf) -> Self {
        Self {
            dir,
            shipped: Arc::default(),
            swept: Arc::default(),
        }
    }

    /// The signing files inside Atuin's home on macOS.
    ///
    /// Returns `None` on non-macOS platforms because those platforms do not tie permissions to
    /// code signatures. Also returns `None` when the desktop-capture directory cannot be
    /// determined.
    #[must_use]
    pub fn for_platform() -> Option<Self> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        atuin_common::dirs::try_desktop_capture_dir().ok().map(Self::in_dir)
    }

    /// The keychain helper for this signing directory.
    fn keychain(&self) -> Keychain {
        Keychain::in_dir(&self.dir)
    }

    /// Where the signed copy of the helper lives.
    ///
    /// # Errors
    ///
    /// Fails when the name of the copy can't be read.
    pub async fn signed_helper(&self) -> Result<PathBuf, SigningError> {
        Ok(self.dir.join(self.helper_name().await?))
    }

    /// The file name of the signed copy, which System Settings shows in its list of the
    /// programs that may use the Accessibility API.
    ///
    /// # Errors
    ///
    /// Fails when the file that holds the name is absent, can't be read, or holds anything other
    /// than a single non-hidden file name.
    pub async fn helper_name(&self) -> Result<String, SigningError> {
        let path = self.dir.join(NAME);
        let mut name = tokio::fs::read_to_string(&path)
            .await
            .map_err(SigningError::io(IoAction::Read, &path))?;
        name.trim_in_place();
        let is_file_name = Path::new(&name).file_name().is_some_and(|file| file == name.as_str());
        if !is_file_name || name.starts_with('.') {
            return Err(SigningError::BadName { path, name });
        }
        Ok(name)
    }

    /// Whether a complete certificate exists.
    ///
    /// A certificate without the name of its copy is incomplete, so setup creates the certificate
    /// again.
    pub async fn has_certificate(&self) -> bool {
        self.certificate().await.is_ok_and(|certificate| certificate.is_some())
    }

    /// Reads the complete certificate, returning `None` when its fingerprint or the name of its
    /// copy is absent or malformed.
    async fn certificate(&self) -> Result<Option<Certificate>, SigningError> {
        let Some(fingerprint) = self.fingerprint().await? else {
            return Ok(None);
        };
        match self.signed_helper().await {
            Ok(copy) => Ok(Some(Certificate { fingerprint, copy })),
            Err(SigningError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                Ok(None)
            }
            Err(err @ SigningError::BadName { .. }) => {
                warn!(%err, "ignoring a signing certificate whose copy has a malformed name");
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// Reads the certificate's SHA-1 fingerprint, returning `None` when the file is absent,
    /// empty, or does not hold a valid 40-character hexadecimal SHA-1 fingerprint.
    async fn fingerprint(&self) -> Result<Option<String>, SigningError> {
        let path = self.dir.join(FINGERPRINT);
        match tokio::fs::read_to_string(&path).await {
            Ok(mut fingerprint) => {
                fingerprint.trim_in_place();
                if is_sha1_fingerprint(&fingerprint) {
                    Ok(Some(fingerprint))
                } else {
                    warn!(path = %path.display(), "ignoring a malformed signing fingerprint");
                    Ok(None)
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(SigningError::io(IoAction::Read, path)(err)),
        }
    }

    /// Writes `contents` atomically to `file_name` inside `self.dir` with mode `0600` on Unix.
    async fn write_atomic(
        &self,
        file_name: &str,
        contents: impl AsRef<[u8]>,
    ) -> Result<(), SigningError> {
        let temp = TempFile::new(&self.dir);
        let target = self.dir.join(file_name);
        if let Err(err) = private::write(temp.path(), contents).await {
            temp.remove().await;
            return Err(SigningError::io(IoAction::Write, target)(err));
        }
        if let Err(err) = tokio::fs::rename(temp.path(), &target).await {
            temp.remove().await;
            return Err(SigningError::io(IoAction::Replace, target)(err));
        }
        temp.disarm();
        Ok(())
    }

    /// Acquires the exclusive advisory lock for this signing directory, creating the lock file
    /// when it is absent.
    async fn lock(&self) -> Result<SigningLock, SigningError> {
        let options = LockOptions {
            create: true,
            mode: LockMode::Exclusive,
        };
        let lock = self.lock_with(options).await?;
        Ok(lock.expect("a lock that creates its file always finds the file"))
    }

    /// Acquires the exclusive advisory lock for this signing directory, returning `None` when
    /// the lock file is absent.
    ///
    /// [`remove`](Self::remove) unlinks the lock file last, so a caller that waited for the lock
    /// during a removal gets `None` and leaves the directory empty.
    async fn lock_existing(&self) -> Result<Option<SigningLock>, SigningError> {
        let options = LockOptions {
            create: false,
            mode: LockMode::Exclusive,
        };
        self.lock_with(options).await
    }

    /// Acquires the lock on a blocking thread so that waiting never stalls the async executor.
    async fn lock_with(&self, options: LockOptions) -> Result<Option<SigningLock>, SigningError> {
        let lock_path = self.dir.join(LOCK);
        tokio::task::spawn_blocking(move || acquire_lock(&lock_path, options))
            .await
            .expect("a signing lock task panicked")
    }

    /// Removes every file of signing: the certificate with its keychain, the signed copy of the
    /// helper, the lock file, and any leftovers of an interrupted creation or signing.
    ///
    /// The Accessibility permission belongs to the signed copy, so a copy that a later
    /// certificate signs needs a new grant.
    ///
    /// # Errors
    ///
    /// Fails when a file can't be removed or when the signing lock cannot be acquired.
    pub async fn remove(&self) -> Result<SigningFiles, SigningError> {
        if !tokio::fs::try_exists(&self.dir).await.unwrap_or(false) {
            return Ok(SigningFiles::Absent);
        }
        let _lock = self.lock().await?;
        let found = self.has_signing_files().await;
        // The certificate's files hold the name of the copy, so the name is read first.
        let copy = self.signed_helper().await;
        self.delete_certificate_unlocked().await?;
        let scratch = self.dir.join(SCRATCH);
        match tokio::fs::remove_dir_all(&scratch).await {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                return Err(SigningError::io(IoAction::Remove, scratch)(err));
            }
            _ => {}
        }
        if let Ok(copy) = copy {
            remove_file(copy).await?;
        }
        remove_file(self.dir.join(STAMP)).await?;
        TempFile::remove_all(&self.dir).await?;
        remove_file(self.dir.join(LOCK)).await?;
        Ok(if found {
            SigningFiles::Removed
        } else {
            SigningFiles::Absent
        })
    }

    /// Whether any file of signing other than [`LOCK`] exists.
    ///
    /// The lock file alone doesn't count, because a failed creation also leaves the lock file
    /// behind.
    async fn has_signing_files(&self) -> bool {
        let mut path = self.dir.clone();
        for name in [FINGERPRINT, NAME, SCRATCH, STAMP] {
            path.push(name);
            let exists = tokio::fs::try_exists(&path).await.unwrap_or(false);
            path.pop();
            if exists {
                return true;
            }
        }
        self.keychain().has_files().await || TempFile::any_in(&self.dir).await
    }
}

/// Acquires an advisory lock on `path`, retrying if another process unlinks and replaces the
/// lock file while this call waits.
///
/// Returns `None` when `options` doesn't create the lock file and the file is absent.
fn acquire_lock(path: &Path, options: LockOptions) -> Result<Option<SigningLock>, SigningError> {
    loop {
        let file = match options.open(path) {
            Ok(file) => file,
            Err(err) if err.is_not_found() => return Ok(None),
            Err(err) => return Err(map_lock_error(path, err)),
        };
        if is_same_open_file(&file, path) {
            return Ok(Some(SigningLock { _file: file }));
        }
    }
}

/// Whether `file` still refers to the file currently linked at `path`.
#[cfg(unix)]
fn is_same_open_file(file: &std::fs::File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let Ok(fd_meta) = file.metadata() else {
        return false;
    };
    let Ok(path_meta) = std::fs::metadata(path) else {
        return false;
    };
    fd_meta.dev() == path_meta.dev() && fd_meta.ino() == path_meta.ino()
}

/// On non-Unix platforms, advisory locks don't race with unlinking an open file.
#[cfg(not(unix))]
fn is_same_open_file(_file: &std::fs::File, _path: &Path) -> bool {
    true
}

fn map_lock_error(path: &Path, err: LockError) -> SigningError {
    match err {
        LockError::CreateDir(source) => SigningError::Io {
            action: IoAction::Create,
            path: path.parent().unwrap_or(path).to_owned(),
            source,
        },
        LockError::Open(source) | LockError::Lock(source) => SigningError::Io {
            action: IoAction::Lock,
            path: path.to_owned(),
            source,
        },
        LockError::WouldBlock => SigningError::Io {
            action: IoAction::Lock,
            path: path.to_owned(),
            source: io::Error::from(io::ErrorKind::WouldBlock),
        },
        LockError::Timeout => SigningError::Io {
            action: IoAction::Lock,
            path: path.to_owned(),
            source: io::Error::from(io::ErrorKind::TimedOut),
        },
    }
}

/// Whether `value` is a 40-character hexadecimal SHA-1 fingerprint.
fn is_sha1_fingerprint(value: &str) -> bool {
    value.len() == SHA1_HEX_LEN && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What [`Signing::remove`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigningFiles {
    Removed,
    /// There weren't any files to remove.
    Absent,
}

/// Removes the file at `path`, unless it is absent.
async fn remove_file(path: PathBuf) -> Result<(), SigningError> {
    match tokio::fs::remove_file(&path).await {
        Err(err) if err.kind() != io::ErrorKind::NotFound => {
            Err(SigningError::io(IoAction::Remove, path)(err))
        }
        _ => Ok(()),
    }
}

/// Runs `program` with the arguments that `configure` adds, and returns its output when it
/// succeeds.
///
/// Dropping the returned future kills the program.
async fn run(
    program: &'static str,
    step: &'static str,
    configure: impl FnOnce(&mut Command) -> &mut Command,
) -> Result<Output, SigningError> {
    let mut command = Command::new(program);
    configure(&mut command);
    let output = command
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|source| SigningError::Spawn { program, source })?;
    if output.status.success() {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = match stderr.trim() {
        "" => output.status.to_string(),
        stderr => stderr.to_owned(),
    };
    Err(SigningError::Failed {
        program,
        step,
        message,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use atuin_common::path::PathBufExt as _;
    use rstest::{fixture, rstest};

    use super::certificate::{KEYCHAIN, PASSWORD};
    use super::*;

    const TEST_FINGERPRINT: &str = "73C51BC4BE620CC33DEBD9BF506E79D4DEF22DBE";

    struct SigningDir {
        dir: tempfile::TempDir,
        signing: Signing,
    }

    #[fixture]
    fn signing_dir() -> SigningDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let signing = Signing::in_dir(dir.path().to_owned());
        SigningDir { dir, signing }
    }

    /// Removal takes every file of signing, the leftovers of an interrupted run included, and
    /// leaves the other files of the directory alone.
    #[rstest]
    #[tokio::test]
    async fn removal_leaves_only_the_files_of_others(signing_dir: SigningDir) {
        let root = signing_dir.dir.path();
        std::fs::write(root.join(NAME), "atuin-desktop-capture (alice)").expect("write");
        for name in [FINGERPRINT, PASSWORD, STAMP, LOCK, "stopped"] {
            std::fs::write(root.join(name), b"x").expect("write");
        }
        std::fs::write(signing_dir.signing.signed_helper().await.unwrap(), b"helper")
            .expect("write");
        std::fs::create_dir(root.join(SCRATCH)).expect("mkdir");
        std::fs::write(root.join(SCRATCH).joined("key.pem"), b"key").expect("write");
        // A killed signing leaves its temporary file behind.
        std::fs::write(root.join(".atuin-desktop-capture.99.0.tmp"), b"copy").expect("write");

        let first = signing_dir.signing.remove().await.expect("removal");
        let second = signing_dir.signing.remove().await.expect("removal");

        let left: Vec<_> = std::fs::read_dir(root)
            .expect("read_dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(left, ["stopped"]);
        assert_eq!((first, second), (SigningFiles::Removed, SigningFiles::Absent));
    }

    /// Removal succeeds and reports `Absent` when the signing directory does not exist yet.
    #[rstest]
    #[tokio::test]
    async fn removal_in_missing_directory_reports_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("does-not-exist");
        let signing = Signing::in_dir(missing.clone());

        let removed = signing.remove().await.expect("removal");

        assert_eq!(removed, SigningFiles::Absent);
        assert!(!missing.exists());
    }

    /// Removal reports any one file of signing as found, including a temporary file of a killed
    /// signing. A lock file alone, such as one that a failed creation leaves, counts as absent.
    #[rstest]
    #[case::fingerprint(FINGERPRINT, SigningFiles::Removed)]
    #[case::keychain(KEYCHAIN, SigningFiles::Removed)]
    #[case::password(PASSWORD, SigningFiles::Removed)]
    #[case::name(NAME, SigningFiles::Removed)]
    #[case::stamp(STAMP, SigningFiles::Removed)]
    #[case::temporary(".atuin-desktop-capture.99.0.tmp", SigningFiles::Removed)]
    #[case::lock(LOCK, SigningFiles::Absent)]
    #[tokio::test]
    async fn removal_finds_each_file_of_signing(
        signing_dir: SigningDir,
        #[case] name: &str,
        #[case] expected: SigningFiles,
    ) {
        std::fs::write(signing_dir.dir.path().join(name), b"x").expect("write");

        let removed = signing_dir.signing.remove().await.expect("removal");

        assert_eq!(removed, expected);
        assert_eq!(std::fs::read_dir(signing_dir.dir.path()).expect("read_dir").count(), 0);
    }

    /// `helper_name` requires `signing.name` to exist and hold exactly one non-hidden file name.
    #[rstest]
    #[case::absent(None, Err(()))]
    #[case::stored(Some("atuin-desktop-capture (alice)\n"), Ok("atuin-desktop-capture (alice)"))]
    #[case::dotted(Some("atuin-desktop-capture (j.doe)"), Ok("atuin-desktop-capture (j.doe)"))]
    #[case::path(Some("../atuin-desktop-capture"), Err(()))]
    #[case::hidden(Some(".atuin-desktop-capture"), Err(()))]
    #[case::empty(Some(""), Err(()))]
    #[tokio::test]
    async fn reads_the_name_of_the_signed_copy(
        signing_dir: SigningDir,
        #[case] stored: Option<&str>,
        #[case] expected: Result<&str, ()>,
    ) {
        if let Some(stored) = stored {
            std::fs::write(signing_dir.dir.path().join(NAME), stored).expect("write");
        }

        let name = signing_dir.signing.helper_name().await;

        assert_eq!(name.as_deref().map_err(|_| ()), expected);
    }

    /// Empty or malformed fingerprints are treated as absent so setup recovers cleanly.
    #[rstest]
    #[case::absent(None, None)]
    #[case::valid_upper(Some(format!("{TEST_FINGERPRINT}\n")), Some(TEST_FINGERPRINT.to_owned()))]
    #[case::valid_lower(
        Some(TEST_FINGERPRINT.to_ascii_lowercase()),
        Some(TEST_FINGERPRINT.to_ascii_lowercase())
    )]
    #[case::empty(Some(String::new()), None)]
    #[case::whitespace(Some("   \n".to_owned()), None)]
    #[case::too_short(Some("CERT\n".to_owned()), None)]
    #[case::too_long(Some(format!("{TEST_FINGERPRINT}0")), None)]
    #[case::non_hex(Some("73C51BC4BE620CC33DEBD9BF506E79D4DEF22DBG".to_owned()), None)]
    #[tokio::test]
    async fn validates_stored_fingerprint(
        signing_dir: SigningDir,
        #[case] stored: Option<String>,
        #[case] expected: Option<String>,
    ) {
        if let Some(stored) = stored {
            std::fs::write(signing_dir.dir.path().join(FINGERPRINT), stored).expect("write");
        }

        std::fs::write(signing_dir.dir.path().join(NAME), "atuin-desktop-capture").expect("write");

        let fingerprint = signing_dir.signing.fingerprint().await.expect("fingerprint");

        assert_eq!(fingerprint, expected);
        assert_eq!(signing_dir.signing.has_certificate().await, expected.is_some());
    }

    /// A fingerprint without a valid name of the copy is an incomplete certificate, which setup
    /// creates again.
    #[rstest]
    #[case::absent(None)]
    #[case::hidden(Some(".atuin-desktop-capture"))]
    #[case::path(Some("../atuin-desktop-capture"))]
    #[tokio::test]
    async fn a_certificate_without_a_valid_name_is_incomplete(
        signing_dir: SigningDir,
        #[case] name: Option<&str>,
    ) {
        let root = signing_dir.dir.path();
        std::fs::write(root.join(FINGERPRINT), TEST_FINGERPRINT).expect("write");
        if let Some(name) = name {
            std::fs::write(root.join(NAME), name).expect("write");
        }

        assert!(!signing_dir.signing.has_certificate().await);
    }

    /// Removal takes the copy under its stored name, together with the name and lock file.
    #[rstest]
    #[tokio::test]
    async fn removal_takes_the_named_copy(signing_dir: SigningDir) {
        let root = signing_dir.dir.path();
        std::fs::write(root.join(NAME), "atuin-desktop-capture (alice)").expect("write");
        std::fs::write(root.join("atuin-desktop-capture (alice)"), b"copy").expect("write");

        let removed = signing_dir.signing.remove().await.expect("removal");

        assert_eq!(removed, SigningFiles::Removed);
        assert_eq!(std::fs::read_dir(root).expect("read_dir").count(), 0);
    }

    /// Removal still cleans every signing file when `signing.name` is missing or invalid, and
    /// never touches files outside the signing directory.
    #[rstest]
    #[case::missing(None)]
    #[case::traversal(Some("../outside"))]
    #[case::hidden(Some(".hidden"))]
    #[case::empty(Some(""))]
    #[tokio::test]
    async fn removal_succeeds_with_missing_or_invalid_helper_name(#[case] stored: Option<&str>) {
        let parent = tempfile::tempdir().expect("tempdir");
        let outside = parent.path().join("outside");
        std::fs::write(&outside, b"keep").expect("write");
        let dir = parent.path().join("signing");
        std::fs::create_dir(&dir).expect("mkdir");
        let signing = Signing::in_dir(dir.clone());

        if let Some(stored) = stored {
            std::fs::write(dir.join(NAME), stored).expect("write");
        }
        for name in [FINGERPRINT, PASSWORD, STAMP, ".atuin-desktop-capture.99.0.tmp"] {
            std::fs::write(dir.join(name), b"x").expect("write");
        }
        std::fs::create_dir(dir.join(SCRATCH)).expect("mkdir");

        let removed = signing.remove().await.expect("removal");

        assert_eq!(removed, SigningFiles::Removed);
        assert_eq!(std::fs::read_dir(&dir).expect("read_dir").count(), 0);
        assert!(outside.exists(), "files outside the signing directory must stay intact");
    }

    /// Atomic writes replace the target file privately without leaving temporary files behind.
    #[rstest]
    #[tokio::test]
    async fn atomic_write_replaces_file_without_temp_leftovers(signing_dir: SigningDir) {
        let root = signing_dir.dir.path();
        signing_dir.signing.write_atomic(FINGERPRINT, "first").await.expect("first write");
        signing_dir.signing.write_atomic(FINGERPRINT, TEST_FINGERPRINT).await.expect("replace");

        assert_eq!(std::fs::read_to_string(root.join(FINGERPRINT)).unwrap(), TEST_FINGERPRINT);
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            let mode = std::fs::metadata(root.join(FINGERPRINT)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum LockCreation {
        Create,
        Existing,
    }

    /// Holding the advisory lock serializes concurrent signers. After `remove()` unlinks the lock
    /// file, a waiter that creates the lock file creates it again, and a waiter that needs an
    /// existing lock file gets `None`.
    #[rstest]
    #[tokio::test]
    async fn advisory_lock_serializes_concurrent_operations(
        signing_dir: SigningDir,
        #[values(LockCreation::Create, LockCreation::Existing)] creation: LockCreation,
    ) {
        let held = signing_dir.signing.lock().await.expect("initial lock");

        let signing = signing_dir.signing.clone();
        let waiter = tokio::spawn(async move {
            match creation {
                LockCreation::Create => signing.lock().await.map(Some),
                LockCreation::Existing => signing.lock_existing().await,
            }
        });

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished(), "second caller must wait while the lock is held");

        // Simulate `remove()` unlinking the lock file before releasing the lock.
        std::fs::remove_file(signing_dir.dir.path().join(LOCK)).expect("unlink lock");
        drop(held);

        let acquired = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("waiter should acquire after release")
            .expect("join")
            .expect("lock");
        let created = matches!(creation, LockCreation::Create);
        assert_eq!(acquired.is_some(), created);
        assert_eq!(signing_dir.dir.path().join(LOCK).exists(), created);
        drop(acquired);
    }
}
