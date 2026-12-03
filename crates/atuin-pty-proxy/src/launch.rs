//! How a shell was started: the program, arguments and environment the kernel recorded when its
//! process last exec'd.
//!
//! `atuin pty-proxy` takes over the process of the shell that sourced its init, then starts a new
//! shell under its pty. Started from the old shell's current environment, that new shell misses
//! whatever the terminal injected at launch and the old shell's startup files used up: Ghostty and
//! kitty point zsh at a `ZDOTDIR` of their own, and start bash with `--posix` and an `ENV` script,
//! and each puts the variable back before loading the user's config. The kernel keeps the
//! original record until the process execs again. The init reads it with
//! `atuin __internal pty-proxy-active --launch-of $$` before its `exec`, and hands it down in
//! [`LAUNCH_VAR`].
//!
//! Either way that falls short, the proxy starts the shell from its current environment, as it
//! would with no launch at all. A launch that can't be read gets no line in the answer, and the
//! reason goes to stderr, which the init discards. A launch that can't be replayed is logged at
//! debug level. Both stay quiet because macOS's own shells never have a readable launch.
//!
//! The encoding is NUL-separated fields -- process id, argument count, program, arguments, then
//! environment entries -- in standard base64, so it fits in a shell variable.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::num::NonZeroUsize;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use portable_pty::CommandBuilder;

/// The environment variable that hands a shell's launch to the proxy replacing it.
pub const LAUNCH_VAR: &str = "ATUIN_PTY_PROXY_LAUNCH";

/// The most bytes an encoded launch may take.
///
/// It rides in [`LAUNCH_VAR`] beside the environment it encodes, and an `exec` refused for too big
/// an environment ends a shell still reading its rc. Linux refuses any one entry over 128 KiB, and
/// macOS refuses over 1 MiB in all.
const MAX_ENCODED_BYTES: usize = 64 * 1024;

/// The program, arguments and environment a process was started with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellLaunch {
    /// The process it was read from. `exec` keeps the id, so the proxy can tell its own shell's
    /// launch from one it inherited.
    pid: u32,
    /// The program the kernel ran.
    exe: PathBuf,
    /// The argument vector, `argv[0]` included; never empty.
    argv: Vec<OsString>,
    /// `KEY=VALUE` entries, in the order the kernel recorded them.
    env: Vec<OsString>,
}

/// Errors returned by [`ShellLaunch::of_process`].
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReadLaunchError {
    #[error("process {0} isn't running")]
    NotRunning(u32),
    #[error("the program process {0} runs can't be read")]
    NoProgram(u32),
    #[error("the arguments of process {0} can't be read")]
    NoArguments(u32),
    #[error("the environment of process {0} can't be read")]
    NoEnvironment(u32),
    #[error(
        "macOS keeps the environment of {} from other programs; a shell installed another way, \
         such as Homebrew's, can be read",
        .0.display()
    )]
    WithheldByMacos(PathBuf),
}

/// Error returned by [`ShellLaunch::encode`].
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("the launch takes {0} bytes encoded, over the {MAX_ENCODED_BYTES} that can be handed down")]
pub struct LaunchTooLarge(usize);

/// Errors returned by [`ShellLaunch::decode`].
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecodeLaunchError {
    #[error("the launch isn't base64: {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("the launch ends before its {0}")]
    Missing(LaunchField),
    #[error("the launch's {0} isn't a valid number")]
    Malformed(LaunchField),
}

/// A field of an encoded [`ShellLaunch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchField {
    Pid,
    ArgCount,
    Exe,
    /// The argument at this index of argv.
    Arg(usize),
}

/// Why a launch handed down in [`LAUNCH_VAR`] isn't replayed.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum UnreplayableLaunch {
    #[error(transparent)]
    Decode(#[from] DecodeLaunchError),
    #[error("it was read from process {0}, not this one")]
    OtherProcess(u32),
    #[error("{} no longer exists", .0.display())]
    MissingStartupPath(PathBuf),
}

impl ShellLaunch {
    /// Read how process `pid` was last started.
    ///
    /// # Errors
    ///
    /// If the process isn't running, or any part of its launch can't be read.
    pub fn of_process(pid: u32) -> Result<Self, ReadLaunchError> {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

        let sys_pid = Pid::from_u32(pid);
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[sys_pid]),
            true,
            ProcessRefreshKind::nothing()
                .with_exe(UpdateKind::Always)
                .with_cmd(UpdateKind::Always)
                .with_environ(UpdateKind::Always),
        );
        let process = system.process(sys_pid).ok_or(ReadLaunchError::NotRunning(pid))?;
        let exe = process.exe().ok_or(ReadLaunchError::NoProgram(pid))?;
        if process.cmd().is_empty() {
            return Err(ReadLaunchError::NoArguments(pid));
        }
        // An empty environment is far likelier unreadable than real, and replaying it would start
        // a shell without `HOME` or `PATH`. macOS hands only root the environment of its own
        // programs, `/bin/zsh` and `/bin/bash` among them, though it hands over their arguments.
        if process.environ().is_empty() {
            return Err(if cfg!(target_os = "macos") {
                ReadLaunchError::WithheldByMacos(exe.to_path_buf())
            } else {
                ReadLaunchError::NoEnvironment(pid)
            });
        }

        Ok(Self {
            pid,
            exe: exe.to_path_buf(),
            argv: process.cmd().to_vec(),
            env: process.environ().to_vec(),
        })
    }

    /// Encode the launch for `ATUIN_PTY_PROXY_LAUNCH`, which hands it to the proxy.
    ///
    /// # Errors
    ///
    /// If the encoding is too large to hand down safely.
    pub fn encode(&self) -> Result<String, LaunchTooLarge> {
        let counts = [self.pid.to_string(), self.argv.len().to_string()];
        let fields: Vec<&[u8]> = counts
            .iter()
            .map(String::as_bytes)
            .chain([self.exe.as_os_str().as_bytes()])
            .chain(self.argv.iter().chain(&self.env).map(|field| field.as_bytes()))
            .collect();
        let encoded = STANDARD.encode(fields.join(&0));
        if encoded.len() > MAX_ENCODED_BYTES {
            return Err(LaunchTooLarge(encoded.len()));
        }
        Ok(encoded)
    }

    /// Decode a launch that [`Self::encode`] produced.
    ///
    /// # Errors
    ///
    /// If `encoded` isn't base64, or doesn't hold every field of a launch.
    pub fn decode(encoded: &str) -> Result<Self, DecodeLaunchError> {
        let raw = STANDARD.decode(encoded)?;
        let mut fields = raw.split(|&byte| byte == 0);
        let pid = LaunchField::Pid.parse(fields.next())?;
        let argc: NonZeroUsize = LaunchField::ArgCount.parse(fields.next())?;
        let exe = fields.next().ok_or(DecodeLaunchError::Missing(LaunchField::Exe))?;
        let argv = (0..argc.get())
            .map(|i| fields.next().ok_or(DecodeLaunchError::Missing(LaunchField::Arg(i))))
            .map(|field| field.map(|field| OsString::from_vec(field.to_vec())))
            .collect::<Result<_, _>>()?;

        Ok(Self {
            pid,
            exe: PathBuf::from(OsString::from_vec(exe.to_vec())),
            argv,
            env: fields.map(|field| OsString::from_vec(field.to_vec())).collect(),
        })
    }

    /// The launch the init handed this process in [`LAUNCH_VAR`], if it can be replayed here.
    pub(crate) fn handed_down() -> Option<Self> {
        let encoded = atuin_common::env::var(LAUNCH_VAR).ok().filter(|value| !value.is_empty())?;
        Self::replayable_in(&encoded, std::process::id())
            .inspect_err(|err| {
                tracing::debug!(%err, "starting the shell from its current environment");
            })
            .ok()
    }

    /// Decode a launch handed to process `pid`, if it can be replayed there.
    ///
    /// Only a launch read from that very process counts, since `exec` keeps its id: one inherited
    /// from further up belongs to another shell.
    fn replayable_in(encoded: &str, pid: u32) -> Result<Self, UnreplayableLaunch> {
        let launch = Self::decode(encoded)?;
        if launch.pid != pid {
            return Err(UnreplayableLaunch::OtherProcess(launch.pid));
        }
        if let Some(path) = launch.missing_startup_path() {
            return Err(UnreplayableLaunch::MissingStartupPath(path.to_path_buf()));
        }
        Ok(launch)
    }

    /// The program, or a file or directory the shell loads its startup files from, that no longer
    /// exists, if any.
    ///
    /// A terminal may delete a bootstrap once the shell has read it, and a shell replayed without
    /// it would load no config at all. Paths in the environment and arguments count only when
    /// absolute: a relative one depends on a directory that may have changed since.
    fn missing_startup_path(&self) -> Option<&Path> {
        if !self.exe.is_file() {
            return Some(&self.exe);
        }
        let rcfiles = self.argv.windows(2).filter_map(|pair| match pair {
            [flag, file] if flag == "--rcfile" || flag == "--init-file" => Some(file.as_os_str()),
            _ => None,
        });
        let missing_file = self
            .var("ENV")
            .into_iter()
            .chain(rcfiles)
            .map(Path::new)
            .find(|file| file.is_absolute() && !file.is_file());
        missing_file.or_else(|| {
            self.var("ZDOTDIR").map(Path::new).filter(|dir| dir.is_absolute() && !dir.is_dir())
        })
    }

    /// The command that starts the shell again the way it was first started.
    ///
    /// portable-pty runs `argv[0]` as the program and can't set it apart, so the program's path
    /// takes its place, and the leading `-` that marks a login shell becomes `--login`.
    pub(crate) fn command(&self) -> CommandBuilder {
        let login = self.argv.first().is_some_and(|arg0| arg0.as_bytes().starts_with(b"-"));
        let argv = std::iter::once(self.exe.clone().into_os_string())
            .chain(login.then(|| "--login".into()))
            .chain(self.argv.iter().skip(1).cloned())
            .collect();
        let mut cmd = CommandBuilder::from_argv(argv);
        cmd.env_clear();
        for (key, value) in self.vars() {
            cmd.env(key, value);
        }
        cmd
    }

    /// The variables of the environment, in the order the kernel recorded them.
    fn vars(&self) -> impl Iterator<Item = (&OsStr, &OsStr)> {
        self.env.iter().filter_map(|entry| {
            let bytes = entry.as_bytes();
            // A name is never empty, so the `=` that ends it is never the first byte.
            let (name, value) = bytes.split_at(bytes.iter().skip(1).position(|&b| b == b'=')? + 1);
            Some((OsStr::from_bytes(name), OsStr::from_bytes(value.strip_prefix(b"=")?)))
        })
    }

    /// The value of variable `key`, as `getenv` would find it.
    fn var(&self, key: &str) -> Option<&OsStr> {
        self.vars().find_map(|(name, value)| (name == key).then_some(value))
    }
}

impl LaunchField {
    /// Parse this field's number from `field`, which is [`None`] past the end of the launch.
    fn parse<T: FromStr>(self, field: Option<&[u8]>) -> Result<T, DecodeLaunchError> {
        let field = field.ok_or(DecodeLaunchError::Missing(self))?;
        std::str::from_utf8(field)
            .ok()
            .and_then(|field| field.parse().ok())
            .ok_or(DecodeLaunchError::Malformed(self))
    }
}

impl fmt::Display for LaunchField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pid => f.write_str("process id"),
            Self::ArgCount => f.write_str("argument count"),
            Self::Exe => f.write_str("program"),
            Self::Arg(index) => write!(f, "argument {index}"),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions")]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStringExt as _;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::{Path, PathBuf};

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use proptest::prelude::*;
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::{
        DecodeLaunchError, LaunchField, LaunchTooLarge, MAX_ENCODED_BYTES, ReadLaunchError,
        ShellLaunch, UnreplayableLaunch,
    };

    const PID: u32 = 4242;

    /// A home with a shell's startup files in it, removed on drop.
    struct Home(TempDir);

    impl Home {
        fn path(&self, name: &str) -> PathBuf {
            self.0.path().join(name)
        }

        /// A zsh launch whose program and startup files all exist, with `extra` appended to argv.
        fn launch(&self, extra: &[&str]) -> ShellLaunch {
            let zdotdir = self.path("zdotdir");
            let env = self.path("env.sh");
            ShellLaunch {
                pid: PID,
                exe: std::env::current_exe().unwrap(),
                argv: std::iter::once(&"-zsh").chain(extra).map(OsString::from).collect(),
                env: [format!("ZDOTDIR={}", zdotdir.display()), format!("ENV={}", env.display())]
                    .into_iter()
                    .map(OsString::from)
                    .collect(),
            }
        }
    }

    #[fixture]
    fn home() -> Home {
        let home = Home(tempfile::tempdir().unwrap());
        std::fs::create_dir(home.path("zdotdir")).unwrap();
        for file in ["env.sh", "rc.bash"] {
            std::fs::write(home.path(file), "").unwrap();
        }
        home
    }

    fn field() -> impl Strategy<Value = OsString> {
        prop::collection::vec(1u8..=u8::MAX, 0..12).prop_map(OsString::from_vec)
    }

    prop_compose! {
        fn any_launch()(
            pid in any::<u32>(),
            exe in field(),
            argv in prop::collection::vec(field(), 1..5),
            env in prop::collection::vec(field(), 0..5),
        ) -> ShellLaunch {
            ShellLaunch { pid, exe: exe.into(), argv, env }
        }
    }

    proptest! {
        #[test]
        fn a_launch_decodes_to_what_was_encoded(launch in any_launch()) {
            prop_assert_eq!(ShellLaunch::decode(&launch.encode().unwrap()), Ok(launch));
        }
    }

    #[rstest]
    #[case::empty(b"", DecodeLaunchError::Malformed(LaunchField::Pid))]
    #[case::pid_not_a_number(
        b"me\x001\x00/bin/sh\x00sh",
        DecodeLaunchError::Malformed(LaunchField::Pid)
    )]
    #[case::pid_only(b"42", DecodeLaunchError::Missing(LaunchField::ArgCount))]
    #[case::no_arguments(
        b"42\x000\x00/bin/sh",
        DecodeLaunchError::Malformed(LaunchField::ArgCount)
    )]
    #[case::count_not_a_number(
        b"42\x00two\x00/bin/sh",
        DecodeLaunchError::Malformed(LaunchField::ArgCount)
    )]
    #[case::no_program(b"42\x001", DecodeLaunchError::Missing(LaunchField::Exe))]
    #[case::fewer_arguments_than_counted(
        b"42\x002\x00/bin/sh\x00sh",
        DecodeLaunchError::Missing(LaunchField::Arg(1))
    )]
    fn decode_names_the_field_it_could_not_read(
        #[case] raw: &[u8],
        #[case] expected: DecodeLaunchError,
    ) {
        assert_eq!(ShellLaunch::decode(&STANDARD.encode(raw)), Err(expected));
    }

    #[rstest]
    fn decode_refuses_what_is_not_base64() {
        assert!(matches!(ShellLaunch::decode("not base64!"), Err(DecodeLaunchError::Base64(_))));
    }

    #[rstest]
    fn encode_refuses_a_launch_too_large_to_hand_down(home: Home) {
        let mut launch = home.launch(&[]);
        launch.env.push(OsString::from(format!("HUGE={}", "x".repeat(MAX_ENCODED_BYTES))));

        assert!(matches!(launch.encode(), Err(LaunchTooLarge(len)) if len > MAX_ENCODED_BYTES));
    }

    #[rstest]
    fn of_process_reads_how_this_process_was_started() {
        let launch = ShellLaunch::of_process(std::process::id()).unwrap();

        assert_eq!(launch.argv, std::env::args_os().collect::<Vec<_>>());
        let identity = |path: &Path| {
            let meta = std::fs::metadata(path).unwrap();
            (meta.dev(), meta.ino())
        };
        assert_eq!(identity(&launch.exe), identity(&std::env::current_exe().unwrap()));
        // Cargo starts every test binary with the package's name in its environment.
        assert_eq!(launch.var("CARGO_PKG_NAME"), Some(OsStr::new("atuin-pty-proxy")));
    }

    #[rstest]
    fn of_process_refuses_a_process_that_has_exited() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();

        assert_eq!(ShellLaunch::of_process(pid), Err(ReadLaunchError::NotRunning(pid)));
    }

    #[rstest]
    fn a_launch_whose_startup_files_exist_is_replayable(home: Home) {
        let launch = home.launch(&["--rcfile", home.path("rc.bash").to_str().unwrap()]);

        assert_eq!(ShellLaunch::replayable_in(&launch.encode().unwrap(), PID), Ok(launch));
    }

    #[rstest]
    fn a_launch_read_from_another_process_is_not_replayed(home: Home) {
        let encoded = home.launch(&[]).encode().unwrap();

        assert_eq!(
            ShellLaunch::replayable_in(&encoded, PID + 1),
            Err(UnreplayableLaunch::OtherProcess(PID))
        );
    }

    /// How a launch can name a startup path that its terminal has since removed.
    #[derive(Clone, Copy, Debug)]
    enum Removed {
        Program,
        Zdotdir,
        Env,
        RcFile,
        InitFile,
    }

    impl Removed {
        /// A launch from `home` that names the removed path, and that path.
        fn launch(self, home: &Home) -> (ShellLaunch, PathBuf) {
            let gone = home.path("gone");
            let mut launch = match self {
                Self::RcFile => home.launch(&["--rcfile", gone.to_str().unwrap()]),
                Self::InitFile => home.launch(&["--init-file", gone.to_str().unwrap()]),
                Self::Program | Self::Zdotdir | Self::Env => home.launch(&[]),
            };
            match self {
                Self::Program => launch.exe.clone_from(&gone),
                Self::Zdotdir => launch.env[0] = format!("ZDOTDIR={}", gone.display()).into(),
                Self::Env => launch.env[1] = format!("ENV={}", gone.display()).into(),
                Self::RcFile | Self::InitFile => {}
            }
            (launch, gone)
        }
    }

    #[rstest]
    fn a_launch_naming_a_removed_startup_path_is_not_replayed(
        home: Home,
        #[values(
            Removed::Program,
            Removed::Zdotdir,
            Removed::Env,
            Removed::RcFile,
            Removed::InitFile
        )]
        removed: Removed,
    ) {
        let (launch, gone) = removed.launch(&home);

        assert_eq!(
            ShellLaunch::replayable_in(&launch.encode().unwrap(), PID),
            Err(UnreplayableLaunch::MissingStartupPath(gone))
        );
    }

    #[rstest]
    fn relative_startup_paths_do_not_stop_a_replay(home: Home) {
        // Bash expands `ENV` before reading it, and a relative path depended on a directory that
        // may have changed since, so neither can be checked here.
        let mut launch = home.launch(&["--rcfile", "missing/rc.bash"]);
        launch.env[1] = OsString::from("ENV=$HOME/.shrc");

        assert_eq!(ShellLaunch::replayable_in(&launch.encode().unwrap(), PID), Ok(launch));
    }

    #[rstest]
    #[case::login(&["-zsh", "-i"], &["--login", "-i"])]
    #[case::login_by_path(&["-/bin/zsh"], &["--login"])]
    #[case::not_login(&["bash", "--posix", "-i"], &["--posix", "-i"])]
    fn command_runs_the_program_with_its_arguments(
        home: Home,
        #[case] argv: &[&str],
        #[case] expected_args: &[&str],
    ) {
        let mut launch = home.launch(&[]);
        launch.argv = argv.iter().map(OsString::from).collect();

        let cmd = launch.command();

        let expected: Vec<OsString> = std::iter::once(launch.exe.as_os_str())
            .chain(expected_args.iter().map(OsStr::new))
            .map(OsStr::to_os_string)
            .collect();
        assert_eq!(cmd.get_argv(), &expected);
    }

    #[rstest]
    fn command_has_only_the_environment_the_shell_started_with(home: Home) {
        let launch = home.launch(&[]);

        let cmd = launch.command();

        let zdotdir = home.path("zdotdir");
        assert_eq!(cmd.get_env("ZDOTDIR"), Some(zdotdir.as_os_str()));
        // This process has it; the shell started without it.
        assert_eq!(cmd.get_env("CARGO_PKG_NAME"), None);
    }

    #[rstest]
    #[case::plain(&["A=1"], "A", Some("1"))]
    #[case::value_with_equals(&["A=b=c"], "A", Some("b=c"))]
    #[case::empty_value(&["A="], "A", Some(""))]
    #[case::first_of_duplicates(&["A=1", "A=2"], "A", Some("1"))]
    #[case::no_equals(&["A"], "A", None)]
    #[case::no_name(&["=A=1"], "", None)]
    #[case::prefix_of_another(&["AB=1"], "A", None)]
    fn var_finds_what_getenv_would(
        #[case] env: &[&str],
        #[case] key: &str,
        #[case] expected: Option<&str>,
    ) {
        let launch = ShellLaunch {
            pid: PID,
            exe: PathBuf::from("/bin/sh"),
            argv: vec![OsString::from("sh")],
            env: env.iter().map(OsString::from).collect(),
        };

        assert_eq!(launch.var(key), expected.map(OsStr::new));
    }
}
