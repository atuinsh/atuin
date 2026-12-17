//! Handles an `atuin` without desktop capture that runs the helper as its external subcommand.
//!
//! Such an `atuin` runs `atuin-desktop-capture` from `PATH` for `atuin desktop-capture ...`. For
//! example, a mainline `atuin` that comes first on `PATH` runs the helper of a build with desktop
//! capture that comes later on `PATH`.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use atuin_common::dirs::try_home_dir;
use atuin_common::fs::same_file;
use atuin_common::homebrew;
use atuin_common::os::process::{current_exe, parent_exe};
use atuin_common::path::{DisplayRichExt as _, PathBufExt as _, RichDisplay};
use atuin_desktop_capture::link::process::COMMAND_VARIABLE;

/// The helper's commands that a user runs, which `atuin desktop-capture` also has. Atuin runs
/// them with [`COMMAND_VARIABLE`] set.
const USER_COMMANDS: [&str; 2] = ["apps", "doctor"];

/// The helper's commands that Atuin runs for itself: the daemon runs `capture`, and setup runs
/// `access`.
const INTERNAL_COMMANDS: [&str; 3] = ["capture", "access", "help"];

/// The command that each login runs, which must never fail or print anything.
const LOGIN: &str = "login";

/// Takes over from the parser when an `atuin` without desktop capture ran the helper with `args`,
/// the arguments after the program name. Returns the exit code, or `None` to let the parser run.
///
/// `login` exits successfully at once and prints nothing. Another command that the helper doesn't
/// have, or a user command that an `atuin` ran without [`COMMAND_VARIABLE`], prints why it can't
/// run and how to fix `PATH`.
pub fn intercept(args: &[OsString]) -> Option<ExitCode> {
    match decide(
        args,
        Invocation {
            has_command_var: atuin_common::env::var_os(COMMAND_VARIABLE).is_some(),
            knows_parent: cfg!(unix),
        },
        parent_atuin,
        || atuin_common::executable::resolve_in_path(Path::new("atuin")).map(Into::into),
        sibling_atuin,
    ) {
        Decision::PassToParser => None,
        Decision::SilentSuccess => Some(ExitCode::SUCCESS),
        Decision::Explain(explanation) => {
            eprintln!("{explanation}");
            Some(ExitCode::FAILURE)
        }
    }
}

/// Environment context for [`decide`].
#[derive(Debug, Clone, Copy)]
struct Invocation {
    /// Whether [`COMMAND_VARIABLE`] is set, showing that Atuin with desktop capture ran the
    /// helper.
    has_command_var: bool,
    /// Whether this platform can inspect the parent process executable.
    knows_parent: bool,
}

/// How [`intercept`] handles an invocation.
enum Decision<'a> {
    PassToParser,
    SilentSuccess,
    Explain(Explanation<'a>),
}

/// Decides whether to intercept `args` before clap runs.
///
/// Calls `parent_atuin` at most once. On platforms where `invocation.knows_parent` is true,
/// unknown subcommands and [`USER_COMMANDS`] without [`COMMAND_VARIABLE`] are intercepted only
/// when the parent process is `atuin`, so direct invocations of the helper fall through to clap.
fn decide(
    args: &[OsString],
    invocation: Invocation,
    parent_atuin: impl FnOnce() -> Option<PathBuf>,
    path_atuin: impl FnOnce() -> Option<PathBuf>,
    ours: impl FnOnce() -> Option<PathBuf>,
) -> Decision<'_> {
    let Some(first) = args.first() else {
        return Decision::PassToParser;
    };
    if first == LOGIN {
        return Decision::SilentSuccess;
    }
    let first_str = first.to_str();
    let is_flag = first_str.is_some_and(|s| s.starts_with('-'));
    let is_internal = first_str.is_some_and(|s| INTERNAL_COMMANDS.contains(&s));
    if is_flag || is_internal {
        return Decision::PassToParser;
    }
    let is_user = first_str.is_some_and(|s| USER_COMMANDS.contains(&s));
    if is_user && invocation.has_command_var {
        return Decision::PassToParser;
    }
    let parent = parent_atuin();
    if parent.is_none() && (is_user || invocation.knows_parent) {
        return Decision::PassToParser;
    }
    let caller = parent.or_else(path_atuin);
    let ours = ours();
    if let (Some(caller_path), Some(ours_path)) = (&caller, &ours)
        && same_file(caller_path, ours_path)
    {
        return Decision::PassToParser;
    }
    Decision::Explain(Explanation {
        caller: caller.map(Caller::new),
        ours,
        args,
    })
}

/// The `atuin` that started this process, if an `atuin` did.
fn parent_atuin() -> Option<PathBuf> {
    let exe = parent_exe()?;
    is_atuin(&exe).then_some(exe)
}

/// Whether `exe` is named like Atuin's executable.
fn is_atuin(exe: &Path) -> bool {
    exe.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name == "atuin" || name == "atuin.exe")
}

/// The `atuin` next to this helper, which is the build that the helper belongs to.
fn sibling_atuin() -> Option<PathBuf> {
    let mut exe = current_exe().ok()?;
    if !exe.pop() {
        return None;
    }
    let atuin = exe.joined(if cfg!(windows) {
        "atuin.exe"
    } else {
        "atuin"
    });
    atuin.is_file().then_some(atuin)
}

/// Why the helper can't run what an `atuin` without desktop capture asked for, and how to fix
/// `PATH`.
struct Explanation<'a> {
    /// The `atuin` that ran the helper, or else the `atuin` on `PATH`.
    caller: Option<Caller>,
    /// The `atuin` with desktop capture, next to this helper.
    ours: Option<PathBuf>,
    /// The arguments of `atuin desktop-capture`.
    args: &'a [OsString],
}

/// An `atuin` without desktop capture.
struct Caller {
    path: PathBuf,
    /// The Homebrew formula that links [`Self::path`] into Homebrew's `bin`, if Homebrew does.
    brew_link: Option<String>,
}

impl Caller {
    fn new(path: PathBuf) -> Self {
        Self {
            brew_link: homebrew::linked_formula(&path),
            path,
        }
    }
}

impl fmt::Display for Explanation<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let home = try_home_dir().ok();
        let home = home.as_deref();
        write!(
            f,
            "error: `{}` needs an `atuin` with desktop capture, but ",
            command("atuin", self.args)
        )?;
        match &self.caller {
            Some(caller) => {
                writeln!(
                    f,
                    "`atuin` runs {}, which doesn't have desktop capture.",
                    shown(&caller.path, home)
                )?;
            }
            None => {
                writeln!(f, "the `atuin` that ran this command doesn't have desktop capture.")?;
            }
        }
        let Some(ours) = &self.ours else {
            return write!(
                f,
                "Put the directory of the `atuin` with desktop capture first on PATH, and then \
                 open a new terminal."
            );
        };
        write!(f, "The `atuin` with desktop capture is {}. To use it, ", shown(ours, home))?;
        match &self.caller {
            Some(Caller {
                brew_link: Some(formula),
                ..
            }) => write!(f, "run `brew unlink {formula}`, or ")?,
            Some(caller) => write!(f, "rename {}, or ", shown(&caller.path, home))?,
            None => {}
        }
        let dir = ours.parent().unwrap_or(ours);
        write!(
            f,
            "put {} first on PATH. Then open a new terminal, because a terminal that is already \
             open keeps its old PATH.",
            shown(dir, home)
        )?;
        if let Some(Caller {
            path,
            brew_link: Some(_),
        }) = &self.caller
        {
            write!(
                f,
                " `brew unlink` removes only the link {}, and Homebrew keeps the package \
                 installed.",
                shown(path, home)
            )?;
        }
        writeln!(f)?;
        let ours_str = ours.to_string_lossy();
        let quoted = shlex::try_quote(&ours_str).unwrap_or_default();
        write!(f, "Until then, run `{}`.", command(&quoted, self.args))
    }
}

/// Formats `<program> desktop-capture <args...>` lazily without allocating a `String`.
fn command<'a>(program: &'a str, args: &'a [OsString]) -> impl fmt::Display + 'a {
    fmt::from_fn(move |f| {
        write!(f, "{program} desktop-capture")?;
        for arg in args {
            let arg = arg.to_string_lossy();
            write!(f, " {}", shlex::try_quote(&arg).unwrap_or_default())?;
        }
        Ok(())
    })
}

/// `path` as the user would type it, with `~` for `home`.
fn shown<'a>(path: &'a Path, home: Option<&'a Path>) -> RichDisplay<'a> {
    home.map_or_else(|| path.display_rich(), |home| path.display_rich().tilde(home))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use clap::CommandFactory as _;
    use rstest::rstest;

    use super::*;

    fn args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// Every clap subcommand on [`crate::Cli`] must be classified in [`USER_COMMANDS`] or
    /// [`INTERNAL_COMMANDS`] so [`intercept`] cannot drift out of sync with the parser.
    #[rstest]
    fn every_cli_subcommand_is_classified() {
        let cmd = crate::Cli::command();
        let mut actual: Vec<&str> = cmd.get_subcommands().map(clap::Command::get_name).collect();
        actual.sort_unstable();
        let mut classified: Vec<&str> = USER_COMMANDS
            .iter()
            .chain(INTERNAL_COMMANDS.iter())
            .copied()
            .filter(|&name| name != "help")
            .collect();
        classified.sort_unstable();
        assert_eq!(actual, classified);
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Kind {
        Pass,
        SilentSuccess,
        Explain,
    }

    impl From<Decision<'_>> for Kind {
        fn from(decision: Decision<'_>) -> Self {
            match decision {
                Decision::PassToParser => Self::Pass,
                Decision::SilentSuccess => Self::SilentSuccess,
                Decision::Explain(_) => Self::Explain,
            }
        }
    }

    /// Direct helper invocations without an `atuin` parent on Unix fall through to clap.
    /// Invocations from an `atuin` without desktop capture are intercepted.
    #[rstest]
    #[case::login(&["login", "--shell", "zsh"], false, true, None, Kind::SilentSuccess)]
    #[case::direct_typo_passes_to_clap(&["setup"], false, true, None, Kind::Pass)]
    #[case::direct_status_passes_to_clap(&["status"], false, true, None, Kind::Pass)]
    #[case::bare_atuin_status_explains(&["status"], false, true, Some("/opt/released/atuin"), Kind::Explain)]
    #[case::bare_atuin_apps_without_var_explains(&["apps"], false, true, Some("/opt/released/atuin"), Kind::Explain)]
    #[case::atuin_apps_with_var_passes(&["apps"], true, true, Some("/opt/released/atuin"), Kind::Pass)]
    #[case::direct_apps_passes(&["apps"], false, true, None, Kind::Pass)]
    #[case::direct_doctor_passes(&["doctor"], false, true, None, Kind::Pass)]
    #[case::capture_passes(&["capture"], false, true, Some("/opt/released/atuin"), Kind::Pass)]
    #[case::access_passes(&["access", "check"], false, true, Some("/opt/released/atuin"), Kind::Pass)]
    #[case::help_flag_passes(&["--help"], false, true, Some("/opt/released/atuin"), Kind::Pass)]
    #[case::nothing_passes(&[], false, true, Some("/opt/released/atuin"), Kind::Pass)]
    #[case::non_unix_unknown_falls_back_to_path(&["status"], false, false, None, Kind::Explain)]
    fn decides_when_to_intercept(
        #[case] given: &[&str],
        #[case] has_command_var: bool,
        #[case] knows_parent: bool,
        #[case] parent: Option<&str>,
        #[case] expected: Kind,
    ) {
        let given = args(given);
        let parent_calls = Cell::new(0usize);
        let decision = decide(
            &given,
            Invocation {
                has_command_var,
                knows_parent,
            },
            || {
                parent_calls.set(parent_calls.get() + 1);
                parent.map(PathBuf::from)
            },
            || Some(PathBuf::from("/opt/released/atuin")),
            || Some(PathBuf::from("/opt/preview/atuin")),
        );
        assert_eq!(Kind::from(decision), expected);
        assert!(parent_calls.get() <= 1, "parent_atuin called {} times", parent_calls.get());
    }

    /// When the caller and the sibling `atuin` resolve to the same file, interception does not
    /// fire and never advises renaming the working `atuin`.
    #[rstest]
    fn same_file_as_sibling_passes_to_parser() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("atuin");
        std::fs::write(&binary, "").unwrap();
        #[cfg(unix)]
        let link = {
            let link = dir.path().join("atuin-link");
            std::os::unix::fs::symlink(&binary, &link).unwrap();
            link
        };
        #[cfg(not(unix))]
        let link = binary.clone();

        let given = args(&["status"]);
        let decision = decide(
            &given,
            Invocation {
                has_command_var: false,
                knows_parent: true,
            },
            || Some(link),
            || None,
            || Some(binary),
        );
        assert_eq!(Kind::from(decision), Kind::Pass);
    }

    #[rstest]
    #[case::atuin("/home/u/.atuin/bin/atuin", true)]
    #[case::exe("/home/u/.atuin/bin/atuin.exe", true)]
    #[case::shell("/bin/zsh", false)]
    #[case::helper("/home/u/.cargo/bin/atuin-desktop-capture", false)]
    fn knows_an_atuin_parent(#[case] exe: &str, #[case] expected: bool) {
        assert_eq!(is_atuin(Path::new(exe)), expected);
    }

    /// The fix for Homebrew's `atuin` is `brew unlink`, which keeps the package.
    #[rstest]
    #[case::released(
        Some("/opt/released/atuin"),
        None,
        "error: `atuin desktop-capture log --limit 5` needs an `atuin` with desktop capture, but \
         `atuin` runs /opt/released/atuin, which doesn't have desktop capture.\nThe `atuin` with \
         desktop capture is /opt/preview/atuin. To use it, rename /opt/released/atuin, or put \
         /opt/preview first on PATH. Then open a new terminal, because a terminal that is already \
         open keeps its old PATH.\nUntil then, run `/opt/preview/atuin desktop-capture log \
         --limit 5`."
    )]
    #[case::homebrew(
        Some("/opt/homebrew/bin/atuin"),
        Some("atuin"),
        "error: `atuin desktop-capture log --limit 5` needs an `atuin` with desktop capture, but \
         `atuin` runs /opt/homebrew/bin/atuin, which doesn't have desktop capture.\nThe `atuin` \
         with desktop capture is /opt/preview/atuin. To use it, run `brew unlink atuin`, or put \
         /opt/preview first on PATH. Then open a new terminal, because a terminal that is already \
         open keeps its old PATH. `brew unlink` removes only the link /opt/homebrew/bin/atuin, \
         and Homebrew keeps the package installed.\nUntil then, run `/opt/preview/atuin \
         desktop-capture log --limit 5`."
    )]
    #[case::unknown_caller(
        None,
        None,
        "error: `atuin desktop-capture log --limit 5` needs an `atuin` with desktop capture, but \
         the `atuin` that ran this command doesn't have desktop capture.\nThe `atuin` with \
         desktop capture is /opt/preview/atuin. To use it, put /opt/preview first on PATH. Then \
         open a new terminal, because a terminal that is already open keeps its old PATH.\nUntil \
         then, run `/opt/preview/atuin desktop-capture log --limit 5`."
    )]
    fn says_which_atuin_to_run_and_how_to_fix_path(
        #[case] caller: Option<&str>,
        #[case] brew_link: Option<&str>,
        #[case] expected: &str,
    ) {
        let given = args(&["log", "--limit", "5"]);
        let explanation = Explanation {
            caller: caller.map(|path| Caller {
                path: PathBuf::from(path),
                brew_link: brew_link.map(str::to_owned),
            }),
            ours: Some(PathBuf::from("/opt/preview/atuin")),
            args: &given,
        };
        assert_eq!(explanation.to_string(), expected);
    }
}
