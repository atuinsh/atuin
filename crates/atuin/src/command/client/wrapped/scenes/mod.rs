//! The scenes of the film, each made from the facts.

pub mod age;
pub mod archetype;
pub mod failures;
pub mod first_command;
pub mod highlights;
pub mod intro;
pub mod longest;
pub mod manners;
pub mod mistakes;
pub mod outro;
pub mod sleep;
#[cfg(all(test, feature = "ai"))]
mod thin_years;
pub mod threads;
pub mod top_commands;
pub mod totals;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use atuin_common::shell::Shell;
use atuin_common::{dirs, env};

use crate::command::client::wrapped::alias::{RcDirs, ShellKind};
use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::player::script::Scene;
use crate::command::client::wrapped::verdict::Verdicts;

/// What the scenes know about the viewer's machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneEnv {
    /// The viewer's home directory, if it's known.
    pub home: Option<PathBuf>,
    /// The directory in which Zsh looks for `.zshrc`, from `$ZDOTDIR`.
    pub zdotdir: Option<PathBuf>,
    /// The directory in which fish looks for `fish/config.fish`, from `$XDG_CONFIG_HOME`.
    pub config_home: Option<PathBuf>,
    /// The viewer's shell, for which the scenes write an alias if the history doesn't record a
    /// shell that Atuin supports.
    pub shell: ShellKind,
    /// The directories in which the viewer's shell looks for commands, in the form of `$PATH`.
    pub search_path: OsString,
}

impl SceneEnv {
    /// Reads the viewer's environment, in which `shell` is the viewer's shell.
    pub fn detect(shell: ShellKind) -> Self {
        Self {
            home: dirs::try_home_dir().ok(),
            // Zsh reads `${ZDOTDIR:-$HOME}/.zshrc`, so an empty `ZDOTDIR` means the home directory.
            zdotdir: env::var_nonempty("ZDOTDIR").map(PathBuf::from),
            // fish reads its config from `$XDG_CONFIG_HOME` if the variable isn't empty.
            config_home: env::var_nonempty("XDG_CONFIG_HOME").map(PathBuf::from),
            shell,
            search_path: env::var_os("PATH").unwrap_or_default(),
        }
    }

    /// The directories in which the viewer's shells look for their rc files.
    pub fn rc_dirs(&self) -> RcDirs<'_> {
        RcDirs {
            home: self.home.as_deref(),
            zdotdir: self.zdotdir.as_deref(),
            config_home: self.config_home.as_deref(),
        }
    }

    /// The shell for an alias that fixes a command that the history records in the shell that has
    /// the name `recorded`.
    ///
    /// The recorded shell is the most accurate, so the alias is for that shell if Atuin supports
    /// it, and for the viewer's shell otherwise.
    pub fn alias_shell(&self, recorded: Option<&str>) -> ShellKind {
        recorded.and_then(ShellKind::from_name).unwrap_or(self.shell)
    }
}

/// The viewer's shell, as the viewer's environment and account name it.
///
/// The account lookup runs a command, so it runs only if the environment doesn't name a shell that
/// Atuin supports.
pub fn detect_viewer_shell() -> ShellKind {
    resolve_viewer_shell(
        |name| env::var_os(name),
        || Shell::default_shell().as_ref().ok().and_then(ShellKind::from_shell),
    )
}

/// The viewer's shell: the first of these that names a shell that Atuin supports.
///
/// 1. `ATUIN_SHELL`, which Atuin's shell hooks set to the shell that is running Atuin.
/// 2. `$SHELL`, the viewer's login shell.
/// 3. The login shell in the viewer's account, from `account`.
/// 4. Zsh on macOS, and Bash everywhere else.
///
/// `var` reads an environment variable. `account` looks up the login shell in the viewer's
/// account, which can run a command, so `account` runs only if neither variable names a shell
/// that Atuin supports.
fn resolve_viewer_shell(
    var: impl Fn(&str) -> Option<OsString>,
    account: impl FnOnce() -> Option<ShellKind>,
) -> ShellKind {
    let named = |name| var(name).as_deref().and_then(shell_at);
    if let Some(shell) = named("ATUIN_SHELL").or_else(|| named("SHELL")).or_else(account) {
        return shell;
    }
    // TODO: Windows support is best-effort. On Windows, `Shell::default_shell` names PowerShell,
    // so the account step picks the shell before this fallback. Pick PowerShell here if that
    // changes.
    if cfg!(target_os = "macos") {
        ShellKind::Zsh
    } else {
        ShellKind::Bash
    }
}

/// The shell at `path`, which can also be the shell's bare name, or `None` if Atuin doesn't
/// support that shell.
fn shell_at(path: &OsStr) -> Option<ShellKind> {
    Path::new(path).file_name()?.to_str().and_then(ShellKind::from_name)
}

/// The scenes that follow the intro, in the order of the film, which ends with the outro.
///
/// The outro always shows, because the outro needs only the year.
pub fn all(facts: &Facts, verdicts: &Verdicts, env: &SceneEnv) -> Vec<Scene> {
    let mut scenes = of_the_year(facts, verdicts, env);
    scenes.push(outro::scene(facts, verdicts));
    scenes
}

/// The scenes about the year, which play between the intro and the outro, in the order of the
/// film.
///
/// A scene is left out when the facts that it needs are missing.
pub fn of_the_year(facts: &Facts, verdicts: &Verdicts, env: &SceneEnv) -> Vec<Scene> {
    [
        highlights::scene(facts, verdicts),
        first_command::scene(facts, verdicts),
        totals::scene(facts, verdicts),
        top_commands::scene(facts, verdicts),
        failures::scene(facts, verdicts),
        mistakes::scene(facts, verdicts, env),
        longest::scene(facts, verdicts),
        threads::scene(facts, verdicts),
        threads::longest_shortest(facts, verdicts),
        sleep::scene(facts, verdicts),
        manners::scene(facts, verdicts),
        age::scene(facts, verdicts),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::iter;

    use clap::ValueEnum as _;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use ratatui::layout::Rect;
    use rstest::{fixture, rstest};

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::compose::{
        Blocker, compose, compose_before, tallest,
    };
    use crate::command::client::wrapped::player::draw::prompt_line;
    use crate::command::client::wrapped::player::script::{Ending, Step};

    /// A function that makes a scene from the facts.
    type Build = fn(&Facts, &Verdicts) -> Option<Scene>;

    /// A Bash user, on whose search path no command is found.
    ///
    /// Each demo profile's typo then gets the offer for the shell in which the typo happened, and
    /// a typo in a shell that Atuin doesn't support gets the offer for Bash.
    #[fixture]
    fn env() -> SceneEnv {
        SceneEnv {
            home: Some(PathBuf::from("/home/viewer")),
            zdotdir: None,
            config_home: None,
            shell: ShellKind::Bash,
            search_path: OsString::new(),
        }
    }

    /// The shell that a viewer gets if nothing names a shell that Atuin supports.
    const PLATFORM_DEFAULT: ShellKind = if cfg!(target_os = "macos") {
        ShellKind::Zsh
    } else {
        ShellKind::Bash
    };

    /// The mistakes scene for the viewer of [`env`].
    fn mistakes_scene(facts: &Facts, verdicts: &Verdicts) -> Option<Scene> {
        mistakes::scene(facts, verdicts, &env())
    }

    /// The outro, which every film has.
    #[expect(clippy::unnecessary_wraps, reason = "the function is a `Build`")]
    fn outro_scene(facts: &Facts, verdicts: &Verdicts) -> Option<Scene> {
        Some(outro::scene(facts, verdicts))
    }

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    #[rstest]
    fn all_lists_the_scenes_in_order(year: WrappedYear, env: SceneEnv) {
        let facts = DemoProfile::Typical.facts(year);
        let scenes = all(&facts, &Verdicts::of(&facts), &env);
        let names: Vec<&str> = scenes.iter().map(|scene| scene.name).collect();
        assert_eq!(names, [
            "highlights",
            "first command",
            "totals",
            "top commands",
            "failures",
            "mistakes",
            "longest command",
            "threads",
            "longest and shortest threads",
            "sleep schedule",
            "manners",
            "terminal age",
            "outro",
        ]);
    }

    /// Without agent history, the film leaves out the scenes about threads and manners, and keeps
    /// the sleep schedule and the terminal age.
    #[rstest]
    fn solo_skips_the_thread_scenes(year: WrappedYear, env: SceneEnv) {
        let facts = DemoProfile::Solo.facts(year);
        let scenes = all(&facts, &Verdicts::of(&facts), &env);
        let names: Vec<&str> = scenes.iter().map(|scene| scene.name).collect();
        assert_eq!(names, [
            "highlights",
            "first command",
            "totals",
            "top commands",
            "failures",
            "mistakes",
            "longest command",
            "sleep schedule",
            "terminal age",
            "outro",
        ]);
    }

    /// Each demo profile plays the scenes that its data supports. A profile plays the scenes of
    /// [`DemoProfile::Typical`] without the scenes that it lacks the data for.
    #[rstest]
    #[case::typical(DemoProfile::Typical, &[])]
    #[case::agent_heavy(DemoProfile::AgentHeavy, &[])]
    #[case::artisan(DemoProfile::Artisan, &[])]
    #[case::ancient(DemoProfile::Ancient, &[])]
    #[case::toddler(DemoProfile::Toddler, &[])]
    #[case::insomniac(DemoProfile::Insomniac, &[])]
    #[case::tie(
        DemoProfile::Tie,
        &["mistakes", "threads", "longest and shortest threads", "manners"]
    )]
    #[case::solo(DemoProfile::Solo, &["threads", "longest and shortest threads", "manners"])]
    fn every_profile_plays_its_scenes(
        year: WrappedYear,
        env: SceneEnv,
        #[case] profile: DemoProfile,
        #[case] lacking: &[&str],
    ) {
        let played = |profile: DemoProfile| {
            let facts = profile.facts(year.clone());
            let scenes = all(&facts, &Verdicts::of(&facts), &env);
            scenes.into_iter().map(|scene| scene.name).collect::<Vec<_>>()
        };
        let mut expected = played(DemoProfile::Typical);
        expected.retain(|scene| !lacking.contains(scene));
        assert_eq!(played(profile), expected);
    }

    #[rstest]
    #[case::zdotdir(
        &[("HOME", "/home/viewer"), ("ZDOTDIR", "/home/viewer/.zsh"), ("PATH", "/usr/bin:/bin")],
        SceneEnv {
            home: Some(PathBuf::from("/home/viewer")),
            zdotdir: Some(PathBuf::from("/home/viewer/.zsh")),
            config_home: None,
            shell: ShellKind::Nu,
            search_path: OsString::from("/usr/bin:/bin"),
        }
    )]
    #[case::empty_zdotdir(
        &[("HOME", "/home/viewer"), ("ZDOTDIR", "")],
        SceneEnv {
            home: Some(PathBuf::from("/home/viewer")),
            zdotdir: None,
            config_home: None,
            shell: ShellKind::Nu,
            search_path: OsString::new(),
        }
    )]
    #[case::config_home(
        &[("HOME", "/home/viewer"), ("XDG_CONFIG_HOME", "/home/viewer/.xdg")],
        SceneEnv {
            home: Some(PathBuf::from("/home/viewer")),
            zdotdir: None,
            config_home: Some(PathBuf::from("/home/viewer/.xdg")),
            shell: ShellKind::Nu,
            search_path: OsString::new(),
        }
    )]
    #[case::empty_config_home(
        &[("HOME", "/home/viewer"), ("XDG_CONFIG_HOME", "")],
        SceneEnv {
            home: Some(PathBuf::from("/home/viewer")),
            zdotdir: None,
            config_home: None,
            shell: ShellKind::Nu,
            search_path: OsString::new(),
        }
    )]
    #[case::nothing_set(
        &[],
        SceneEnv {
            home: None,
            zdotdir: None,
            config_home: None,
            shell: ShellKind::Nu,
            search_path: OsString::new(),
        }
    )]
    fn scene_env_cases(#[case] vars: &[(&str, &str)], #[case] expected: SceneEnv) {
        let mock = atuin_common::env::MockEnv::install();
        for &(name, value) in vars {
            mock.set(name, value);
        }
        assert_eq!(SceneEnv::detect(ShellKind::Nu), expected);
    }

    /// Reads the environment variables in `set`.
    fn vars<'a>(set: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| set.iter().find(|&&(var, _)| var == name).map(|&(_, value)| value.into())
    }

    /// The alias is for the first of these that names a shell that Atuin supports: the shell in
    /// which the command ran, `ATUIN_SHELL`, `$SHELL`, the login shell in the viewer's account,
    /// and then the platform's usual shell.
    #[rstest]
    #[case::recorded(
        Some("fish"),
        &[("ATUIN_SHELL", "nu"), ("SHELL", "/bin/zsh")],
        Some(ShellKind::Xonsh),
        ShellKind::Fish
    )]
    #[case::current(
        Some("tcsh"),
        &[("ATUIN_SHELL", "nu"), ("SHELL", "/bin/zsh")],
        Some(ShellKind::Xonsh),
        ShellKind::Nu
    )]
    #[case::login(
        None,
        &[("ATUIN_SHELL", "sh"), ("SHELL", "/usr/local/bin/zsh")],
        Some(ShellKind::Xonsh),
        ShellKind::Zsh
    )]
    #[case::account(
        Some("csh"),
        &[("SHELL", "/bin/tcsh")],
        Some(ShellKind::Xonsh),
        ShellKind::Xonsh
    )]
    #[case::platform_default(None, &[], None, PLATFORM_DEFAULT)]
    fn shell_resolution_order(
        env: SceneEnv,
        #[case] recorded: Option<&str>,
        #[case] set: &[(&str, &str)],
        #[case] account: Option<ShellKind>,
        #[case] expected: ShellKind,
    ) {
        let env = SceneEnv {
            shell: resolve_viewer_shell(vars(set), || account),
            ..env
        };
        assert_eq!(env.alias_shell(recorded), expected);
    }

    /// Shells that Atuin doesn't support, and variables that don't name a shell, leave the viewer
    /// with the platform's usual shell.
    #[rstest]
    #[case::nothing_set(&[])]
    #[case::unsupported(&[("ATUIN_SHELL", "sh"), ("SHELL", "/bin/tcsh")])]
    #[case::empty(&[("ATUIN_SHELL", ""), ("SHELL", "")])]
    #[case::root(&[("SHELL", "/")])]
    fn unknown_shells_fall_back_to_the_platform_default(
        env: SceneEnv,
        #[case] set: &[(&str, &str)],
        #[values(None, Some("csh"), Some("sh"))] recorded: Option<&str>,
    ) {
        let env = SceneEnv {
            shell: resolve_viewer_shell(vars(set), || None),
            ..env
        };
        assert_eq!(env.alias_shell(recorded), PLATFORM_DEFAULT);
    }

    /// The account lookup runs a command, so it runs only if the environment variables don't name
    /// a shell that Atuin supports.
    #[rstest]
    #[case::current(&[("ATUIN_SHELL", "fish")], ShellKind::Fish, 0)]
    #[case::login(&[("ATUIN_SHELL", "sh"), ("SHELL", "/bin/zsh")], ShellKind::Zsh, 0)]
    #[case::account(&[("SHELL", "/bin/tcsh")], ShellKind::Xonsh, 1)]
    fn account_lookup_runs_last(
        #[case] set: &[(&str, &str)],
        #[case] expected: ShellKind,
        #[case] lookups: usize,
    ) {
        let looked_up = Cell::new(0);
        let account = || {
            looked_up.set(looked_up.get() + 1);
            Some(ShellKind::Xonsh)
        };
        assert_eq!(resolve_viewer_shell(vars(set), account), expected);
        assert_eq!(looked_up.get(), lookups);
    }

    /// No answers, and then each option of the first choice on the screen.
    fn answers(screen: &[Step]) -> impl Iterator<Item = Vec<usize>> {
        let options = screen.iter().find_map(|step| match step {
            Step::Choice(choice) => Some(choice.options.len()),
            _ => None,
        });
        iter::once(Vec::new()).chain((0..options.unwrap_or(0)).map(|option| vec![option]))
    }

    /// Every screen of the scene fits above the prompt, on the smallest screen and on a roomy one,
    /// with each answer to its choice.
    #[rstest]
    #[case::highlights(highlights::scene)]
    #[case::first_command(first_command::scene)]
    #[case::totals(totals::scene)]
    #[case::top_commands(top_commands::scene)]
    #[case::failures(failures::scene)]
    #[case::mistakes(mistakes_scene)]
    #[case::longest(longest::scene)]
    #[case::threads(threads::scene)]
    #[case::longest_shortest(threads::longest_shortest)]
    #[case::sleep(sleep::scene)]
    #[case::manners(manners::scene)]
    #[case::age(age::scene)]
    #[case::outro(outro_scene)]
    fn every_scene_builds_for_every_demo_profile(
        year: WrappedYear,
        #[case] build: Build,
        #[values(Rect::new(0, 0, 80, 24), Rect::new(0, 0, 120, 40))] area: Rect,
    ) {
        let mut built = 0;
        for &profile in DemoProfile::value_variants() {
            let facts = profile.facts(year.clone());
            let Some(scene) = build(&facts, &Verdicts::of(&facts)) else {
                continue;
            };
            built += 1;
            let name = scene.name;
            for screen in scene.screens().map(|steps| &scene.steps[steps]) {
                let rows = tallest(screen, area);
                assert!(rows < area.height, "{name} takes {rows} rows for {profile:?} in {area:?}");
                let prompt = prompt_line(area);
                for answers in answers(screen) {
                    let composition = compose(screen, &answers, area);
                    for cell in &composition.cells {
                        assert!(
                            cell.y < prompt.y,
                            "{name} for {profile:?} in {area:?} with {answers:?}: {cell:?}"
                        );
                    }
                }
            }
            if matches!(scene.ending, Ending::AutoAdvance(_)) {
                // A key would hold a scene that is meant to advance by itself.
                let last = scene.steps.last();
                assert!(!matches!(last, Some(Step::WaitForKey)), "{name} for {profile:?}");
            }
        }
        assert!(built > 0, "no demo profile has the facts for the scene");
    }

    /// Every screen that an engulf follows fits with the prompt that names what the engulf
    /// reveals. With each answer to the screen's choice, the prompt is one blank row below the
    /// last line, above the bottom row, and nothing falls off the screen to make room for it.
    #[rstest]
    #[case::highlights(highlights::scene)]
    #[case::first_command(first_command::scene)]
    #[case::totals(totals::scene)]
    #[case::top_commands(top_commands::scene)]
    #[case::failures(failures::scene)]
    #[case::mistakes(mistakes_scene)]
    #[case::longest(longest::scene)]
    #[case::threads(threads::scene)]
    #[case::longest_shortest(threads::longest_shortest)]
    #[case::sleep(sleep::scene)]
    #[case::manners(manners::scene)]
    #[case::age(age::scene)]
    #[case::outro(outro_scene)]
    fn reveal_prompt_fits(
        year: WrappedYear,
        #[case] build: Build,
        #[values(Rect::new(0, 0, 80, 24), Rect::new(0, 0, 120, 40))] area: Rect,
    ) {
        for &profile in DemoProfile::value_variants() {
            let facts = profile.facts(year.clone());
            let Some(scene) = build(&facts, &Verdicts::of(&facts)) else {
                continue;
            };
            let name = scene.name;
            for screen in scene.screens() {
                let Some(engulf) = scene.engulf_after(&screen) else {
                    continue;
                };
                let screen = &scene.steps[screen];
                for answers in answers(screen) {
                    let context = format!("{name} for {profile:?} in {area:?} with {answers:?}");
                    let composition = compose_before(screen, &answers, Some(engulf), area);
                    let last = composition.segments.last().map(|segment| &segment.blocker);
                    if let Some(Blocker::Choice { .. }) = last {
                        continue;
                    }
                    let prompt = composition.reveal_prompt.expect(&context);
                    let cells = composition.cells.iter().map(|cell| cell.y);
                    let frames = composition.frames.iter().map(|frame| frame.rect.bottom() - 1);
                    let tickers = composition.tickers.iter().map(|ticker| ticker.rect.bottom() - 1);
                    let below = cells.chain(frames).chain(tickers).max();
                    assert_eq!(below.map(|y| y + 2), Some(prompt.rect.y), "{context}");
                    assert!(prompt.rect.y < prompt_line(area).y, "{context}: {prompt:?}");
                    let alone = compose_before(screen, &answers, None, area);
                    assert_eq!(composition.cells.len(), alone.cells.len(), "{context}");
                }
            }
        }
    }
}
