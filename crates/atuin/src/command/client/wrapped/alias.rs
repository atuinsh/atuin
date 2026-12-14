//! The alias that fixes the viewer's most frequent typo, and the actions that save it.

use std::borrow::Cow;
use std::env;
use std::ffi::OsStr;
use std::fmt::{self, Display};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use atuin_common::clipboard::{self, CopyError};
use atuin_common::executable::resolve_in_dirs;
use atuin_common::path::PathBufExt as _;
use atuin_common::shell::Shell;
use atuin_common::{quote, secrets};

use super::facts::typo::Typo;
use super::player::script::Action;

/// The comment that goes before each line that Atuin Wrapped adds to an rc file.
const MARKER: &str = "# Added by Atuin Wrapped";

/// A shell that Atuin supports, whose syntax an alias line uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Bash,
    Zsh,
    Fish,
    Nu,
    Xonsh,
    PowerShell,
}

impl ShellKind {
    /// The shell that has the name `name`, as Atuin's shell hooks or `$SHELL` name it, or `None`
    /// if Atuin doesn't support that shell.
    pub fn from_name(name: &str) -> Option<Self> {
        // `$SHELL` names PowerShell 7 and later `pwsh`, which Atuin's hooks name `powershell`.
        let name = if name == "pwsh" {
            "powershell"
        } else {
            name
        };
        Self::from_shell(&Shell::from_string(name))
    }

    /// The shell that `shell` stands for, or `None` if Atuin doesn't support that shell.
    pub const fn from_shell(shell: &Shell) -> Option<Self> {
        match shell {
            Shell::Bash => Some(Self::Bash),
            Shell::Zsh => Some(Self::Zsh),
            Shell::Fish => Some(Self::Fish),
            Shell::Nu => Some(Self::Nu),
            Shell::Xonsh => Some(Self::Xonsh),
            Shell::Powershell => Some(Self::PowerShell),
            Shell::Sh | Shell::Unknown => None,
        }
    }

    /// The names that the shell reserves for its syntax and its builtins, which an alias mustn't
    /// take over.
    ///
    /// Each list file starts with comment lines that give the command or the document that the
    /// list came from.
    fn reserved_names(self) -> impl Iterator<Item = &'static str> {
        let list = match self {
            Self::Bash => include_str!("alias/reserved/bash.txt"),
            Self::Zsh => include_str!("alias/reserved/zsh.txt"),
            Self::Fish => include_str!("alias/reserved/fish.txt"),
            Self::Nu => include_str!("alias/reserved/nu.txt"),
            Self::Xonsh => include_str!("alias/reserved/xonsh.txt"),
            Self::PowerShell => include_str!("alias/reserved/powershell.txt"),
        };
        list.lines().filter(|line| !line.starts_with('#'))
    }
}

/// An alias line, and where it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasPlan {
    pub line: String,
    pub target: AliasTarget,
}

/// Where an alias line goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AliasTarget {
    /// The rc file that the shell reads at the start of every interactive session.
    RcFile(PathBuf),
    /// The clipboard, from which the viewer can paste the alias into the shell's config.
    Clipboard,
}

/// The directories in which the shells look for their rc files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RcDirs<'a> {
    /// The viewer's home directory.
    pub home: Option<&'a Path>,
    /// The directory in which Zsh looks for `.zshrc`, from `$ZDOTDIR`.
    pub zdotdir: Option<&'a Path>,
    /// The directory in which fish looks for `fish/config.fish`, from `$XDG_CONFIG_HOME`.
    pub config_home: Option<&'a Path>,
}

/// The alias that runs `typo.fix` when the viewer types `typo.typo` in `shell`, or `None` if
/// `shell` reserves the name, one line couldn't define the alias safely, or the fix is redacted
/// or holds a secret.
///
/// For Bash, Zsh and fish, the alias goes to the rc file in `dirs`, where the shell looks for it.
/// For the other shells, or without the directory of the rc file, the alias goes to the
/// clipboard.
pub fn alias_plan(typo: &Typo, shell: ShellKind, dirs: RcDirs<'_>) -> Option<AliasPlan> {
    let fix_fits_a_line = !typo.fix.is_empty()
        && !typo.fix.chars().any(char::is_control)
        && !typo.fix.contains(secrets::REDACTED)
        && !secrets::contains_secret(&typo.fix);
    if !is_alias_name(&typo.typo, shell) || !fix_fits_a_line {
        return None;
    }
    Some(AliasPlan {
        line: alias_line(&typo.typo, &typo.fix, shell),
        target: rc_path(shell, dirs).map_or(AliasTarget::Clipboard, AliasTarget::RcFile),
    })
}

/// Whether `shell` lets an alias take `name`, which every shell reads as a plain word.
///
/// A plain word needs no quoting in Bash, Zsh, fish or Nushell, so their lines show the name as
/// the viewer typed it.
fn is_alias_name(name: &str, shell: ShellKind) -> bool {
    let mut chars = name.chars();
    let starts_well = chars.next().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    starts_well
        && chars.all(|c| c.is_ascii_alphanumeric() || "_.+-".contains(c))
        && !shell.reserved_names().any(|reserved| reserved == name)
}

/// The line that defines the alias `name` for `fix` in the syntax of `shell`.
fn alias_line(name: &str, fix: &str, shell: ShellKind) -> String {
    match shell {
        ShellKind::Bash | ShellKind::Zsh => format!("alias {name}={}", ShQuoted(fix)),
        ShellKind::Fish => format!("alias {name} {}", ShQuoted(fix)),
        ShellKind::Nu => format!("alias {name} = {}", NuCommand(fix)),
        ShellKind::Xonsh => format!("aliases[{}] = {}", quote::python(name), quote::python(fix)),
        ShellKind::PowerShell => {
            format!("Set-Alias -Name {} -Value {}", quote::powershell(name), quote::powershell(fix))
        }
    }
}

/// The rc file that the alias goes to in `shell`, or `None` if the alias goes to the clipboard.
fn rc_path(shell: ShellKind, dirs: RcDirs<'_>) -> Option<PathBuf> {
    let RcDirs {
        home,
        zdotdir,
        config_home,
    } = dirs;
    match shell {
        ShellKind::Bash => Some(home?.join(".bashrc")),
        ShellKind::Zsh => Some(zdotdir.or(home)?.join(".zshrc")),
        ShellKind::Fish => {
            let config_home = match config_home {
                Some(config_home) => config_home.to_owned(),
                None => home?.join(".config"),
            };
            Some(config_home.joined("fish").joined("config.fish"))
        }
        ShellKind::Nu | ShellKind::Xonsh | ShellKind::PowerShell => None,
    }
}

/// A word in single quotes, which Bash, Zsh and fish all read as the word.
struct ShQuoted<'a>(&'a str);

impl Display for ShQuoted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match quote::sh(self.0) {
            // A bare word reads the same in quotes, which make the line look like a usual alias.
            Cow::Borrowed(bare) => write!(f, "'{bare}'"),
            Cow::Owned(quoted) => f.write_str(&quoted),
        }
    }
}

/// A command in the form that runs it from a Nushell alias.
///
/// A plain word stays bare, so that it can name one of Nushell's own commands. Anything else goes
/// in a string that names an external command, because Nushell would read it as a value or as
/// syntax.
struct NuCommand<'a>(&'a str);

impl NuCommand<'_> {
    /// Whether Nushell reads the bare command as the name of a command.
    ///
    /// Nushell reads `true`, `false` and `null` as values, and the words that name a float, such
    /// as `nan` and `inf`, too. Nushell skips each `_` in a number, so `_inf` is a float as well.
    fn is_bare(&self) -> bool {
        let mut chars = self.0.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || "-.".contains(c))
            && !matches!(self.0, "true" | "false" | "null")
            && self.0.parse::<f64>().is_err()
    }
}

impl Display for NuCommand<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_bare() {
            f.write_str(self.0)
        } else {
            write!(f, "^{}", quote::nu(self.0))
        }
    }
}

/// What [`append_line`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appended {
    Added,
    /// The file already had the exact line, so the file stayed as it was.
    AlreadyThere,
}

/// Appends `line` to the file at `path`, after a comment that marks the line as added by Atuin
/// Wrapped.
///
/// The file and its directory are created if they're missing. If the file doesn't end with a
/// newline, a newline goes first, so that the comment starts a line of its own. The lines that are
/// already in the file stay as they are. If one of them is exactly `line`, nothing is added.
pub fn append_line(path: &Path, line: &str) -> io::Result<Appended> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = OpenOptions::new().read(true).append(true).create(true).open(path)?;
    if has_line(&mut file, line)? {
        return Ok(Appended::AlreadyThere);
    }
    let mut text = String::with_capacity(MARKER.len() + line.len() + 3);
    if ends_mid_line(&mut file)? {
        text.push('\n');
    }
    text.push_str(MARKER);
    text.push('\n');
    text.push_str(line);
    text.push('\n');
    // One write keeps the comment and the line together.
    file.write_all(text.as_bytes())?;
    Ok(Appended::Added)
}

/// Whether one of the lines of `file` is exactly `line`, apart from a carriage return at the end.
fn has_line(file: &mut File, line: &str) -> io::Result<bool> {
    file.rewind()?;
    for existing in BufReader::new(&mut *file).split(b'\n') {
        let existing = existing?;
        if existing.strip_suffix(b"\r").unwrap_or(&existing) == line.as_bytes() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `file` has text after its last newline.
fn ends_mid_line(file: &mut File) -> io::Result<bool> {
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0];
    file.read_exact(&mut last)?;
    Ok(last != *b"\n")
}

/// Whether one of the directories in `search_path`, which has the form of `$PATH`, has an
/// executable named `name`.
pub fn is_in_path(name: &str, search_path: &OsStr) -> bool {
    resolve_in_dirs(env::split_paths(search_path), Path::new(name)).is_some()
}

/// Whether the film's actions change the viewer's files and clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effects {
    Real,
    /// Every action changes nothing and succeeds, as a demo's actions do.
    Simulated,
}

/// How an action that succeeded went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Performed {
    Done,
    /// The rc file already had the alias line, so the file stayed as it was.
    AlreadyThere,
    /// The action changed nothing, because its effects were [`Effects::Simulated`].
    Simulated,
}

/// An action that failed.
#[derive(Debug, thiserror::Error)]
pub enum ActionError {
    #[error(transparent)]
    Write(#[from] io::Error),
    #[error(transparent)]
    Copy(#[from] CopyError),
}

/// Performs `action`, or with [`Effects::Simulated`], succeeds without changing anything.
pub fn perform(action: &Action, effects: Effects) -> Result<Performed, ActionError> {
    match effects {
        Effects::Simulated => Ok(Performed::Simulated),
        Effects::Real => match action {
            Action::AppendLine { path, line } => Ok(match append_line(path, line)? {
                Appended::Added => Performed::Done,
                Appended::AlreadyThere => Performed::AlreadyThere,
            }),
            Action::Copy(text) => {
                clipboard::copy(text)?;
                Ok(Performed::Done)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use proptest::prelude::*;
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::*;

    /// A directory that is removed with everything in it when the test ends.
    #[fixture]
    fn dir() -> TempDir {
        tempfile::tempdir().expect("a temporary directory")
    }

    /// Whether the tests are running as `root`, who may write to any file.
    fn is_root() -> bool {
        #[cfg(unix)]
        return rustix::process::geteuid().is_root();
        #[cfg(not(unix))]
        false
    }

    /// A directory whose files can run, which is removed when the test ends.
    ///
    /// The directory is next to the test binary, because a temporary directory can be on a mount
    /// that doesn't let files run.
    #[cfg(unix)]
    #[fixture]
    fn bin_dir() -> TempDir {
        let exe = std::env::current_exe().expect("the test binary's path");
        let parent = exe.parent().expect("the test binary's directory");
        tempfile::tempdir_in(parent).expect("a temporary directory next to the test binary")
    }

    fn typo(typo: &str, fix: &str) -> Typo {
        Typo {
            typo: typo.to_owned(),
            fix: fix.to_owned(),
            count: 41,
            shell: None,
        }
    }

    const HOME: &str = "/home/viewer";

    fn plan(name: &str, fix: &str, shell: ShellKind) -> Option<AliasPlan> {
        let dirs = RcDirs {
            home: Some(Path::new(HOME)),
            ..RcDirs::default()
        };
        alias_plan(&typo(name, fix), shell, dirs)
    }

    /// Atuin's hooks record a shell by the name that `atuin init` takes, and `$SHELL` gives the
    /// name of the shell's binary.
    #[rstest]
    #[case::bash("bash", Some(ShellKind::Bash))]
    #[case::zsh("zsh", Some(ShellKind::Zsh))]
    #[case::fish("fish", Some(ShellKind::Fish))]
    #[case::nu("nu", Some(ShellKind::Nu))]
    #[case::xonsh("xonsh", Some(ShellKind::Xonsh))]
    #[case::powershell("powershell", Some(ShellKind::PowerShell))]
    #[case::pwsh("pwsh", Some(ShellKind::PowerShell))]
    #[case::sh("sh", None)]
    #[case::unknown("tcsh", None)]
    #[case::empty("", None)]
    fn shell_kind_cases(#[case] name: &str, #[case] expected: Option<ShellKind>) {
        assert_eq!(ShellKind::from_name(name), expected);
    }

    #[rstest]
    #[case::bash(ShellKind::Bash, "git", "alias gti='git'")]
    #[case::zsh(ShellKind::Zsh, "git", "alias gti='git'")]
    #[case::fish(ShellKind::Fish, "git", "alias gti 'git'")]
    #[case::nu(ShellKind::Nu, "git", "alias gti = git")]
    #[case::xonsh(ShellKind::Xonsh, "git", "aliases['gti'] = 'git'")]
    #[case::powershell(ShellKind::PowerShell, "git", "Set-Alias -Name gti -Value git")]
    #[case::bash_quote(ShellKind::Bash, "it's", r"alias gti='it'\''s'")]
    #[case::zsh_quote(ShellKind::Zsh, "it's", r"alias gti='it'\''s'")]
    #[case::fish_quote(ShellKind::Fish, "it's", r"alias gti 'it'\''s'")]
    #[case::fish_backslash(ShellKind::Fish, r"a\b", r"alias gti 'a'\\'b'")]
    #[case::nu_quote(ShellKind::Nu, "it's", r#"alias gti = ^"it's""#)]
    #[case::nu_double_quote(ShellKind::Nu, r#"a"b"#, r#"alias gti = ^"a\"b""#)]
    #[case::nu_backslash(ShellKind::Nu, r"a\b", r#"alias gti = ^"a\\b""#)]
    #[case::nu_dollar(ShellKind::Nu, "$HOME", r#"alias gti = ^"$HOME""#)]
    #[case::nu_bare_dash_dot(ShellKind::Nu, "git-lfs.real", "alias gti = git-lfs.real")]
    #[case::nu_underscore(ShellKind::Nu, "_inf", r#"alias gti = ^"_inf""#)]
    #[case::nu_leading_digit(ShellKind::Nu, "7z", r#"alias gti = ^"7z""#)]
    #[case::nu_bool(ShellKind::Nu, "true", r#"alias gti = ^"true""#)]
    #[case::nu_null(ShellKind::Nu, "null", r#"alias gti = ^"null""#)]
    #[case::nu_float(ShellKind::Nu, "NaN", r#"alias gti = ^"NaN""#)]
    #[case::nu_infinity(ShellKind::Nu, "Infinity", r#"alias gti = ^"Infinity""#)]
    #[case::xonsh_quote(ShellKind::Xonsh, "it's", r"aliases['gti'] = 'it\'s'")]
    #[case::xonsh_backslash(ShellKind::Xonsh, r"a\b", r"aliases['gti'] = 'a\\b'")]
    #[case::xonsh_double_quote(ShellKind::Xonsh, r#"a"b"#, r#"aliases['gti'] = 'a"b'"#)]
    #[case::powershell_quote(ShellKind::PowerShell, "it's", "Set-Alias -Name gti -Value 'it''s'")]
    #[case::powershell_curly_quote(
        ShellKind::PowerShell,
        "it’s",
        "Set-Alias -Name gti -Value 'it’’s'"
    )]
    #[case::powershell_dollar(ShellKind::PowerShell, "$HOME", "Set-Alias -Name gti -Value '$HOME'")]
    #[case::dollar(ShellKind::Zsh, "$HOME", "alias gti='$HOME'")]
    #[case::semicolon(ShellKind::Bash, "git;reboot", "alias gti='git;reboot'")]
    #[case::non_ascii(ShellKind::Bash, "gît", "alias gti='gît'")]
    fn alias_line_cases(#[case] shell: ShellKind, #[case] fix: &str, #[case] expected: &str) {
        let plan = plan("gti", fix, shell).expect("`gti` can be an alias");
        assert_eq!(plan.line, expected);
    }

    /// Each line names the alias in the form that its shell reads as the name. PowerShell needs
    /// quotes around a name that it could read as a number or as syntax.
    #[rstest]
    #[case::bash_symbols(ShellKind::Bash, "g.t+x-1", "alias g.t+x-1='git'")]
    #[case::nu_symbols(ShellKind::Nu, "g.t+x-1", "alias g.t+x-1 = git")]
    #[case::nu_leading_digit(ShellKind::Nu, "1gt", "alias 1gt = git")]
    #[case::xonsh_symbols(ShellKind::Xonsh, "g.t+x-1", "aliases['g.t+x-1'] = 'git'")]
    #[case::powershell_dot_dash(ShellKind::PowerShell, "g.t-x", "Set-Alias -Name g.t-x -Value git")]
    #[case::powershell_plus(ShellKind::PowerShell, "g+t", "Set-Alias -Name 'g+t' -Value git")]
    #[case::powershell_leading_digit(
        ShellKind::PowerShell,
        "1kb",
        "Set-Alias -Name '1kb' -Value git"
    )]
    fn alias_name_cases(#[case] shell: ShellKind, #[case] name: &str, #[case] expected: &str) {
        let plan = plan(name, "git", shell).expect("the name can be an alias");
        assert_eq!(plan.line, expected);
    }

    /// A name that a shell would read as more than a name leaves the alias out, and so does a fix
    /// that would take more than one line.
    #[rstest]
    #[case::slash("./gti", "./git")]
    #[case::semicolon("gti;ls", "git;ls")]
    #[case::substitution("$(gti)", "$(git)")]
    #[case::backtick("`gti`", "`git`")]
    #[case::quote("gti'", "git'")]
    #[case::equals("gti=x", "git=x")]
    #[case::glob("gt*", "git")]
    #[case::leading_dash("-gti", "-git")]
    #[case::leading_plus("+gti", "+git")]
    #[case::space("g ti", "git")]
    #[case::non_ascii("gît", "git")]
    #[case::empty("", "git")]
    #[case::redacted("[REDACTED]", "git")]
    #[case::newline_in_fix("gti", "git\nreboot")]
    #[case::redacted_fix("gti", "****")]
    #[case::partly_redacted_fix("gti", "git ****")]
    #[case::secret_in_fix("gti", "git --token ghp_abcdefghijklmnopqrstuvwxyz0123456789")]
    #[case::empty_fix("gti", "")]
    fn unsafe_alias_cases(
        #[case] name: &str,
        #[case] fix: &str,
        #[values(
            ShellKind::Bash,
            ShellKind::Zsh,
            ShellKind::Fish,
            ShellKind::Nu,
            ShellKind::Xonsh,
            ShellKind::PowerShell
        )]
        shell: ShellKind,
    ) {
        assert_eq!(plan(name, fix, shell), None);
    }

    /// A name that the shell reserves for its syntax or its builtins leaves the alias out.
    #[rstest]
    #[case::bash_keyword(ShellKind::Bash, "done")]
    #[case::bash_job_control(ShellKind::Bash, "fg")]
    #[case::bash_read(ShellKind::Bash, "read")]
    #[case::zsh_keyword(ShellKind::Zsh, "foreach")]
    #[case::zsh_job_control(ShellKind::Zsh, "fg")]
    #[case::zsh_read(ShellKind::Zsh, "read")]
    #[case::fish_job_control(ShellKind::Fish, "fg")]
    #[case::fish_read(ShellKind::Fish, "read")]
    #[case::fish_eval(ShellKind::Fish, "eval")]
    #[case::fish_string(ShellKind::Fish, "string")]
    #[case::fish_underscore(ShellKind::Fish, "_")]
    #[case::nu_keyword(ShellKind::Nu, "let")]
    #[case::nu_builtin(ShellKind::Nu, "ls")]
    #[case::xonsh_alias(ShellKind::Xonsh, "cd")]
    #[case::xonsh_python_keyword(ShellKind::Xonsh, "pass")]
    #[case::xonsh_python_builtin(ShellKind::Xonsh, "id")]
    #[case::powershell_keyword(ShellKind::PowerShell, "param")]
    #[case::powershell_data(ShellKind::PowerShell, "data")]
    fn reserved_name_cases(#[case] shell: ShellKind, #[case] name: &str) {
        assert_eq!(plan(name, "git", shell), None);
    }

    /// Each shell reserves its own names, so a name that one shell reserves can still be an alias
    /// in another shell.
    #[rstest]
    #[case::data_in_bash(ShellKind::Bash, "data", "date", Some("alias data='date'"))]
    #[case::data_in_powershell(ShellKind::PowerShell, "data", "date", None)]
    #[case::base_in_zsh(ShellKind::Zsh, "base", "bash", Some("alias base='bash'"))]
    #[case::base_in_powershell(ShellKind::PowerShell, "base", "bash", None)]
    #[case::clean_in_fish(ShellKind::Fish, "clean", "clear", Some("alias clean 'clear'"))]
    #[case::is_in_bash(ShellKind::Bash, "is", "ls", Some("alias is='ls'"))]
    #[case::is_in_xonsh(ShellKind::Xonsh, "is", "ls", None)]
    #[case::string_in_zsh(ShellKind::Zsh, "string", "strings", Some("alias string='strings'"))]
    fn name_per_shell_cases(
        #[case] shell: ShellKind,
        #[case] name: &str,
        #[case] fix: &str,
        #[case] line: Option<&str>,
    ) {
        assert_eq!(plan(name, fix, shell).map(|plan| plan.line).as_deref(), line);
    }

    proptest! {
        /// Bash and Zsh split the line into `alias` and one `name=fix` word, regardless of the fix.
        #[rstest]
        fn posix_alias_line_round_trips(
            name in "[A-Za-z0-9_][A-Za-z0-9_.+-]{0,15}",
            fix in "[^\\x00-\\x1f\\x7f-\\x9f]{1,30}",
        ) {
            prop_assume!(is_alias_name(&name, ShellKind::Bash));
            let plan = plan(&name, &fix, ShellKind::Bash).expect("a plain name can be an alias");
            let words = shlex::split(&plan.line).expect("the line splits into words");
            prop_assert_eq!(words, ["alias".to_owned(), format!("{name}={fix}")]);
        }
    }

    /// `home`, `zdotdir` and `config_home` as the directories of the rc files.
    fn dirs<'a>(
        home: Option<&'a str>,
        zdotdir: Option<&'a str>,
        config_home: Option<&'a str>,
    ) -> RcDirs<'a> {
        RcDirs {
            home: home.map(Path::new),
            zdotdir: zdotdir.map(Path::new),
            config_home: config_home.map(Path::new),
        }
    }

    #[rstest]
    #[case::bash(ShellKind::Bash, dirs(Some(HOME), None, None), Some("/home/viewer/.bashrc"))]
    #[case::bash_ignores_the_others(
        ShellKind::Bash,
        dirs(Some(HOME), Some("/z"), Some("/x")),
        Some("/home/viewer/.bashrc")
    )]
    #[case::zsh(ShellKind::Zsh, dirs(Some(HOME), None, None), Some("/home/viewer/.zshrc"))]
    #[case::zsh_zdotdir(
        ShellKind::Zsh,
        dirs(Some(HOME), Some("/home/viewer/.config/zsh"), None),
        Some("/home/viewer/.config/zsh/.zshrc")
    )]
    #[case::zsh_zdotdir_without_home(
        ShellKind::Zsh,
        dirs(None, Some("/z"), None),
        Some("/z/.zshrc")
    )]
    #[case::zsh_ignores_config_home(
        ShellKind::Zsh,
        dirs(Some(HOME), None, Some("/x")),
        Some("/home/viewer/.zshrc")
    )]
    #[case::fish(
        ShellKind::Fish,
        dirs(Some(HOME), None, None),
        Some("/home/viewer/.config/fish/config.fish")
    )]
    #[case::fish_config_home(
        ShellKind::Fish,
        dirs(Some(HOME), None, Some("/home/viewer/.xdg")),
        Some("/home/viewer/.xdg/fish/config.fish")
    )]
    #[case::fish_config_home_without_home(
        ShellKind::Fish,
        dirs(None, None, Some("/x")),
        Some("/x/fish/config.fish")
    )]
    #[case::fish_ignores_zdotdir(
        ShellKind::Fish,
        dirs(Some(HOME), Some("/z"), None),
        Some("/home/viewer/.config/fish/config.fish")
    )]
    #[case::nu(ShellKind::Nu, dirs(Some(HOME), Some("/z"), Some("/x")), None)]
    #[case::xonsh(ShellKind::Xonsh, dirs(Some(HOME), Some("/z"), Some("/x")), None)]
    #[case::powershell(ShellKind::PowerShell, dirs(Some(HOME), Some("/z"), Some("/x")), None)]
    #[case::bash_without_home(ShellKind::Bash, dirs(None, None, None), None)]
    #[case::zsh_without_home(ShellKind::Zsh, dirs(None, None, None), None)]
    #[case::fish_without_home(ShellKind::Fish, dirs(None, None, None), None)]
    fn rc_path_cases(
        #[case] shell: ShellKind,
        #[case] dirs: RcDirs<'_>,
        #[case] expected: Option<&str>,
    ) {
        let plan = alias_plan(&typo("gti", "git"), shell, dirs).expect("`gti` can be an alias");
        let expected = expected.map_or(AliasTarget::Clipboard, |rc| AliasTarget::RcFile(rc.into()));
        assert_eq!(plan.target, expected);
    }

    const LINE: &str = "alias gti='git'";
    const MARKED: &str = "# Added by Atuin Wrapped\nalias gti='git'\n";

    /// The access that a test gives to the file that it appends to.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Access {
        Writable,
        ReadOnly,
    }

    #[rstest]
    #[case::missing_file(".bashrc", None, Access::Writable, Ok(()), MARKED)]
    #[case::missing_directory(".config/fish/config.fish", None, Access::Writable, Ok(()), MARKED)]
    #[case::empty_file(".zshrc", Some(""), Access::Writable, Ok(()), MARKED)]
    #[case::no_trailing_newline(
        ".zshrc",
        Some("export EDITOR=vim"),
        Access::Writable,
        Ok(()),
        "export EDITOR=vim\n# Added by Atuin Wrapped\nalias gti='git'\n"
    )]
    #[case::trailing_newline(
        ".zshrc",
        Some("export EDITOR=vim\n"),
        Access::Writable,
        Ok(()),
        "export EDITOR=vim\n# Added by Atuin Wrapped\nalias gti='git'\n"
    )]
    #[case::existing_lines_stay(
        ".bashrc",
        Some("# Added by Atuin Wrapped\nalias sl='ls'\n\nexport A=1\n"),
        Access::Writable,
        Ok(()),
        "# Added by Atuin Wrapped\nalias sl='ls'\n\nexport A=1\n# Added by Atuin Wrapped\nalias \
         gti='git'\n"
    )]
    #[case::read_only(".zshrc", Some("export A=1"), Access::ReadOnly, Err(()), "export A=1")]
    fn append_line_cases(
        dir: TempDir,
        #[case] relative: &str,
        #[case] existing: Option<&str>,
        #[case] access: Access,
        #[case] result: Result<(), ()>,
        #[case] expected: &str,
    ) {
        if access == Access::ReadOnly && is_root() {
            return;
        }
        let path = dir.path().join(relative);
        if let Some(existing) = existing {
            fs::write(&path, existing).unwrap();
        }
        if access == Access::ReadOnly {
            let mut permissions = fs::metadata(&path).unwrap().permissions();
            permissions.set_readonly(true);
            fs::set_permissions(&path, permissions).unwrap();
        }

        assert_eq!(append_line(&path, LINE).map(|_| ()).map_err(|_| ()), result);
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    }

    /// Appending twice keeps both lines, each after its own comment.
    #[rstest]
    fn append_line_twice_keeps_both(dir: TempDir) {
        let path = dir.path().join(".bashrc");
        append_line(&path, LINE).unwrap();
        append_line(&path, "alias sl='ls'").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# Added by Atuin Wrapped\nalias gti='git'\n# Added by Atuin Wrapped\nalias sl='ls'\n"
        );
    }

    /// A file that already has the exact alias line stays as it is, and a line that only looks
    /// like it doesn't count.
    #[rstest]
    #[case::exact("export A=1\nalias gti='git'\n", Appended::AlreadyThere)]
    #[case::after_marker(MARKED, Appended::AlreadyThere)]
    #[case::no_trailing_newline("alias gti='git'", Appended::AlreadyThere)]
    #[case::carriage_return("alias gti='git'\r\n", Appended::AlreadyThere)]
    #[case::other_target("alias gti='git status'\n", Appended::Added)]
    #[case::indented("  alias gti='git'\n", Appended::Added)]
    #[case::commented("# alias gti='git'\n", Appended::Added)]
    fn append_line_skips_an_existing_line(
        dir: TempDir,
        #[case] existing: &str,
        #[case] expected: Appended,
    ) {
        let path = dir.path().join(".zshrc");
        fs::write(&path, existing).unwrap();

        assert_eq!(append_line(&path, LINE).unwrap(), expected);
        let after = fs::read_to_string(&path).unwrap();
        match expected {
            Appended::AlreadyThere => assert_eq!(after, existing),
            Appended::Added => assert!(after.ends_with(MARKED), "{after:?}"),
        }
    }

    /// Performing the same append twice writes the alias once, and says so the second time.
    #[rstest]
    fn real_append_twice_writes_once(dir: TempDir) {
        let path = dir.path().join(".zshrc");
        let append = Action::AppendLine {
            path: path.clone(),
            line: LINE.to_owned(),
        };
        assert!(matches!(perform(&append, Effects::Real), Ok(Performed::Done)));
        assert!(matches!(perform(&append, Effects::Real), Ok(Performed::AlreadyThere)));
        assert_eq!(fs::read_to_string(&path).unwrap(), MARKED);
    }

    /// The kind of file that a test puts in the directory on the search path.
    #[cfg(unix)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Entry {
        Executable,
        NotExecutable,
        Directory,
        Missing,
    }

    #[cfg(unix)]
    #[rstest]
    #[case::executable(Entry::Executable, true)]
    #[case::not_executable(Entry::NotExecutable, false)]
    #[case::directory(Entry::Directory, false)]
    #[case::missing(Entry::Missing, false)]
    fn is_in_path_cases(bin_dir: TempDir, #[case] entry: Entry, #[case] expected: bool) {
        use std::os::unix::fs::PermissionsExt as _;

        let path = bin_dir.path().join("gti");
        match entry {
            Entry::Executable | Entry::NotExecutable => {
                fs::write(&path, "#!/bin/sh\n").unwrap();
                let mode = if entry == Entry::Executable {
                    0o755
                } else {
                    0o644
                };
                fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            }
            Entry::Directory => fs::create_dir(&path).unwrap(),
            Entry::Missing => {}
        }
        let search_path =
            std::env::join_paths([Path::new("/nonexistent"), bin_dir.path()]).unwrap();

        assert_eq!(is_in_path("gti", &search_path), expected);
    }

    #[rstest]
    fn simulated_actions_change_nothing(dir: TempDir) {
        let path = dir.path().join(".zshrc");
        let append = Action::AppendLine {
            path: path.clone(),
            line: LINE.to_owned(),
        };
        assert!(matches!(perform(&append, Effects::Simulated), Ok(Performed::Simulated)));
        assert!(!path.exists());

        let copy = Action::Copy(LINE.to_owned());
        assert!(matches!(perform(&copy, Effects::Simulated), Ok(Performed::Simulated)));
    }

    #[rstest]
    fn real_append_writes_the_line(dir: TempDir) {
        let path = dir.path().join(".zshrc");
        let append = Action::AppendLine {
            path: path.clone(),
            line: LINE.to_owned(),
        };
        assert!(matches!(perform(&append, Effects::Real), Ok(Performed::Done)));
        assert_eq!(fs::read_to_string(&path).unwrap(), MARKED);
    }

    /// A file in the place of the rc file's directory fails the write, even for `root`.
    #[rstest]
    fn real_append_reports_a_write_error(dir: TempDir) {
        let blocker = dir.path().join(".config");
        fs::write(&blocker, "").unwrap();
        let append = Action::AppendLine {
            path: blocker.join("fish/config.fish"),
            line: LINE.to_owned(),
        };
        assert!(matches!(perform(&append, Effects::Real), Err(ActionError::Write(_))));
        assert_eq!(fs::read_to_string(&blocker).unwrap(), "");
    }
}
