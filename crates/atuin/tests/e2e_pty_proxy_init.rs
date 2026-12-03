//! However the pty-proxy init is sourced, the shell it execs must keep its keyboard.
//!
//! Fish users are told to run `atuin pty-proxy init fish | source`, which puts the init script
//! itself on the sourcing shell's stdin. Fish keeps the redirections in effect across `exec`, so
//! an unqualified `exec atuin pty-proxy` hands the proxy that pipe as its stdin instead of the
//! terminal. The proxy reads EOF straight away and stops forwarding input, so the shell it hosts
//! never sees a keystroke -- nor a reply to the terminal queries it makes at startup (#4220).
//!
//! The preamble repairs that by falling back to `/dev/tty`, but only when stdin is not already a
//! terminal, so both sourcing styles are driven here: the pipe that needs the fallback, and the
//! file that must not take it.
//!
//! The preamble must also leave alone a Bash or Zsh started as `<shell> -ic <command>` or
//! `<shell> -i <file>`: the shell the proxy would start never gets the command or the file, so it
//! sits waiting on the terminal for input instead of running them.
//!
//! Nor may it exec the proxy unless `atuin` ran by name and said this terminal has none: an init
//! loaded by absolute path may find no `atuin` on `PATH`, or a shim that fails, and a failed
//! `exec` ends a Bash or Zsh still reading its rc.
//!
//! The shell the proxy starts must also get what the terminal injected at launch, which the
//! replaced shell's startup files used up before the preamble ran. Where that launch can't be
//! used, the proxy starts the shell from its current environment, and says nothing on screen.

#![cfg(all(unix, feature = "pty-proxy"))]

mod common;

#[allow(dead_code, reason = "the pty harness is shared with the other e2e test binaries")]
#[path = "common/pty.rs"]
mod pty;
#[allow(dead_code, reason = "only `PROMPT` is needed here; `pty` reaches for it by path")]
#[path = "common/shell.rs"]
mod shell;

use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use atuin_common::path::PathBufExt as _;
use common::FreshEnv;
use pty::PtyShell;
use rstest::rstest;
use shell::PROMPT;

/// How the pty-proxy preamble reaches the shell, and what that leaves on its stdin.
#[derive(Clone, Copy, Debug)]
enum Sourced {
    /// The setup from #4220: a pipe, so the shell that execs the proxy has no terminal on stdin.
    FromPipe,
    /// A plain file, so stdin is still the shell's own terminal and needs no repair.
    FromFile,
}

/// The `config.fish` lines that set the prompt the harness waits for.
const FISH_PROMPT: &str = r#"function fish_prompt
    echo -n "{prompt} "
end
function fish_mode_prompt
end
"#;

/// The `name` binary to test against, or [`None`] when it is not installed.
///
/// Mirrors the lookup in [`shell::Shell::start`]: `ATUIN_E2E_<NAME>` overrides the binary, and a
/// missing shell is a hard error only when `ATUIN_E2E_REQUIRE_SHELLS` is set.
fn find_shell(name: &str) -> Option<PathBuf> {
    if let Some(path) = atuin_common::env::var_os(format!("ATUIN_E2E_{}", name.to_uppercase())) {
        let path = PathBuf::from(path);
        assert!(
            path.is_file(),
            "ATUIN_E2E_{} is not a file: {}",
            name.to_uppercase(),
            path.display()
        );
        return Some(path);
    }
    let found = std::env::split_paths(&atuin_common::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.joined(name))
        .find(|path| path.is_file());
    if found.is_none() {
        assert!(
            atuin_common::env::var_os("ATUIN_E2E_REQUIRE_SHELLS").is_none(),
            "missing {name} for e2e_pty_proxy_init"
        );
        eprintln!("skipping e2e_pty_proxy_init: missing {name}");
    }
    found
}

#[rstest]
fn fish_keeps_its_keyboard_however_the_preamble_is_sourced(
    #[values(Sourced::FromPipe, Sourced::FromFile)] sourced: Sourced,
) {
    let Some(fish) = find_shell("fish") else {
        return;
    };

    let env = FreshEnv::new();
    let load = match sourced {
        Sourced::FromPipe => "atuin pty-proxy init fish | source".to_string(),
        Sourced::FromFile => {
            let script = env.home().join("pty-proxy-init.fish");
            std::fs::write(&script, env.run(&["pty-proxy", "init", "fish"])).unwrap();
            format!("source {}", script.display())
        }
    };
    let config = env.home().join(".config/fish/config.fish");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!("{load}\natuin init fish | source\n{}", FISH_PROMPT.replace("{prompt}", PROMPT)),
    )
    .unwrap();

    let pty = PtyShell::spawn(&fish, &[], &env, &BTreeMap::new());
    pty.wait_for_prompt();

    // Typing has to reach the shell the proxy hosts, and the proxy has to have taken over -- a
    // preamble that quietly declined to exec would keep the keyboard working too.
    pty.send_line("test -n \"$ATUIN_PTY_PROXY_ACTIVE\" && echo proxy=1 || echo proxy=0");
    pty.wait_for_line("proxy=1");
}

/// Whether a login bash -- one with a leading `-` in argv[0] -- would report `bash` as `$BASH`.
///
/// Such a bash takes `$BASH` from the user's passwd entry rather than from argv[0], and the
/// preamble both checks against and spawns `$BASH`, so the login cases only mean something when
/// that's the bash under test.
fn login_bash_is(bash: &Path) -> bool {
    let output = Command::new(bash)
        .arg0("-bash")
        .args(["--noprofile", "--norc", "-c", r#"printf %s "$BASH""#])
        .output()
        .unwrap();
    let reported = std::fs::metadata(String::from_utf8_lossy(&output.stdout).as_ref());
    let bash = std::fs::metadata(bash).unwrap();
    reported.is_ok_and(|reported| (reported.dev(), reported.ino()) == (bash.dev(), bash.ino()))
}

/// Whether `bash` sets `$0` to the script name before reading its startup files, which it does
/// from 5.2 on. Before that, `bash -i <file>` looks just like `bash -i` to the preamble.
fn bash_names_script_in_rc(bash: &Path) -> bool {
    Command::new(bash)
        .args([
            "--norc",
            "-c",
            "(( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 2) ))",
        ])
        .status()
        .unwrap()
        .success()
}

/// How a Bash or Zsh is started under the preamble.
#[derive(Clone, Copy, Debug)]
enum Invocation {
    /// `<shell> -i`: an ordinary interactive shell, which the proxy should take over.
    Interactive,
    /// A login shell, `-<shell>` in argv[0], started next to a file of that name: still an
    /// ordinary interactive shell.
    Login,
    /// A login shell from `exec -l <path>`, which puts `-<path>` in argv[0].
    LoginPath,
    /// The shell started by bare name from `PATH`, with an rc that defines a function of that
    /// name before the preamble, which must still find the shell binary rather than the function.
    ShadowedByFunction,
    /// The shell started through a relative path to a symlink, which `$BASH` resolves to an
    /// absolute path but argv[0] keeps as given: still an ordinary interactive shell.
    RelativePath,
    /// `<shell> -ic <command>`.
    Command,
    /// `<shell> -ic <command> <name>`, which sets `$0` to `<name>`.
    NamedCommand,
    /// `<shell> -i <file>`.
    File,
}

/// Prints whether the shell is running inside a proxy.
const REPORT_PROXY: &str = r#"echo "proxy=${ATUIN_PTY_PROXY_ACTIVE:+1}""#;

#[rstest]
fn posix_shells_run_their_command_or_file_instead_of_a_proxy(
    #[values("bash", "zsh")] name: &str,
    #[values(
        Invocation::Interactive,
        Invocation::Login,
        Invocation::LoginPath,
        Invocation::ShadowedByFunction,
        Invocation::RelativePath,
        Invocation::Command,
        Invocation::NamedCommand,
        Invocation::File
    )]
    invocation: Invocation,
) {
    let Some(shell) = find_shell(name) else {
        return;
    };

    let env = FreshEnv::new();
    if let Invocation::Login | Invocation::LoginPath = invocation
        && name == "bash"
        && !login_bash_is(&shell)
    {
        eprintln!("skipping: a login bash's $BASH is the passwd shell, not {}", shell.display());
        return;
    }
    if let Invocation::File = invocation
        && name == "bash"
        && !bash_names_script_in_rc(&shell)
    {
        eprintln!("skipping: {} only sets $0 to the script after its rc", shell.display());
        return;
    }
    let shadow = match invocation {
        Invocation::ShadowedByFunction => format!("{name}() {{ command {name} \"$@\"; }}\n"),
        _ => String::new(),
    };
    std::fs::write(
        env.home().join(format!(".{name}rc")),
        format!("{shadow}eval \"$(atuin pty-proxy init {name})\"\nPS1='{PROMPT} '\n"),
    )
    .unwrap();
    // A login bash reads `.bash_profile` rather than `.bashrc`, after an `/etc/profile` that may
    // have reset `PATH`.
    std::fs::write(
        env.home().join(".bash_profile"),
        format!("PATH='{}'\n. ~/.bashrc\n", env.path_var()),
    )
    .unwrap();
    let script = env.home().join("report-proxy.sh");
    std::fs::write(&script, format!("{REPORT_PROXY}\n")).unwrap();

    // A link to the shell under test, for starting it by a path or name of our choosing.
    let shells = env.home().join("shells");
    std::fs::create_dir_all(&shells).unwrap();
    std::os::unix::fs::symlink(&shell, shells.join(name)).unwrap();
    let mut vars = BTreeMap::new();

    let args: Vec<String> = match invocation {
        Invocation::Interactive => vec!["-i".into()],
        Invocation::ShadowedByFunction => {
            vars.insert("PATH".into(), format!("{}:{}", shells.display(), env.path_var()));
            vec!["-c".into(), format!("exec {name} -i")]
        }
        Invocation::Login => {
            std::fs::write(env.home().join(format!("-{name}")), "").unwrap();
            vec!["-c".into(), format!("exec -a -{name} '{}' -i", shell.display())]
        }
        Invocation::LoginPath => vec!["-c".into(), format!("exec -l '{}' -i", shell.display())],
        Invocation::RelativePath => vec!["-c".into(), format!("exec ./shells/{name} -i")],
        Invocation::Command => vec!["-ic".into(), REPORT_PROXY.into()],
        Invocation::NamedCommand => vec!["-ic".into(), REPORT_PROXY.into(), "report".into()],
        Invocation::File => vec!["-i".into(), script.display().to_string()],
    };
    let pty = PtyShell::spawn(&shell, &args, &env, &vars);

    if let Invocation::Interactive
    | Invocation::Login
    | Invocation::LoginPath
    | Invocation::ShadowedByFunction
    | Invocation::RelativePath = invocation
    {
        pty.wait_for_prompt();
        pty.send_line(REPORT_PROXY);
        pty.wait_for_line("proxy=1");
    } else {
        // A proxied shell would never print this: it would be waiting at a prompt instead.
        pty.wait_for_line("proxy=");
    }
}

/// The lines of shell config that load the pty-proxy preamble.
#[derive(Clone, Copy, Debug)]
enum Preamble {
    /// `atuin pty-proxy init` alone.
    Standalone,
    /// `atuin init` with `pty_proxy.enabled`, then a leftover `atuin pty-proxy init`.
    Twice,
    /// `atuin init` without `pty_proxy.enabled`, which sets `__atuin_pty_proxy_owns_tty` before
    /// `atuin pty-proxy init` runs.
    AfterInit,
}

/// What `atuin` names on the shell's `PATH`.
#[derive(Clone, Copy, Debug)]
enum OnPath {
    Atuin,
    Nothing,
    /// A version-manager shim with no version selected, which fails whatever it is asked.
    FailingShim,
}

#[rstest]
fn proxy_starts_only_when_atuin_runs_by_name(
    #[values("bash", "zsh", "fish")] name: &str,
    #[values(Preamble::Standalone, Preamble::Twice, Preamble::AfterInit)] preamble: Preamble,
    #[values(OnPath::Atuin, OnPath::Nothing, OnPath::FailingShim)] on_path: OnPath,
) {
    const SYSTEM_PATH: &str = "/usr/bin:/bin";

    let Some(shell) = find_shell(name) else {
        return;
    };

    let env = FreshEnv::new();
    if let Preamble::Twice = preamble {
        env.write_config("[pty_proxy]\nenabled = true\n");
    }
    let inits: &[&str] = match preamble {
        Preamble::Standalone => &["pty-proxy init"],
        Preamble::Twice | Preamble::AfterInit => {
            // Finish migrations before background shell hooks can open the databases.
            env.run(&["store", "status"]);
            &["init", "pty-proxy init"]
        }
    };
    let atuin = env!("CARGO_BIN_EXE_atuin");
    let (rc, prompt) = match name {
        "fish" => (".config/fish/config.fish".to_string(), FISH_PROMPT.replace("{prompt}", PROMPT)),
        _ => (format!(".{name}rc"), format!("PS1='{PROMPT} '\n")),
    };
    let load: String = inits
        .iter()
        .map(|init| match name {
            "fish" => format!("'{atuin}' {init} {name} | source\n"),
            _ => format!("eval \"$('{atuin}' {init} {name})\"\n"),
        })
        .collect();
    let rc = env.home().join(rc);
    std::fs::create_dir_all(rc.parent().unwrap()).unwrap();
    std::fs::write(rc, format!("{load}{prompt}")).unwrap();

    let path = match on_path {
        OnPath::Atuin => env.path_var(),
        OnPath::Nothing => SYSTEM_PATH.to_string(),
        OnPath::FailingShim => {
            let shims = env.home().join("shims");
            std::fs::create_dir_all(&shims).unwrap();
            let shim = shims.join("atuin");
            std::fs::write(&shim, "#!/bin/sh\necho 'atuin: no version selected' >&2\nexit 1\n")
                .unwrap();
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
            format!("{}:{SYSTEM_PATH}", shims.display())
        }
    };
    let expected = match on_path {
        OnPath::Atuin => "proxy=1",
        OnPath::Nothing | OnPath::FailingShim => "proxy=0",
    };

    let vars = BTreeMap::from([("PATH".to_string(), path)]);
    let pty = PtyShell::spawn(&shell, &["-i".to_string()], &env, &vars);
    pty.wait_for_prompt();
    pty.send_line(r#"test -n "$ATUIN_PTY_PROXY_ACTIVE" && echo proxy=1 || echo proxy=0"#);
    pty.wait_for_line(expected);
}

/// How a terminal injects its shell integration at launch, then undoes the injection before the
/// user's config runs, the way Ghostty and kitty do.
#[derive(Clone, Copy, Debug)]
enum Injection {
    /// Zsh started with a `ZDOTDIR` of the terminal's own, whose `.zshrc` puts the user's back.
    Zdotdir,
    /// Bash started with `--posix` and an `ENV` script, which leaves POSIX mode and unsets `ENV`.
    PosixEnv,
    /// Fish started with a directory of the terminal's own in `XDG_DATA_DIRS`, whose
    /// `vendor_conf.d` script takes it back out.
    XdgDataDirs,
}

impl Injection {
    fn shell(self) -> &'static str {
        match self {
            Self::Zdotdir => "zsh",
            Self::PosixEnv => "bash",
            Self::XdgDataDirs => "fish",
        }
    }

    /// Write the terminal's bootstrap into `home`, and return the arguments and variables the
    /// terminal starts the shell with.
    fn bootstrap(self, home: &Path) -> (Vec<String>, BTreeMap<String, String>) {
        match self {
            Self::Zdotdir => {
                let zdotdir = home.join("terminal-zdotdir");
                std::fs::create_dir_all(&zdotdir).unwrap();
                std::fs::write(
                    zdotdir.join(".zshrc"),
                    "ZDOTDIR=$HOME\ninjected=1\nbuiltin source \"$HOME/.zshrc\"\n",
                )
                .unwrap();
                let vars = BTreeMap::from([("ZDOTDIR".into(), zdotdir.display().to_string())]);
                (vec!["-i".into()], vars)
            }
            Self::PosixEnv => {
                let script = home.join("terminal-env.bash");
                std::fs::write(
                    &script,
                    "set +o posix\nunset ENV\ninjected=1\nbuiltin source \"$HOME/.bashrc\"\n",
                )
                .unwrap();
                let vars = BTreeMap::from([("ENV".into(), script.display().to_string())]);
                (vec!["--posix".into(), "-i".into()], vars)
            }
            Self::XdgDataDirs => {
                let data = home.join("terminal-data");
                let confd = data.join("fish/vendor_conf.d");
                std::fs::create_dir_all(&confd).unwrap();
                std::fs::write(
                    confd.join("terminal.fish"),
                    "set -g injected 1\nset -gx XDG_DATA_DIRS (string replace -- \
                     \"$HOME/terminal-data:\" \"\" \"$XDG_DATA_DIRS\")\n",
                )
                .unwrap();
                let dirs = format!("{}:/usr/local/share:/usr/share", data.display());
                (vec!["-i".into()], BTreeMap::from([("XDG_DATA_DIRS".into(), dirs)]))
            }
        }
    }

    /// The user's rc, relative to the home, and its contents with `init` loading the preamble.
    ///
    /// The rc counts its runs in the environment: a shell started afresh inherits the count of the
    /// shell it replaced.
    fn rc(self, init: &str) -> (String, String) {
        let name = self.shell();
        match self {
            Self::Zdotdir | Self::PosixEnv => (
                format!(".{name}rc"),
                format!(
                    "export E2E_RC_RUNS=\"${{E2E_RC_RUNS-}}x\"\neval \"$(atuin {init} \
                     {name})\"\nPS1='{PROMPT} '\n"
                ),
            ),
            // The greeting is off so that the screen holds only what the test checks.
            Self::XdgDataDirs => (
                ".config/fish/config.fish".into(),
                format!(
                    "set -g fish_greeting\nset -gx E2E_RC_RUNS \"$E2E_RC_RUNS\"x\natuin {init} \
                     fish | source\n{}",
                    FISH_PROMPT.replace("{prompt}", PROMPT)
                ),
            ),
        }
    }

    /// A command that prints whether the shell is in a proxy, whether the terminal's injection
    /// reached it, and how many times its rc ran in the environment it has.
    fn report(self) -> &'static str {
        match self {
            Self::Zdotdir | Self::PosixEnv => {
                r#"echo "proxy=${ATUIN_PTY_PROXY_ACTIVE:+1} injected=${injected-} rc_runs=${E2E_RC_RUNS-}""#
            }
            Self::XdgDataDirs => {
                r#"echo "proxy="(count $ATUIN_PTY_PROXY_ACTIVE)" injected=$injected rc_runs=$E2E_RC_RUNS""#
            }
        }
    }

    /// Send the report, and wait for `expected` as its answer.
    ///
    /// Nothing else may reach the screen but prompts, because a launch that can't be used falls
    /// back without a word.
    fn expect_report(self, pty: &PtyShell, expected: &str) {
        pty.send_line(self.report());
        let screen = pty.wait_for_line(expected);
        let stray: Vec<&str> = screen
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with(PROMPT) && *line != expected)
            .collect();
        assert!(stray.is_empty(), "stray lines {stray:?} on screen:\n{screen}");
    }

    /// Whether `atuin` can read the launch of this shell.
    ///
    /// macOS keeps the environment of its own shells from other programs, so they never have a
    /// readable launch. Any other reason fails the test.
    fn launch_is_readable(self, shell: &Path, env: &FreshEnv) -> bool {
        let pid = match self {
            Self::Zdotdir | Self::PosixEnv => "$$",
            Self::XdgDataDirs => "$fish_pid",
        };
        // With no terminal on stdin, this process has no proxy, so the answer is `0`. The trailing
        // `exit` keeps the shell from exec'ing `atuin` in its own place.
        let output = Command::new(shell)
            .args(["-c", &format!("atuin __internal pty-proxy-active --launch-of {pid}; exit")])
            .env_clear()
            .envs(env.env_vars())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        if String::from_utf8_lossy(&output.stdout).lines().count() == 2 {
            return true;
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("macOS keeps the environment"),
            "the launch of {} can't be read: {stderr}",
            shell.display()
        );
        false
    }
}

#[rstest]
fn the_terminals_injection_reaches_the_proxied_shell(
    #[values(Injection::Zdotdir, Injection::PosixEnv, Injection::XdgDataDirs)] injection: Injection,
    #[values("init", "pty-proxy init")] init: &str,
) {
    let Some(shell) = find_shell(injection.shell()) else {
        return;
    };

    let env = FreshEnv::new();
    env.write_config("[pty_proxy]\nenabled = true\n");
    // Finish migrations before background shell hooks can open the databases.
    env.run(&["store", "status"]);
    let (rc, contents) = injection.rc(init);
    let rc = env.home().join(rc);
    std::fs::create_dir_all(rc.parent().unwrap()).unwrap();
    std::fs::write(rc, contents).unwrap();
    let (args, vars) = injection.bootstrap(env.home());

    // A shell started afresh misses the injection, and runs the rc a second time on top of the
    // environment that the first run left.
    let expected = if injection.launch_is_readable(&shell, &env) {
        "proxy=1 injected=1 rc_runs=x"
    } else {
        "proxy=1 injected= rc_runs=xx"
    };

    let pty = PtyShell::spawn(&shell, &args, &env, &vars);
    pty.wait_for_prompt();
    injection.expect_report(&pty, expected);
}

/// A launch naming a bootstrap the terminal deleted once the shell read it would start a shell
/// that loads no config, so the proxy starts the shell from its current environment instead.
#[rstest]
fn the_proxy_starts_the_shell_afresh_when_the_terminal_removed_its_bootstrap() {
    let injection = Injection::PosixEnv;
    let Some(bash) = find_shell(injection.shell()) else {
        return;
    };

    let env = FreshEnv::new();
    env.write_config("[pty_proxy]\nenabled = true\n");
    env.run(&["store", "status"]);
    let (rc, contents) = injection.rc("init");
    std::fs::write(env.home().join(rc), contents).unwrap();
    let bootstrap = env.home().join("bootstrap.bash");
    std::fs::write(&bootstrap, "rm -f \"${BASH_SOURCE[0]}\"\nbuiltin source \"$HOME/.bashrc\"\n")
        .unwrap();
    assert!(
        injection.launch_is_readable(&bash, &env),
        "{} hides its launch, so a removed bootstrap can't be what stops the replay",
        bash.display()
    );

    let args = ["--rcfile".to_string(), bootstrap.display().to_string(), "-i".to_string()];
    let pty = PtyShell::spawn(&bash, &args, &env, &BTreeMap::new());
    pty.wait_for_prompt();
    injection.expect_report(&pty, "proxy=1 injected= rc_runs=xx");
}
