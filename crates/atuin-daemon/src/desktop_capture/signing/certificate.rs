//! The creation and the removal of the certificate.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use atuin_common::fs::private;
use atuin_common::path::{AbsPathBuf, PathBufExt as _};
use tracing::warn;

use super::super::HELPER_NAME;
use super::{
    CODESIGN, FINGERPRINT, IoAction, NAME, SCRATCH, SECURITY, Signing, SigningError,
    is_sha1_fingerprint, remove_file, run,
};

pub(super) const KEYCHAIN: &str = "signing.keychain-db";
pub(super) const PASSWORD: &str = "signing.password";

/// The common name of the certificate, which Keychain Access shows.
const COMMON_NAME: &str = "atuin desktop capture";

/// The system's LibreSSL. An OpenSSL 3 that comes first in `PATH`, such as Homebrew's, encrypts
/// PKCS#12 files in a way that older versions of `security import` reject.
const OPENSSL: &str = "/usr/bin/openssl";

/// The extensions of the certificate, which `openssl req` reads.
const REQUEST_CONFIG: &str = "\
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = atuin desktop capture
[ext]
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
basicConstraints = critical, CA:false
";

/// The dedicated macOS keychain and its password file inside a signing directory.
pub(super) struct Keychain {
    path: PathBuf,
    password: PathBuf,
}

impl Keychain {
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            path: dir.join(KEYCHAIN),
            password: dir.join(PASSWORD),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether either the keychain file or its password file exists.
    pub async fn has_files(&self) -> bool {
        tokio::fs::try_exists(&self.path).await.unwrap_or(false)
            || tokio::fs::try_exists(&self.password).await.unwrap_or(false)
    }

    /// Unlocks the keychain, which macOS locks again when the session ends.
    ///
    /// The password goes to `security` as an argument. Another account's process could read
    /// the password from the list of processes, but that account cannot read the keychain in
    /// this directory. A process of this account can read the password file anyway.
    pub async fn unlock(&self) -> Result<(), SigningError> {
        let password = tokio::fs::read_to_string(&self.password)
            .await
            .map_err(SigningError::io(IoAction::Read, &self.password))?;
        run(SECURITY, "unlock-keychain", |security| {
            security.args(["unlock-keychain", "-p", password.trim()]).arg(&self.path)
        })
        .await?;
        Ok(())
    }

    /// Adds the keychain to the user's search list, unless the list already holds it.
    ///
    /// On macOS 14, `codesign --keychain` finds the certificate only in a keychain on the
    /// search list.
    pub async fn ensure_in_search_list(&self) -> Result<(), SigningError> {
        let listed = run(SECURITY, "list-keychains", |security| {
            security.args(["list-keychains", "-d", "user"])
        })
        .await?;
        let listed = String::from_utf8_lossy(&listed.stdout);
        let canonical = self.canonical_path().await;
        if self.search_list_contains(&listed, canonical.as_deref()) {
            return Ok(());
        }
        run(SECURITY, "list-keychains -s", |security| {
            security
                .args(["list-keychains", "-d", "user", "-s"])
                .args(search_list(&listed))
                .arg(&self.path)
        })
        .await?;
        Ok(())
    }

    /// Removes the keychain from the user's search list, if the list holds it.
    pub async fn remove_from_search_list(&self) -> Result<(), SigningError> {
        let listed = run(SECURITY, "list-keychains", |security| {
            security.args(["list-keychains", "-d", "user"])
        })
        .await?;
        let listed = String::from_utf8_lossy(&listed.stdout);
        let canonical = self.canonical_path().await;
        if !self.search_list_contains(&listed, canonical.as_deref()) {
            return Ok(());
        }
        run(SECURITY, "list-keychains -s", |security| {
            security
                .args(["list-keychains", "-d", "user", "-s"])
                .args(self.search_list_without(&listed, canonical.as_deref()))
        })
        .await?;
        Ok(())
    }

    /// Whether `entry` from `security list-keychains` refers to this keychain through either its
    /// configured path or its `canonical` path.
    fn matches_search_list_entry(&self, canonical: Option<&Path>, entry: &str) -> bool {
        let entry = Path::new(entry);
        entry == self.path || canonical.is_some_and(|canonical| entry == canonical)
    }

    /// Whether `listed` already contains this keychain under its raw or `canonical` path.
    fn search_list_contains(&self, listed: &str, canonical: Option<&Path>) -> bool {
        search_list(listed).any(|entry| self.matches_search_list_entry(canonical, entry))
    }

    /// Yields every keychain path in `listed` other than this keychain.
    fn search_list_without<'a>(
        &'a self,
        listed: &'a str,
        canonical: Option<&'a Path>,
    ) -> impl Iterator<Item = &'a str> {
        search_list(listed).filter(move |entry| !self.matches_search_list_entry(canonical, entry))
    }

    /// Creates the keychain, imports the PKCS#12 `bundle`, adds the keychain to the search list,
    /// and returns the imported certificate's SHA-1 fingerprint.
    async fn import(&self, bundle: &Path, password: &str) -> Result<String, SigningError> {
        run(SECURITY, "create-keychain", |security| {
            security.args(["create-keychain", "-p", password]).arg(&self.path)
        })
        .await?;
        // Without options, the keychain stays unlocked until the session ends.
        run(SECURITY, "set-keychain-settings", |security| {
            security.arg("set-keychain-settings").arg(&self.path)
        })
        .await?;
        // `-x` makes the key non-extractable, and `-T` lets `codesign` use it without a prompt.
        run(SECURITY, "import", |security| {
            security
                .arg("import")
                .arg(bundle)
                .arg("-k")
                .arg(&self.path)
                .args(["-P", password, "-x", "-T", CODESIGN])
        })
        .await?;
        run(SECURITY, "set-key-partition-list", |security| {
            security
                .args(["set-key-partition-list", "-S", "apple-tool:,apple:", "-s", "-k", password])
                .arg(&self.path)
        })
        .await?;
        let found = run(SECURITY, "find-certificate", |security| {
            security.args(["find-certificate", "-Z", "-c", COMMON_NAME]).arg(&self.path)
        })
        .await?;
        let fingerprint = sha1_fingerprint(&String::from_utf8_lossy(&found.stdout))
            .ok_or(SigningError::NoFingerprint)?
            .to_owned();
        self.ensure_in_search_list().await?;
        Ok(fingerprint)
    }

    /// Removes the keychain from macOS's search list and deletes both the keychain file and its
    /// password file.
    ///
    /// When `security delete-keychain` fails, such as for a corrupted keychain file, this logs
    /// the failure, removes the entry from the search list directly, and still unlinks the files
    /// so setup and teardown can recover.
    async fn delete(self) -> Result<(), SigningError> {
        if tokio::fs::try_exists(&self.path).await.unwrap_or(false) {
            // `security delete-keychain` also takes the keychain off the search list.
            if let Err(err) = run(SECURITY, "delete-keychain", |security| {
                security.arg("delete-keychain").arg(&self.path)
            })
            .await
            {
                warn!(
                    %err,
                    path = %self.path.display(),
                    "could not delete the signing keychain through security; removing it directly"
                );
                if let Err(list_err) = self.remove_from_search_list().await {
                    warn!(
                        err = %list_err,
                        path = %self.path.display(),
                        "could not remove the signing keychain from the search list"
                    );
                }
            }
        } else if cfg!(target_os = "macos")
            && let Err(list_err) = self.remove_from_search_list().await
        {
            warn!(
                err = %list_err,
                path = %self.path.display(),
                "could not remove an absent signing keychain from the search list"
            );
        }
        remove_file(self.path).await?;
        remove_file(self.password).await
    }

    /// Resolves symlinks in the keychain's path, falling back to canonicalizing its parent
    /// directory when the keychain file itself is absent.
    async fn canonical_path(&self) -> Option<PathBuf> {
        if let Ok(path) = AbsPathBuf::canonicalize_async(&self.path).await {
            return Some(path.into_path_buf());
        }
        let parent = self.path.parent()?;
        let name = self.path.file_name()?;
        AbsPathBuf::canonicalize_async(parent)
            .await
            .ok()
            .map(|dir| dir.into_path_buf().joined(name))
    }
}

impl Signing {
    /// Creates the certificate, in place of any earlier one.
    ///
    /// A new certificate needs a new grant of the permission.
    ///
    /// # Errors
    ///
    /// Fails when the earlier certificate can't be removed, or when a step fails. A failed
    /// creation removes the certificate files that it wrote.
    pub async fn create_certificate(&self) -> Result<(), SigningError> {
        private::create_dir_all(&self.dir)
            .await
            .map_err(SigningError::io(IoAction::Create, &self.dir))?;
        let _lock = self.lock().await?;
        // A copy that the earlier certificate signed would stay behind under its own name.
        if let Ok(old) = self.signed_helper().await {
            let _ = remove_file(old).await;
        }
        // A keychain that stays behind would make `security create-keychain` fail.
        self.delete_certificate_unlocked().await?;
        let scratch = self.dir.join(SCRATCH);
        let _ = tokio::fs::remove_dir_all(&scratch).await;
        private::create_dir_all(&scratch)
            .await
            .map_err(SigningError::io(IoAction::Create, &scratch))?;
        let created = self.create_in(&scratch).await;
        let _ = tokio::fs::remove_dir_all(&scratch).await;
        if created.is_err() {
            let _ = self.delete_certificate_unlocked().await;
        }
        created
    }

    async fn create_in(&self, scratch: &Path) -> Result<(), SigningError> {
        let password = random_password();
        let bundle = generate_pkcs12(scratch, &password).await?;
        self.import_keychain(&bundle, &password).await
    }

    async fn import_keychain(&self, bundle: &Path, password: &str) -> Result<(), SigningError> {
        self.write_atomic(PASSWORD, password).await?;
        let fingerprint = self.keychain().import(bundle, password).await?;
        self.write_atomic(NAME, user_helper_name()).await?;
        self.write_atomic(FINGERPRINT, &fingerprint).await
    }

    /// Removes the certificate and its keychain, and takes the keychain off the search list.
    ///
    /// # Errors
    ///
    /// Fails when a certificate file can't be removed or when the signing lock cannot be acquired.
    pub async fn delete_certificate(&self) -> Result<(), SigningError> {
        if !tokio::fs::try_exists(&self.dir).await.unwrap_or(false) {
            return Ok(());
        }
        let _lock = self.lock().await?;
        self.delete_certificate_unlocked().await
    }

    /// Removes the certificate files while the caller already holds the signing lock.
    pub(super) async fn delete_certificate_unlocked(&self) -> Result<(), SigningError> {
        remove_file(self.dir.join(FINGERPRINT)).await?;
        self.keychain().delete().await?;
        remove_file(self.dir.join(NAME)).await
    }
}

/// Generates a self-signed code-signing certificate and exports it as a PKCS#12 bundle in
/// `scratch`, encrypted with `password`.
async fn generate_pkcs12(scratch: &Path, password: &str) -> Result<PathBuf, SigningError> {
    let config = scratch.join("request.cnf");
    tokio::fs::write(&config, REQUEST_CONFIG)
        .await
        .map_err(SigningError::io(IoAction::Write, &config))?;
    let key = scratch.join("key.pem");
    let certificate = scratch.join("certificate.pem");
    let bundle = scratch.join("identity.p12");

    run(OPENSSL, "req", |openssl| {
        openssl
            .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "36500"])
            .arg("-config")
            .arg(&config)
            .arg("-keyout")
            .arg(&key)
            .arg("-out")
            .arg(&certificate)
    })
    .await?;
    let mut passout = String::with_capacity("pass:".len() + password.len());
    passout.push_str("pass:");
    passout.push_str(password);
    run(OPENSSL, "pkcs12", |openssl| {
        openssl
            .args(["pkcs12", "-export", "-name", COMMON_NAME])
            .args(["-passout", &passout])
            .arg("-inkey")
            .arg(&key)
            .arg("-in")
            .arg(&certificate)
            .arg("-out")
            .arg(&bundle)
    })
    .await?;
    Ok(bundle)
}

/// The name of the signed copy for the user of this process, such as
/// `atuin-desktop-capture (alice)`.
///
/// System Settings lists one copy for each account that turned capture on, and the name shows each
/// user which copy belongs to that user. When `$USER` is absent or unusable as part of a file
/// name, this falls back to [`HELPER_NAME`].
fn user_helper_name() -> String {
    let user = atuin_common::env::var_os("USER").and_then(|user| user.into_string().ok());
    let fits = |user: &String| {
        !user.is_empty() && !user.contains('/') && !user.chars().any(char::is_control)
    };
    match user.filter(fits) {
        Some(user) => format!("{HELPER_NAME} ({user})"),
        None => HELPER_NAME.to_owned(),
    }
}

/// The keychains in the output of `security list-keychains`, one quoted path per line.
fn search_list(listed: &str) -> impl Iterator<Item = &str> {
    listed.lines().map(|line| line.trim().trim_matches('"')).filter(|path| !path.is_empty())
}

/// The SHA-1 fingerprint in the output of `security find-certificate -Z`.
fn sha1_fingerprint(found: &str) -> Option<&str> {
    found
        .lines()
        .find_map(|line| line.trim().strip_prefix("SHA-1 hash:"))
        .map(str::trim)
        .filter(|fingerprint| is_sha1_fingerprint(fingerprint))
}

fn random_password() -> String {
    rand::random::<[u8; 32]>().iter().fold(String::with_capacity(64), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn reads_the_search_list() {
        let listed = "    \"/Users/a/Library/Keychains/login.keychain-db\"\n    \
                      \"/Users/a/.atuin/desktop-capture/signing.keychain-db\"\n";
        assert_eq!(search_list(listed).collect::<Vec<_>>(), [
            "/Users/a/Library/Keychains/login.keychain-db",
            "/Users/a/.atuin/desktop-capture/signing.keychain-db",
        ]);
    }

    #[rstest]
    #[case::found(
        "SHA-256 hash: 0A1B\nSHA-1 hash: 73C51BC4BE620CC33DEBD9BF506E79D4DEF22DBE\nkeychain: \
         \"x\"\n",
        Some("73C51BC4BE620CC33DEBD9BF506E79D4DEF22DBE")
    )]
    #[case::malformed("SHA-1 hash: NOT_A_SHA1\n", None)]
    #[case::missing("keychain: \"x\"\n", None)]
    fn reads_the_fingerprint(#[case] found: &str, #[case] expected: Option<&str>) {
        assert_eq!(sha1_fingerprint(found), expected);
    }

    #[rstest]
    #[case::user("alice", "atuin-desktop-capture (alice)")]
    #[case::dotted("j.doe", "atuin-desktop-capture (j.doe)")]
    #[case::slash("a/b", "atuin-desktop-capture")]
    #[case::empty("", "atuin-desktop-capture")]
    fn names_the_copy_after_the_user(#[case] user: &str, #[case] expected: &str) {
        let env = atuin_common::env::MockEnv::install();
        env.set("USER", user);
        assert_eq!(user_helper_name(), expected);
    }

    /// An earlier certificate that can't be removed fails the creation with the error of the
    /// removal, before the creation runs a step that the leftover would break.
    #[rstest]
    #[tokio::test]
    async fn creation_fails_when_the_earlier_certificate_stays() {
        let dir = tempfile::tempdir().expect("tempdir");
        let signing = Signing::in_dir(dir.path().to_owned());
        // A directory that isn't empty, in the place of the fingerprint, can't be removed as a
        // file.
        std::fs::create_dir(dir.path().join(FINGERPRINT)).expect("mkdir");
        std::fs::write(dir.path().join(FINGERPRINT).joined("file"), b"").expect("write");

        let created = signing.create_certificate().await;

        assert!(
            matches!(
                created,
                Err(SigningError::Io {
                    action: IoAction::Remove,
                    ..
                })
            ),
            "{created:?}"
        );
        assert!(!dir.path().join(PASSWORD).exists());
    }

    /// Deleting a certificate with a corrupted keychain still removes the keychain, password,
    /// fingerprint, and name files so setup and teardown never wedge.
    #[rstest]
    #[tokio::test]
    async fn delete_certificate_recovers_from_a_corrupted_keychain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let signing = Signing::in_dir(dir.path().to_owned());
        for name in [FINGERPRINT, KEYCHAIN, PASSWORD, NAME] {
            std::fs::write(dir.path().join(name), b"corrupted").expect("write");
        }

        signing.delete_certificate().await.expect("delete should recover from corrupted keychain");

        for name in [FINGERPRINT, KEYCHAIN, PASSWORD, NAME] {
            assert!(!dir.path().join(name).exists(), "{name} should be removed");
        }
    }

    #[rstest]
    fn password_is_64_hex_digits() {
        let password = random_password();
        assert_eq!(password.len(), 64);
        assert!(password.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[cfg(unix)]
    #[derive(Clone, Copy)]
    enum KeychainFileState {
        Absent,
        Present,
    }

    /// Search-list deduplication and removal match a keychain through symlinked parent
    /// directories, both before the keychain file exists and after it is created.
    #[cfg(unix)]
    #[rstest]
    #[case::absent_keychain(KeychainFileState::Absent)]
    #[case::existing_keychain(KeychainFileState::Present)]
    #[tokio::test]
    async fn search_list_deduplicates_and_removes_through_symlinks(
        #[case] file_state: KeychainFileState,
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        let real_dir = dir.path().join("real");
        let link_dir = dir.path().join("link");
        std::fs::create_dir(&real_dir).expect("mkdir");
        std::os::unix::fs::symlink(&real_dir, &link_dir).expect("symlink");
        if matches!(file_state, KeychainFileState::Present) {
            std::fs::write(real_dir.join(KEYCHAIN), b"keychain").expect("write");
        }

        let keychain = Keychain::in_dir(&link_dir);
        let canonical = keychain.canonical_path().await.expect("canonical path");
        let expected_canonical = AbsPathBuf::canonicalize_async(&real_dir)
            .await
            .expect("canonicalize")
            .into_path_buf()
            .joined(KEYCHAIN);
        assert_eq!(canonical, expected_canonical);

        let login = "/Users/a/Library/Keychains/login.keychain-db";
        let listed_canonical = format!("    \"{login}\"\n    \"{}\"\n", canonical.display());
        assert!(keychain.search_list_contains(&listed_canonical, Some(&canonical)));
        assert_eq!(
            keychain.search_list_without(&listed_canonical, Some(&canonical)).collect::<Vec<_>>(),
            [login]
        );

        let listed_symlink = format!("    \"{login}\"\n    \"{}\"\n", keychain.path().display());
        assert!(keychain.search_list_contains(&listed_symlink, Some(&canonical)));
        assert_eq!(
            keychain.search_list_without(&listed_symlink, Some(&canonical)).collect::<Vec<_>>(),
            [login]
        );
    }
}
