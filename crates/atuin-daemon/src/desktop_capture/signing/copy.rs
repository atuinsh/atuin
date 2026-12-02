//! The signed copy of the helper, which the daemon signs again when the shipped helper or the
//! certificate changes.

use std::ffi::OsStr;
use std::fmt::{self, Write as _};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use tracing::{info, warn};

use super::super::HELPER_NAME;
use super::{CODESIGN, Certificate, IoAction, STAMP, Signing, SigningError, remove_file, run};

/// The identifier that the signature gives the helper.
const IDENTIFIER: &str = "sh.atuin.desktop-capture";

/// The end of the name of a [`TempFile`].
const TEMP_SUFFIX: &str = ".tmp";

/// The stack buffer size for single-pass copying and hashing of the helper binary.
const COPY_BUF_SIZE: usize = 16 * 1024;

/// The hash of the shipped helper, and the file's state when it was read.
#[derive(Debug, Clone)]
pub struct ShippedHash {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
    hash: blake3::Hash,
}

/// Whether the existing signed copy is already up to date.
enum CopyState {
    Current,
    NeedsSign,
}

impl Signing {
    /// Returns the helper to run in place of `shipped`.
    ///
    /// Without a certificate, that is `shipped` itself. With a certificate, it is the signed
    /// copy. The call first signs the copy again when `shipped` or the certificate has changed
    /// since the last signing.
    ///
    /// # Errors
    ///
    /// Fails when `shipped` cannot be read, or when signing fails.
    pub async fn helper<P>(&self, shipped: P) -> Result<PathBuf, SigningError>
    where
        P: AsRef<Path> + Into<PathBuf>,
    {
        let Some(certificate) = self.certificate().await? else {
            return Ok(shipped.into());
        };
        if !self.swept.swap(true, Ordering::Relaxed) {
            TempFile::remove_abandoned(&self.dir).await;
        }
        let mut shipped_hash = None;
        if let CopyState::Current =
            self.check_current_copy(shipped.as_ref(), &certificate, &mut shipped_hash).await?
        {
            return Ok(certificate.copy);
        }
        // A missing lock file means that a removal ran, which leaves the directory without a
        // certificate unless someone removed only the lock file.
        let _lock = match self.lock_existing().await? {
            Some(lock) => lock,
            None if self.certificate().await?.is_none() => return Ok(shipped.into()),
            None => self.lock().await?,
        };
        let Some(certificate) = self.certificate().await? else {
            return Ok(shipped.into());
        };
        if let CopyState::Current =
            self.check_current_copy(shipped.as_ref(), &certificate, &mut shipped_hash).await?
        {
            return Ok(certificate.copy);
        }
        let shipped = shipped.as_ref();
        let stamp = Stamp {
            source: self
                .sign_copy(shipped.to_owned(), &certificate.copy, &certificate.fingerprint)
                .await?,
            certificate: &certificate.fingerprint,
        };
        self.write_atomic(STAMP, stamp.to_string()).await?;
        info!(
            from = %shipped.display(),
            to = %certificate.copy.display(),
            "signed a new copy of the helper"
        );
        Ok(certificate.copy)
    }

    /// Checks whether the signed copy exists and matches `certificate` and `shipped`.
    ///
    /// Reads the copy's existence and stamp certificate before hashing `shipped`, so a missing
    /// copy or rotated certificate skips reading the shipped binary twice.
    async fn check_current_copy(
        &self,
        shipped: &Path,
        certificate: &Certificate,
        cached_hash: &mut Option<blake3::Hash>,
    ) -> Result<CopyState, SigningError> {
        if !tokio::fs::try_exists(&certificate.copy).await.unwrap_or(false) {
            return Ok(CopyState::NeedsSign);
        }
        let stamp_path = self.dir.join(STAMP);
        let Ok(stored) = tokio::fs::read_to_string(&stamp_path).await else {
            return Ok(CopyState::NeedsSign);
        };
        if !Stamp::has_certificate(&stored, &certificate.fingerprint) {
            return Ok(CopyState::NeedsSign);
        }
        let source = match *cached_hash {
            Some(hash) => hash,
            None => {
                let hash = self.hash_shipped(shipped).await?;
                *cached_hash = Some(hash);
                hash
            }
        };
        let stamp = Stamp {
            source,
            certificate: &certificate.fingerprint,
        };
        if stamp.matches(&stored) {
            Ok(CopyState::Current)
        } else {
            Ok(CopyState::NeedsSign)
        }
    }

    /// The hash of the helper at `shipped`. The file is read again only when its length or its
    /// modification time has changed since the last read.
    async fn hash_shipped(&self, shipped: &Path) -> Result<blake3::Hash, SigningError> {
        // The metadata comes before the hash, so that a file that changes in between is hashed
        // again on the next call.
        let metadata = tokio::fs::metadata(shipped)
            .await
            .map_err(SigningError::io(IoAction::Read, shipped))?;
        let len = metadata.len();
        let modified = metadata.modified().map_err(SigningError::io(IoAction::Read, shipped))?;
        if let Some(known) = &*self.shipped.lock()
            && known.path == shipped
            && known.len == len
            && known.modified == modified
        {
            return Ok(known.hash);
        }
        let path = shipped.to_owned();
        let known = tokio::task::spawn_blocking(move || {
            let hash = hash_file(&path)?;
            Ok::<_, SigningError>(ShippedHash {
                path,
                len,
                modified,
                hash,
            })
        })
        .await
        .expect("a hashing task panicked")?;
        let hash = known.hash;
        *self.shipped.lock() = Some(known);
        Ok(hash)
    }

    /// Copies `shipped` to a temporary file, signs the file, and moves it to `copy`. Returns the
    /// hash of the content that was copied.
    ///
    /// The move replaces `copy` at once, because macOS kills a signed program whose file changes
    /// while the program is running.
    async fn sign_copy(
        &self,
        shipped: PathBuf,
        copy: &Path,
        certificate: &str,
    ) -> Result<blake3::Hash, SigningError> {
        let temp = TempFile::new(&self.dir);
        // The blocking copy owns the temporary file until the copy ends, so that a signing that
        // is abandoned during the copy still removes the file.
        let Copied { temp, hash } = tokio::task::spawn_blocking(move || copy_to(&shipped, temp))
            .await
            .expect("a copying task panicked")?;
        if let Err(err) = self.sign(temp.path(), certificate).await {
            temp.remove().await;
            return Err(err);
        }
        if let Err(err) = tokio::fs::rename(temp.path(), copy).await {
            temp.remove().await;
            return Err(SigningError::io(IoAction::Replace, copy)(err));
        }
        temp.disarm();
        Ok(hash)
    }

    /// Signs `program` with the certificate whose fingerprint is `certificate`.
    async fn sign(&self, program: &Path, certificate: &str) -> Result<(), SigningError> {
        let keychain = self.keychain();
        keychain.unlock().await?;
        keychain.ensure_in_search_list().await?;
        run(CODESIGN, "--sign", |codesign| {
            codesign
                .args(["--force", "--sign", certificate, "--identifier", IDENTIFIER])
                .args(["--options", "runtime", "--keychain"])
                .arg(keychain.path())
                .arg(program)
        })
        .await?;
        Ok(())
    }
}

/// The temporary file that holds a copy of the shipped helper, and the hash of that copy.
struct Copied {
    temp: TempFile,
    hash: blake3::Hash,
}

/// Copies `shipped` to `temp` while computing its BLAKE3 hash in a single pass.
///
/// The temporary file is created with mode `0700` on Unix so a read-only shipped binary, such as
/// one from a Nix store, produces a writable executable copy that `codesign --force` can sign.
/// Hashing the bytes that are written guarantees that the hash describes the signed content even
/// when `shipped` changes during the copy.
fn copy_to(shipped: &Path, temp: TempFile) -> Result<Copied, SigningError> {
    let copied = (|| {
        let mut src =
            std::fs::File::open(shipped).map_err(SigningError::io(IoAction::Read, shipped))?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;

            options.mode(0o700);
        }
        let mut dest =
            options.open(temp.path()).map_err(SigningError::io(IoAction::CopyTo, temp.path()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            // Enforce owner rwx regardless of the process umask.
            dest.set_permissions(std::fs::Permissions::from_mode(0o700))
                .map_err(SigningError::io(IoAction::CopyTo, temp.path()))?;
        }
        let mut hasher = blake3::Hasher::new();
        let mut buf = [0u8; COPY_BUF_SIZE];
        loop {
            let read = match src.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => read,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(SigningError::io(IoAction::Read, shipped)(err)),
            };
            hasher.update(&buf[..read]);
            dest.write_all(&buf[..read])
                .map_err(SigningError::io(IoAction::CopyTo, temp.path()))?;
        }
        dest.flush().map_err(SigningError::io(IoAction::CopyTo, temp.path()))?;
        Ok(hasher.finalize())
    })();
    match copied {
        Ok(hash) => Ok(Copied { temp, hash }),
        Err(err) => {
            temp.remove_blocking();
            Err(err)
        }
    }
}

/// The BLAKE3 hash of the file at `path`. The call blocks while it reads the file.
fn hash_file(path: &Path) -> Result<blake3::Hash, SigningError> {
    let mut hasher = blake3::Hasher::new();
    let hashed = std::fs::File::open(path).and_then(|file| hasher.update_reader(file));
    hashed.map_err(SigningError::io(IoAction::Read, path))?;
    Ok(hasher.finalize())
}

/// The parsed fields of a stored stamp file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedStamp<'a> {
    shipped_hash: &'a str,
    certificate: &'a str,
}

/// What the signed copy was made from. A copy whose stamp differs is out of date.
struct Stamp<'a> {
    /// The BLAKE3 hash of the shipped helper.
    source: blake3::Hash,
    /// The fingerprint of the certificate.
    certificate: &'a str,
}

impl Stamp<'_> {
    fn parse(stored: &str) -> Option<ParsedStamp<'_>> {
        let (shipped_hash, certificate) = stored.strip_suffix('\n')?.split_once(' ')?;
        Some(ParsedStamp {
            shipped_hash,
            certificate,
        })
    }

    /// Whether `stored` was stamped with `certificate`.
    fn has_certificate(stored: &str, certificate: &str) -> bool {
        Self::parse(stored).is_some_and(|parsed| parsed.certificate == certificate)
    }

    /// Whether `stored`, the content of a stamp file, is this stamp.
    fn matches(&self, stored: &str) -> bool {
        Self::parse(stored)
            == Some(ParsedStamp {
                shipped_hash: self.source.to_hex().as_str(),
                certificate: self.certificate,
            })
    }
}

impl fmt::Display for Stamp<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{} {}", self.source, self.certificate)
    }
}

/// A temporary file in the signing directory, which is removed when the `TempFile` drops unless
/// it has been disarmed.
///
/// Each one has a name of its own, so that the copy of an abandoned attempt, which can still
/// be running on a blocking thread, never writes to the file of a later attempt.
pub struct TempFile(Option<PathBuf>);

impl TempFile {
    pub fn new(dir: &Path) -> Self {
        static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
        let attempt = ATTEMPTS.fetch_add(1, Ordering::Relaxed);
        // Pushing "." adds the separator and the dot that starts the name, and the rest of the
        // name follows the dot.
        let mut path = dir.to_owned();
        path.push(".");
        let name = path.as_mut_os_string();
        let _ = write!(name, "{HELPER_NAME}.{}.{attempt}{TEMP_SUFFIX}", std::process::id());
        Self(Some(path))
    }

    /// The path of this armed temporary file.
    pub fn path(&self) -> &Path {
        self.0.as_deref().expect("an armed TempFile holds a path")
    }

    /// Disarms this temporary file after it has been moved into place, so dropping it does not
    /// touch the filesystem.
    pub fn disarm(mut self) {
        self.0 = None;
    }

    /// Removes this temporary file asynchronously and disarms it.
    pub async fn remove(mut self) {
        if let Some(path) = self.0.take() {
            let _ = tokio::fs::remove_file(path).await;
        }
    }

    /// Removes this temporary file synchronously on a blocking thread and disarms it.
    fn remove_blocking(mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// The id of the process that created the temporary file `name`. Returns `None` when `name`
    /// is not a temporary file name of this form.
    fn creator(name: &OsStr) -> Option<u32> {
        let rest = name
            .to_str()?
            .strip_prefix('.')?
            .strip_prefix(HELPER_NAME)?
            .strip_prefix('.')?
            .strip_suffix(TEMP_SUFFIX)?;
        let (pid, attempt) = rest.split_once('.')?;
        attempt.parse::<u64>().ok()?;
        pid.parse().ok()
    }

    /// Whether `name` is the file name of a temporary file.
    pub fn is_named(name: &OsStr) -> bool {
        Self::creator(name).is_some()
    }

    /// Whether `dir` contains any temporary file that [`TempFile`] names.
    pub async fn any_in(dir: &Path) -> bool {
        let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
            return false;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            if Self::is_named(&entry.file_name()) {
                return true;
            }
        }
        false
    }

    /// Removes every temporary file in `dir` that [`TempFile`] names.
    pub async fn remove_all(dir: &Path) -> Result<(), SigningError> {
        let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
            return Ok(());
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            if Self::is_named(&entry.file_name()) {
                remove_file(entry.path()).await?;
            }
        }
        Ok(())
    }

    /// Removes the temporary files in `dir` whose creating processes have ended, such as a daemon
    /// that was killed while copying the helper. A failure to remove a file is logged.
    ///
    /// The files of a process that is still running stay, because that process can still be
    /// signing.
    pub async fn remove_abandoned(dir: &Path) {
        let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
            return;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let abandoned = Self::creator(&entry.file_name())
                .is_some_and(|pid| pid != std::process::id() && !process_runs(pid));
            if abandoned && let Err(err) = tokio::fs::remove_file(entry.path()).await {
                warn!(%err, path = %entry.path().display(), "could not remove a temporary file of signing");
            }
        }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let Some(path) = self.0.take() else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || {
                let _ = std::fs::remove_file(path);
            });
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Whether the process `pid` is running.
#[cfg(unix)]
fn process_runs(pid: u32) -> bool {
    atuin_common::os::unix::process::is_u32_alive(pid)
}

/// Whether the process `pid` is running. Only macOS signs the helper, so other platforms keep every
/// file.
#[cfg(not(unix))]
fn process_runs(_pid: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rstest::{fixture, rstest};

    use super::super::{FINGERPRINT, LOCK, NAME, SigningFiles};
    use super::*;

    const TEST_CERT: &str = "73C51BC4BE620CC33DEBD9BF506E79D4DEF22DBE";
    const OTHER_CERT: &str = "0123456789ABCDEF0123456789ABCDEF01234567";
    const TEST_COPY_NAME: &str = "atuin-desktop-capture (dev1)";

    struct SignedSetup {
        _dir: tempfile::TempDir,
        signing: Signing,
        shipped: PathBuf,
    }

    #[fixture]
    fn signed_setup() -> SignedSetup {
        let dir = tempfile::tempdir().unwrap();
        let signing = Signing::in_dir(dir.path().join("signing"));
        std::fs::create_dir(&signing.dir).unwrap();
        std::fs::write(signing.dir.join(FINGERPRINT), format!("{TEST_CERT}\n")).unwrap();
        std::fs::write(signing.dir.join(NAME), TEST_COPY_NAME).unwrap();
        let shipped = dir.path().join("helper");
        std::fs::write(&shipped, "one").unwrap();
        let stamp = Stamp {
            source: blake3::hash(b"one"),
            certificate: TEST_CERT,
        };
        std::fs::write(signing.dir.join(STAMP), stamp.to_string()).unwrap();
        std::fs::write(signing.dir.join(TEST_COPY_NAME), "signed").unwrap();
        SignedSetup {
            _dir: dir,
            signing,
            shipped,
        }
    }

    #[rstest]
    #[case::temp(".atuin-desktop-capture.12.0.tmp", true)]
    #[case::helper("atuin-desktop-capture", false)]
    #[case::stamp("atuin-desktop-capture.stamp", false)]
    #[case::other_program(".atuin-desktop-capturex.1.tmp", false)]
    #[case::malformed_attempt(".atuin-desktop-capture.12.x.tmp", false)]
    fn knows_the_names_of_temporary_files(#[case] name: &str, #[case] temp: bool) {
        assert_eq!(TempFile::is_named(OsStr::new(name)), temp);
    }

    #[rstest]
    #[case::temp(".atuin-desktop-capture.12.0.tmp", Some(12))]
    #[case::malformed_pid(".atuin-desktop-capture.x.0.tmp", None)]
    #[case::malformed_attempt(".atuin-desktop-capture.12.x.tmp", None)]
    #[case::no_attempt(".atuin-desktop-capture.12.tmp", None)]
    #[case::helper("atuin-desktop-capture", None)]
    fn reads_the_creator_of_a_temporary_file(#[case] name: &str, #[case] pid: Option<u32>) {
        assert_eq!(TempFile::creator(OsStr::new(name)), pid);
    }

    /// The first helper that a signing returns removes the temporary files of the processes
    /// that have ended, and keeps those of the processes that are still running.
    #[rstest]
    #[tokio::test]
    async fn the_first_helper_removes_the_temporary_files_of_ended_processes(
        signed_setup: SignedSetup,
    ) {
        let signing = &signed_setup.signing;
        let mut ended = std::process::Command::new("true").spawn().unwrap();
        ended.wait().unwrap();
        let temp_of = |pid: u32| signing.dir.join(format!(".{HELPER_NAME}.{pid}.0.tmp"));
        let [abandoned, own, running] = [ended.id(), std::process::id(), 1].map(temp_of);
        for temp in [&abandoned, &own, &running] {
            std::fs::write(temp, "copy").unwrap();
        }

        signing.helper(signed_setup.shipped.as_path()).await.unwrap();

        assert!(!abandoned.exists());
        assert!(own.exists());
        assert!(running.exists());
    }

    /// Each attempt gets a hidden file of its own in the directory, which is gone once the
    /// attempt drops it, and disarming leaves the path alone.
    #[rstest]
    fn each_attempt_has_a_temporary_file_of_its_own() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = TempFile::new(dir.path());
        let second = TempFile::new(dir.path());
        std::fs::write(first.path(), b"copy").expect("write");
        std::fs::write(second.path(), b"kept").expect("write");

        assert_ne!(first.path(), second.path());
        for temp in [&first, &second] {
            assert_eq!(temp.path().parent(), Some(dir.path()));
            let name = temp.path().file_name().expect("a name").to_string_lossy();
            assert!(name.starts_with(".atuin-desktop-capture."), "{name}");
            assert!(name.ends_with(".tmp"), "{name}");
        }
        let dropped_path = first.path().to_owned();
        drop(first);
        assert!(!dropped_path.exists());

        let kept_path = second.path().to_owned();
        second.disarm();
        assert!(kept_path.exists());
    }

    /// Copying a read-only shipped binary at mode `0555` produces a writable executable copy at
    /// mode `0700` and returns the BLAKE3 hash computed in a single pass.
    #[cfg(unix)]
    #[rstest]
    fn copy_to_makes_readonly_binary_writable_and_hashes_in_one_pass() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let shipped = dir.path().join("shipped-readonly");
        let payload = b"#!/bin/sh\necho hello\n";
        std::fs::write(&shipped, payload).expect("write");
        std::fs::set_permissions(&shipped, std::fs::Permissions::from_mode(0o555)).expect("chmod");

        let temp = TempFile::new(dir.path());
        let copied = copy_to(&shipped, temp).expect("copy_to");

        assert_eq!(copied.hash, blake3::hash(payload));
        assert_eq!(std::fs::read(copied.temp.path()).unwrap(), payload);
        let mode = std::fs::metadata(copied.temp.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    /// The temporary files in `dir`.
    fn temp_files(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .expect("read_dir")
            .map(|entry| entry.expect("entry").path())
            .filter(|path| TempFile::is_named(path.file_name().expect("a name")))
            .collect()
    }

    /// A signing that is abandoned before its copy of the shipped helper begins still removes
    /// the temporary file that the copy creates.
    ///
    /// The runtime has one blocking thread, which a task holds until the signing is abandoned,
    /// so that the copy runs after the signing is dropped.
    #[rstest]
    fn an_abandoned_copy_leaves_no_temporary_file() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .expect("a runtime");
        let dir = tempfile::tempdir().expect("tempdir");
        let signing = Signing::in_dir(dir.path().to_owned());
        let shipped = dir.path().join("shipped");
        std::fs::write(&shipped, b"helper").expect("write");
        let copy = dir.path().join("copy");

        runtime.block_on(async {
            let (release, held) = std::sync::mpsc::channel::<()>();
            let holder = tokio::task::spawn_blocking(move || held.recv());
            let mut signed = Box::pin(signing.sign_copy(shipped, &copy, TEST_CERT));
            assert!(futures::poll!(&mut signed).is_pending());
            drop(signed);
            release.send(()).expect("release the blocking thread");
            holder.await.expect("the holder").expect("the release");
            // The blocking thread runs its tasks in order, so the copy has ended once this runs.
            tokio::task::spawn_blocking(|| ()).await.expect("the last task");
        });
        // Dropping the runtime drains any cleanup task spawned by `TempFile::drop`.
        drop(runtime);

        assert_eq!(temp_files(dir.path()), Vec::<PathBuf>::new());
        assert!(!copy.exists());
    }

    /// Without a certificate, the helper runs from where it was shipped, and the helper isn't
    /// copied.
    #[rstest]
    #[tokio::test]
    async fn runs_the_shipped_helper_without_a_certificate() {
        let dir = tempfile::tempdir().unwrap();
        let signing = Signing::in_dir(dir.path().join("signing"));
        let shipped = dir.path().join("helper");

        assert_eq!(signing.helper(shipped.as_path()).await.unwrap(), shipped);
        assert!(!signing.has_certificate().await);
        assert!(signing.signed_helper().await.is_err());
    }

    #[rstest]
    #[case::itself(b"helper", TEST_CERT, true)]
    #[case::other_source(b"other", TEST_CERT, false)]
    #[case::other_certificate(b"helper", OTHER_CERT, false)]
    fn a_stamp_matches_only_its_own_text(
        #[case] source: &[u8],
        #[case] certificate: &str,
        #[case] matches: bool,
    ) {
        let stamp = Stamp {
            source: blake3::hash(b"helper"),
            certificate: TEST_CERT,
        };
        let stored = Stamp {
            source: blake3::hash(source),
            certificate,
        };

        assert_eq!(stamp.matches(&stored.to_string()), matches);
    }

    #[derive(Clone, Copy)]
    enum OutdatedReason {
        MissingCopy,
        RotatedCertificate,
    }

    /// When the copy is absent or the stamp names a different certificate, `helper` skips the
    /// upfront shipped-binary hash and proceeds directly to signing.
    #[rstest]
    #[case::missing_copy(OutdatedReason::MissingCopy)]
    #[case::rotated_certificate(OutdatedReason::RotatedCertificate)]
    #[tokio::test]
    async fn skips_upfront_hash_when_copy_missing_or_cert_differs(
        signed_setup: SignedSetup,
        #[case] reason: OutdatedReason,
    ) {
        match reason {
            OutdatedReason::MissingCopy => {
                std::fs::remove_file(signed_setup.signing.dir.join(TEST_COPY_NAME)).unwrap();
            }
            OutdatedReason::RotatedCertificate => {
                std::fs::write(
                    signed_setup.signing.dir.join(FINGERPRINT),
                    format!("{OTHER_CERT}\n"),
                )
                .unwrap();
            }
        }

        // Signing fails on the missing password file without ever populating `self.shipped`.
        let err = signed_setup.signing.helper(signed_setup.shipped).await.unwrap_err();
        assert!(
            matches!(err, SigningError::Io {
                action: IoAction::Read,
                ..
            }),
            "{err:?}"
        );
        assert!(signed_setup.signing.shipped.lock().is_none());
    }

    /// A certificate without `signing.name` is incomplete, so the shipped helper runs until setup
    /// creates the certificate again.
    #[rstest]
    #[tokio::test]
    async fn runs_the_shipped_helper_without_the_name_of_the_copy(signed_setup: SignedSetup) {
        std::fs::remove_file(signed_setup.signing.dir.join(NAME)).unwrap();

        let helper = signed_setup.signing.helper(signed_setup.shipped.as_path()).await;

        assert_eq!(helper.unwrap(), signed_setup.shipped);
    }

    /// A `helper()` that waits for the lock of a removal runs the shipped helper afterwards, and
    /// leaves the emptied directory without a lock file, so a later removal finds nothing.
    #[rstest]
    #[tokio::test]
    async fn helper_waiting_on_a_removal_leaves_the_directory_empty(signed_setup: SignedSetup) {
        let signing = signed_setup.signing;
        let shipped = signed_setup.shipped;
        // An outdated copy sends `helper()` to the lock.
        std::fs::remove_file(signing.dir.join(TEST_COPY_NAME)).unwrap();
        let held = signing.lock().await.expect("hold signing lock");

        let signing_task = signing.clone();
        let shipped_task = shipped.clone();
        let handle = tokio::spawn(async move { signing_task.helper(shipped_task).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!handle.is_finished(), "helper must wait for the signing lock");

        // Stage what `remove()` does under the lock, which unlinks the lock file last.
        for entry in std::fs::read_dir(&signing.dir).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }
        drop(held);

        let resolved = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("helper should finish once lock drops")
            .expect("join")
            .expect("helper should fall back to shipped path");
        assert_eq!(resolved, shipped);
        assert_eq!(std::fs::read_dir(&signing.dir).unwrap().count(), 0);
        assert_eq!(signing.remove().await.unwrap(), SigningFiles::Absent);
    }

    /// Running `helper()` concurrently with `remove()` always returns either the signed copy or
    /// the shipped binary without failing on `NotFound`.
    #[rstest]
    #[tokio::test]
    async fn concurrent_helper_and_remove_never_fail_with_not_found() {
        for _ in 0..8 {
            let setup = signed_setup();
            let expected_copy = setup.signing.dir.join(TEST_COPY_NAME);
            let expected_shipped = setup.shipped.clone();
            let helper_signing = setup.signing.clone();
            let remove_signing = setup.signing.clone();

            let (helper_result, remove_result) = tokio::join!(
                tokio::spawn(async move { helper_signing.helper(setup.shipped).await }),
                tokio::spawn(async move { remove_signing.remove().await }),
            );
            remove_result.expect("remove join").expect("remove succeeds");
            let chosen = helper_result.expect("helper join").expect("helper must not fail");
            assert!(
                chosen == expected_copy || chosen == expected_shipped,
                "unexpected helper path: {}",
                chosen.display()
            );
        }
    }

    /// When a first signer brings the copy up to date while holding the lock, a second waiting
    /// `helper()` sees `CopyState::Current` after acquiring the lock and skips signing.
    #[rstest]
    #[tokio::test]
    async fn second_helper_sees_current_copy_after_waiting_on_lock(signed_setup: SignedSetup) {
        let signing = signed_setup.signing;
        let shipped = signed_setup.shipped;
        let copy_path = signing.dir.join(TEST_COPY_NAME);

        // Remove the signed copy so the unlocked fast path sees `NeedsSign`.
        std::fs::remove_file(&copy_path).unwrap();
        let held = signing.lock().await.expect("hold signing lock");

        let waiter_signing = signing.clone();
        let waiter_shipped = shipped.clone();
        let waiter = tokio::spawn(async move { waiter_signing.helper(waiter_shipped).await });

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished(), "second helper must wait for the signing lock");

        // Simulate the first signer writing the signed copy before releasing the lock.
        std::fs::write(&copy_path, "signed").unwrap();
        drop(held);

        let resolved = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("second helper should finish after lock release")
            .expect("join")
            .expect("second helper should see current copy without re-signing");
        assert_eq!(resolved, copy_path);
    }

    /// The shipped helper is hashed again only when its length or its modification time changes.
    ///
    /// A changed hash signs a new copy, and a failed signing doesn't leave a temporary file behind.
    #[rstest]
    #[tokio::test]
    async fn hashes_the_shipped_helper_again_only_when_it_changes(signed_setup: SignedSetup) {
        let signing = &signed_setup.signing;
        let shipped = &signed_setup.shipped;
        let set_modified = |modified| {
            let file = std::fs::File::options().write(true).open(shipped).unwrap();
            file.set_modified(modified).unwrap();
        };

        assert_eq!(
            signing.helper(shipped.as_path()).await.unwrap(),
            signing.signed_helper().await.unwrap()
        );

        let modified = std::fs::metadata(shipped).unwrap().modified().unwrap();
        std::fs::write(shipped, "two").unwrap();
        set_modified(modified);
        assert_eq!(
            signing.helper(shipped.as_path()).await.unwrap(),
            signing.signed_helper().await.unwrap()
        );

        set_modified(modified + Duration::from_secs(1));
        // Signing first unlocks the keychain, whose password file this test leaves out.
        let failed = signing.helper(shipped.as_path()).await;
        assert!(
            matches!(
                failed,
                Err(SigningError::Io {
                    action: IoAction::Read,
                    ..
                })
            ),
            "{failed:?}"
        );
        let mut left = std::fs::read_dir(&signing.dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        left.sort();
        assert_eq!(left, [TEST_COPY_NAME, STAMP, FINGERPRINT, LOCK, NAME]);
    }
}
