#![cfg(all(unix, feature = "os"))]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use atuin_common::fs::{write_new, write_new_with_umask};
use atuin_common::os::umask::Umask;
use rstest::rstest;

/// Restores the process's umask when dropped.
struct RestoreUmask(Umask);

impl Drop for RestoreUmask {
    fn drop(&mut self) {
        self.0.install_raw();
    }
}

/// [`write_new_with_umask`] honors [`Umask::original`] even after [`Umask::OWNER_ONLY`] has been
/// installed for the process, while [`write_new`] still creates a `0o600` file.
#[rstest]
fn write_new_with_umask_honors_original_umask_under_owner_only() {
    let launched = Umask::from_bits(0o022).install_raw();
    let _restore = RestoreUmask(launched);
    Umask::OWNER_ONLY.install();
    assert_eq!(Umask::original(), Some(Umask::from_bits(0o022)));

    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("shared");
    let private = dir.path().join("private");

    write_new_with_umask(&shared, b"one").unwrap();
    write_new(&private, b"one").unwrap();

    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&shared), 0o644);
    assert_eq!(mode(&private), 0o600);
}
