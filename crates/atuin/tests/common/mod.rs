#![allow(dead_code)] // Shared by separate integration-test binaries.

use std::fs::{self, File};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use atuin_common::path::PathBufExt as _;
use tempfile::TempDir;

pub const TIMEOUT: Duration = Duration::from_secs(30);
pub const LOCAL_TIMEOUT: Duration = Duration::from_secs(15);
pub const SESSION: &str = "b9c063b7b7204f81a50e3e0d51031f01";

/// A temporary home with the built binary in PATH and isolated Atuin data.
pub struct FreshEnv {
    home: TempDir,
}

impl FreshEnv {
    pub fn new() -> Self {
        let home = tempfile::Builder::new().prefix("atuin-e2e-").tempdir_in("/tmp").unwrap();
        let bin = home.path().join("bin");
        fs::create_dir_all(&bin).expect("failed to create bin dir");
        fs::create_dir_all(home.path().join(".config")).unwrap();
        fs::create_dir_all(home.path().join(".local/share")).unwrap();
        fs::create_dir_all(home.path().join(".cache")).unwrap();
        fs::create_dir_all(home.path().join("tmp")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_atuin"), bin.joined("atuin"))
            .expect("failed to symlink atuin into fresh env");
        Self { home }
    }

    pub fn home(&self) -> &Path {
        self.home.path()
    }

    pub fn path_var(&self) -> String {
        let inherited = atuin_common::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
        format!("{}:{inherited}", self.home.path().join("bin").display())
    }

    pub fn env_vars(&self) -> Vec<(String, String)> {
        let home = self.home.path();
        let mut vars = vec![
            ("HOME".into(), home.display().to_string()),
            ("XDG_CONFIG_HOME".into(), home.join(".config").display().to_string()),
            ("XDG_DATA_HOME".into(), home.join(".local/share").display().to_string()),
            ("XDG_CACHE_HOME".into(), home.join(".cache").display().to_string()),
            ("TMPDIR".into(), home.join("tmp").display().to_string()),
            ("PATH".into(), self.path_var()),
            ("TERM".into(), "xterm-256color".into()),
            ("ATUIN_UPDATE_CHECK".into(), "false".into()),
            ("ATUIN_AUTO_SYNC".into(), "false".into()),
            ("ATUIN_LOCAL_TIMEOUT".into(), LOCAL_TIMEOUT.as_secs().to_string()),
            ("ATUIN_DAEMON__SOCKET_PATH".into(), self.socket().display().to_string()),
            // ble.sh requires a user name.
            ("USER".into(), atuin_common::env::var("USER").unwrap_or_else(|_| "e2e".into())),
            ("LOGNAME".into(), atuin_common::env::var("LOGNAME").unwrap_or_else(|_| "e2e".into())),
        ];
        for lang in ["LANG", "LC_ALL"] {
            if let Ok(v) = atuin_common::env::var(lang) {
                vars.push((lang.into(), v));
            }
        }
        vars
    }

    pub fn atuin(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_atuin"));
        cmd.args(args);
        cmd.env_clear();
        cmd.envs(self.env_vars());
        cmd.current_dir(self.home.path());
        cmd
    }

    pub fn socket(&self) -> PathBuf {
        self.home().join("daemon.sock")
    }

    pub fn run(&self, args: &[&str]) -> String {
        output(self.atuin(args))
    }

    pub fn record(&self, command: &str, session: &str, cwd: &Path) {
        let mut start = self.atuin(&["history", "start", "--", command]);
        start.env("ATUIN_SESSION", session).current_dir(cwd);
        let id = output(start);
        self.run(&["history", "end", "--exit", "0", id.trim()]);
    }

    pub fn atuin_home(&self) -> PathBuf {
        self.home.path().join(".atuin")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.atuin_home().joined("data")
    }

    pub fn config_file(&self) -> PathBuf {
        self.atuin_home().joined("config.toml")
    }

    pub fn write_config(&self, contents: &str) {
        fs::create_dir_all(self.atuin_home()).unwrap();
        fs::write(self.config_file(), contents).unwrap();
    }
}

/// File-backed output avoids pipe deadlocks. Drop kills and reaps the child.
pub struct Process {
    pub child: Child,
    stdout: File,
    stderr: File,
}

impl Process {
    pub fn spawn(command: Command) -> Self {
        let stdout = tempfile::tempfile().unwrap();
        let child_stdout = stdout.try_clone().unwrap();
        Self::spawn_with(command, stdout, child_stdout)
    }

    /// Run `command` with a stdout that nobody reads, as when `head` leaves a pipe early.
    pub fn spawn_with_closed_stdout(command: Command) -> Self {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        Self::spawn_with(command, tempfile::tempfile().unwrap(), writer)
    }

    fn spawn_with(mut command: Command, stdout: File, child_stdout: impl Into<Stdio>) -> Self {
        let stderr = tempfile::tempfile().unwrap();
        let child = command
            .stdout(child_stdout)
            .stderr(stderr.try_clone().unwrap())
            .spawn()
            .expect("failed to spawn command");
        Self {
            child,
            stdout,
            stderr,
        }
    }

    pub fn logs(&self) -> String {
        let mut file = self.stderr.try_clone().unwrap();
        file.rewind().unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        text
    }

    pub fn wait(self) -> Output {
        self.try_wait().unwrap_or_else(|error| panic!("{error}"))
    }

    pub fn try_wait(mut self) -> Result<Output, String> {
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                return Err(format!("command timed out: {}", self.logs()));
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        self.stdout.rewind().unwrap();
        self.stderr.rewind().unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        self.stdout.read_to_end(&mut stdout).unwrap();
        self.stderr.read_to_end(&mut stderr).unwrap();
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn output(command: Command) -> String {
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "command failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

/// The messages `command` showed the user on stderr, asserting it succeeded.
pub fn messages(command: Command) -> String {
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "command failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stderr).unwrap()
}

pub fn wait_until(what: &str, mut pred: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !pred() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn marker() -> String {
    format!("atuin-e2e-{}", atuin_common::utils::uuid_v7().as_simple())
}
