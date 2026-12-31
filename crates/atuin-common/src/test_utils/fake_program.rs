//! Stand-ins for the programs that Atuin runs.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

/// A program that records its arguments and then runs a shell script. Removed on drop.
pub struct FakeProgram {
    dir: TempDir,
    name: String,
}

impl FakeProgram {
    /// # Panics
    ///
    /// If the program can't be written.
    #[must_use]
    pub fn new(name: &str, script: &str) -> Self {
        // The system's temporary directory can be mounted `noexec`, as in CI.
        let exe = std::env::current_exe().unwrap();
        let program = Self {
            dir: tempfile::tempdir_in(exe.parent().unwrap()).unwrap(),
            name: name.to_owned(),
        };
        let args = program.dir.path().join("args");
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >'{}'\n{script}\n", args.display());
        std::fs::write(program.path(), script).unwrap();
        std::fs::set_permissions(program.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        program
    }

    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.dir.path().join(&self.name)
    }

    /// The directory that holds only this program, to use as `$PATH`.
    #[must_use]
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// The arguments of the last run. An argument with a newline comes back as several.
    ///
    /// # Panics
    ///
    /// If the program hasn't run.
    #[must_use]
    pub fn args(&self) -> Vec<String> {
        let args = std::fs::read_to_string(self.dir.path().join("args")).unwrap();
        args.lines().map(ToOwned::to_owned).collect()
    }
}
