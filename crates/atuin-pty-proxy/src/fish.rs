//! Detection of `fish` invocations whose arguments `exec atuin pty-proxy` would drop.
//!
//! The Bash and Zsh preamble makes the same check in shell script. Fish doesn't expose `-c`, `-C`,
//! or a script path to its config, so the check reads the arguments of the `fish` process instead.

use std::ffi::OsStr;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Check whether the parent process is `fish` and will run code from its command line.
///
/// That code comes from `-c`, `-C`, or a script path. Fish runs config files before that code, so
/// a proxy that the config spawns would replace `fish` before the code gets a chance to run.
#[must_use]
pub fn parent_runs_code_from_args() -> bool {
    let pid = Pid::from_u32(std::os::unix::process::parent_id());
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        false,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );

    system.process(pid).is_some_and(|process| {
        let argv = process.cmd();
        let named_fish = is_fish(process.name()) || argv.first().is_some_and(|arg0| is_fish(arg0));
        named_fish && argv_runs_code(argv)
    })
}

/// Check whether `program` names `fish`, either as a path or as a login shell's `-fish`.
fn is_fish(program: &OsStr) -> bool {
    let base = program.as_encoded_bytes().rsplit(|&byte| byte == b'/').next().unwrap_or_default();
    base.strip_prefix(b"-").unwrap_or(base) == b"fish"
}

/// Check whether `fish` would run code from the command line `argv`, which includes `argv[0]`.
///
/// The parsing follows fish's own `getopt` rules, so option values never count as script paths.
fn argv_runs_code<I>(argv: I) -> bool
where
    I: IntoIterator,
    I::Item: AsRef<OsStr>,
{
    let mut args = argv.into_iter().skip(1);
    while let Some(arg) = args.next() {
        let effect = match arg.as_ref().as_encoded_bytes() {
            // Fish stops parsing options at the first operand, which is the script path. Fish reads
            // a script named `-` from a file of that name, so `-` counts as a script path too.
            b"--" => return args.next().is_some(),
            [b'-', b'-', long @ ..] => long_option_effect(long),
            [b'-', shorts @ ..] if !shorts.is_empty() => short_options_effect(shorts),
            _ => return true,
        };

        match effect {
            ArgEffect::RunsCode => return true,
            ArgEffect::ConsumesNextArg => {
                let _ = args.next();
            }
            ArgEffect::Complete => {}
        }
    }
    false
}

/// What an option argument means for the arguments that follow it.
enum ArgEffect {
    /// The option makes fish run code from the command line.
    RunsCode,
    /// The option's value is the next argument.
    ConsumesNextArg,
    /// The argument holds everything that the option needs.
    Complete,
}

/// The effect of `--<long>` or `--<long>=<value>`.
fn long_option_effect(long: &[u8]) -> ArgEffect {
    let (name, attached_value) = match long.iter().position(|&byte| byte == b'=') {
        Some(eq) => (&long[..eq], true),
        None => (long, false),
    };

    match FishOption::by_long_name(name).map(|option| option.kind) {
        Some(OptionKind::RunsCode) => ArgEffect::RunsCode,
        Some(OptionKind::TakesValue) if !attached_value => ArgEffect::ConsumesNextArg,
        Some(OptionKind::TakesValue | OptionKind::Flag) | None => ArgEffect::Complete,
    }
}

/// The effect of `-<shorts>`, a group of one or more short options.
fn short_options_effect(shorts: &[u8]) -> ArgEffect {
    for (i, &short) in shorts.iter().enumerate() {
        match FishOption::by_short_name(short).map(|option| option.kind) {
            Some(OptionKind::RunsCode) => return ArgEffect::RunsCode,
            // The rest of the group, if any, is the option's value.
            Some(OptionKind::TakesValue) if i + 1 == shorts.len() => {
                return ArgEffect::ConsumesNextArg;
            }
            Some(OptionKind::TakesValue) => return ArgEffect::Complete,
            Some(OptionKind::Flag) | None => {}
        }
    }
    ArgEffect::Complete
}

#[derive(Clone, Copy)]
enum OptionKind {
    Flag,
    TakesValue,
    /// The option takes a value, which is code that fish will run.
    RunsCode,
}

/// An option that `fish` accepts on its command line.
struct FishOption {
    long: &'static str,
    short: Option<u8>,
    kind: OptionKind,
}

impl FishOption {
    const ALL: &[Self] = &[
        Self::new("command", Some(b'c'), OptionKind::RunsCode),
        Self::new("init-command", Some(b'C'), OptionKind::RunsCode),
        Self::new("debug", Some(b'd'), OptionKind::TakesValue),
        Self::new("debug-output", Some(b'o'), OptionKind::TakesValue),
        Self::new("debug-stack-frames", Some(b'D'), OptionKind::TakesValue),
        Self::new("features", Some(b'f'), OptionKind::TakesValue),
        Self::new("help", Some(b'h'), OptionKind::Flag),
        Self::new("interactive", Some(b'i'), OptionKind::Flag),
        Self::new("login", Some(b'l'), OptionKind::Flag),
        Self::new("no-config", Some(b'N'), OptionKind::Flag),
        Self::new("no-execute", Some(b'n'), OptionKind::Flag),
        Self::new("print-debug-categories", None, OptionKind::Flag),
        Self::new("print-rusage-self", None, OptionKind::Flag),
        Self::new("private", Some(b'P'), OptionKind::Flag),
        Self::new("profile", Some(b'p'), OptionKind::TakesValue),
        Self::new("profile-startup", None, OptionKind::TakesValue),
        Self::new("version", Some(b'v'), OptionKind::Flag),
    ];

    const fn new(long: &'static str, short: Option<u8>, kind: OptionKind) -> Self {
        Self { long, short, kind }
    }

    fn by_short_name(short: u8) -> Option<&'static Self> {
        Self::ALL.iter().find(|option| option.short == Some(short))
    }

    /// Find the option that `name` spells out in full, or else the one option that `name`
    /// abbreviates.
    ///
    /// Fish accepts any unambiguous abbreviation of a long option. For example, `--init` means
    /// `--init-command`.
    fn by_long_name(name: &[u8]) -> Option<&'static Self> {
        if let Some(exact) = Self::ALL.iter().find(|option| option.long.as_bytes() == name) {
            return Some(exact);
        }

        let mut abbreviated =
            Self::ALL.iter().filter(|option| option.long.as_bytes().starts_with(name));
        let first = abbreviated.next()?;
        abbreviated.next().is_none().then_some(first)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::bare("fish", true)]
    #[case::login_dash("-fish", true)]
    #[case::full_path("/opt/homebrew/bin/fish", true)]
    #[case::other_shell("/bin/bash", false)]
    #[case::fish_prefix("fishy", false)]
    #[case::fish_directory("/fish/bash", false)]
    fn recognizes_fish(#[case] program: &str, #[case] expected: bool) {
        assert_eq!(is_fish(OsStr::new(program)), expected);
    }

    #[rstest]
    #[case::bare(&["fish"], false)]
    #[case::interactive_login(&["/opt/homebrew/bin/fish", "-l", "-i"], false)]
    #[case::long_flags(&["fish", "--login", "--interactive", "--no-config"], false)]
    #[case::bundled_flags(&["fish", "-liN"], false)]
    #[case::double_dash_only(&["fish", "--"], false)]
    #[case::short_debug_value(&["fish", "-d", "all", "-i"], false)]
    #[case::short_debug_attached_value(&["fish", "-dall", "-i"], false)]
    #[case::bundled_debug_value(&["fish", "-ld", "all", "-i"], false)]
    #[case::debug_value_looks_like_option(&["fish", "-d", "-c"], false)]
    #[case::debug_attached_value_looks_like_option(&["fish", "-dc"], false)]
    #[case::long_debug_value(&["fish", "--debug", "-c", "-i"], false)]
    #[case::long_debug_attached_value(&["fish", "--debug=all", "-i"], false)]
    #[case::long_debug_output_value(&["fish", "--debug-output", "log", "-i"], false)]
    #[case::abbreviated_debug_output_value(&["fish", "--debug-o", "log", "-i"], false)]
    #[case::stack_frames_value(&["fish", "-D", "1", "-i"], false)]
    #[case::profile_startup_value(&["fish", "--profile-startup", "out", "-i"], false)]
    #[case::unknown_long_option(&["fish", "--bogus", "-i"], false)]
    #[case::init_command_short(&["fish", "-l", "-i", "-C", "echo INIT_RAN"], true)]
    #[case::init_command_bundled(&["fish", "-liC", "echo INIT_RAN"], true)]
    #[case::init_command_attached(&["fish", "-Cecho"], true)]
    #[case::init_command_long(&["fish", "-i", "--init-command", "echo INIT_RAN"], true)]
    #[case::init_command_long_eq(&["fish", "-i", "--init-command=echo INIT_RAN"], true)]
    #[case::init_command_abbreviated(&["fish", "-i", "--init", "echo INIT_RAN"], true)]
    #[case::command_short(&["fish", "-i", "-c", "echo RAN"], true)]
    #[case::command_bundled(&["fish", "-ic", "echo RAN"], true)]
    #[case::command_long(&["fish", "-i", "--command", "echo RAN"], true)]
    #[case::command_long_eq(&["fish", "-i", "--command=echo RAN"], true)]
    #[case::command_abbreviated(&["fish", "-i", "--comm", "echo RAN"], true)]
    #[case::script(&["fish", "-i", "script.fish"], true)]
    #[case::script_after_private(&["fish", "-P", "script.fish"], true)]
    #[case::script_after_debug_value(&["fish", "-d", "all", "script.fish"], true)]
    #[case::script_after_double_dash(&["fish", "-i", "--", "-script.fish"], true)]
    #[case::script_named_dash(&["fish", "-i", "-"], true)]
    #[case::script_named_dash_after_double_dash(&["fish", "--", "-"], true)]
    fn detects_code_from_args(#[case] argv: &[&str], #[case] expected: bool) {
        assert_eq!(argv_runs_code(argv), expected);
    }

    #[rstest]
    fn treats_non_utf8_operand_as_script() {
        use std::os::unix::ffi::OsStrExt as _;

        assert!(argv_runs_code([OsStr::new("fish"), OsStr::from_bytes(b"\xff.fish")]));
    }
}
