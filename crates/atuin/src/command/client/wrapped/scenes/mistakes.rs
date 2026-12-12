//! The command that the user mistyped the most, with an offer to alias it.

use std::path::Path;

use atuin_common::num::Grouped;
use atuin_common::path::{DisplayRichExt as _, RichDisplay};
use unicode_width::UnicodeWidthStr as _;

use super::SceneEnv;
use crate::command::client::wrapped::alias::{
    ActionError, AliasPlan, AliasTarget, Performed, alias_plan, is_in_path,
};
use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::facts::typo::Typo;
use crate::command::client::wrapped::player::compose::BOX_ROOM;
use crate::command::client::wrapped::player::prose::{Prose, prose};
use crate::command::client::wrapped::player::script::{
    Action, Choice, ChoiceOption, Ending, Scene, Step, Wrap,
};
use crate::command::client::wrapped::player::timing::AUTO_ADVANCE;
use crate::command::client::wrapped::verdict::Verdicts;

/// The scene that shows the user's most frequent typo and offers an alias that fixes it, or `None`
/// if there isn't a typo.
///
/// A typo that is a command on the viewer's search path is a command now, so the scene leaves it
/// alone.
pub fn scene(facts: &Facts, _verdicts: &Verdicts, env: &SceneEnv) -> Option<Scene> {
    let typo = facts.history.typo.as_ref()?;
    if is_in_path(&typo.typo, &env.search_path) {
        return None;
    }
    let offer = Offer::new(typo, env);
    // After the viewer answers the offer, the scene moves on once the answer has played.
    let ending = match offer {
        Offer::Alias(_) => Ending::AutoAdvance(AUTO_ADVANCE),
        Offer::Nothing => Ending::WaitForKey,
    };
    let mut steps = vec![
        Step::Heading(prose!("*mistkaes*")),
        Step::Blank,
        Step::Line(prose!(
            "||You mistyped `{wrong}` for `{right}` **{count}** times.",
            wrong = typo.typo,
            right = typo.fix,
            count = Grouped(typo.count.into()),
        )),
    ];
    match offer {
        Offer::Alias(plan) => steps.extend([
            Step::Line(prose!("|Should we alias it for you?")),
            Step::Blank,
            Step::Boxed {
                prose: prose!("`{line}`", line = plan.line),
                wrap: Wrap::Graphemes,
            },
            Step::Blank,
            Step::Choice(Choice {
                options: vec![save_alias(plan, env.home.as_deref()), do_better()],
            }),
        ]),
        Offer::Nothing => steps.push(Step::Line(prose!("||Maybe slow down a little."))),
    }
    Some(Scene {
        name: "mistakes",
        steps,
        ending,
    })
}

/// What the scene offers to do about the typo.
enum Offer {
    /// An alias that fixes the typo, which the viewer can save.
    Alias(AliasPlan),
    /// Nothing, because the scene can't show one line that defines the alias safely.
    Nothing,
}

impl Offer {
    /// The offer for `typo`.
    ///
    /// The alias is for the shell that [`SceneEnv::alias_shell`] picks. The scene offers nothing
    /// if that shell reserves the typo's name, or if one line can't define the alias safely. The
    /// alias line also needs to fit in the scene's box on one line, so that the preview shows the
    /// exact line.
    fn new(typo: &Typo, env: &SceneEnv) -> Self {
        let shell = env.alias_shell(typo.shell.as_deref());
        match alias_plan(typo, shell, env.rc_dirs()) {
            Some(plan) if plan.line.width() <= usize::from(BOX_ROOM) => Self::Alias(plan),
            Some(_) | None => Self::Nothing,
        }
    }
}

/// The option that saves the alias where `plan` says.
///
/// The option's steps are empty, because the report of its action says how it went.
fn save_alias(plan: AliasPlan, home: Option<&Path>) -> ChoiceOption {
    let AliasPlan { line, target } = plan;
    let option = |label, action| ChoiceOption {
        label,
        then: Vec::new(),
        action: Some(action),
    };
    match target {
        AliasTarget::RcFile(path) => {
            option(format!("Add to {}", shown(&path, home)), Action::AppendLine { path, line })
        }
        AliasTarget::Clipboard => option("Copy alias".to_owned(), Action::Copy(line)),
    }
}

/// The option that promises to type better, which the scene doesn't believe.
///
/// The reaction takes up as many rows as the longest usual report of the other option, so that
/// the screen keeps its layout whichever option the viewer picks. The trailing blank row makes up
/// the second line of a demo's report.
fn do_better() -> ChoiceOption {
    ChoiceOption {
        label: "I'll do better".to_owned(),
        then: vec![Step::Blank, Step::Line(prose!("|We'll check again next year.")), Step::Blank],
        action: None,
    }
}

/// The line that tells the viewer how the action of the alias option went.
///
/// A path in `home` shows with `~` in the place of `home`.
pub fn report(
    action: &Action,
    outcome: &Result<Performed, ActionError>,
    home: Option<&Path>,
) -> Prose {
    match action {
        Action::AppendLine { path, .. } => {
            let rc = shown(path, home);
            match outcome {
                Ok(Performed::Done) => {
                    prose!("Added to `{file}`. New shells will pick it up.", file = rc)
                }
                Ok(Performed::AlreadyThere) => {
                    prose!("The alias is already in `{file}`.", file = rc)
                }
                Ok(Performed::Simulated) => prose!(
                    "Added to `{file}`. New shells will pick it up.\n~This is a demo, so nothing \
                     was written.~",
                    file = rc,
                ),
                Err(error) => {
                    prose!("Couldn't write `{file}`: {reason}", file = rc, reason = error)
                }
            }
        }
        Action::Copy(_) => match outcome {
            Ok(Performed::Done | Performed::AlreadyThere) => {
                prose!("Copied the alias. Paste it into your shell's config to keep it.")
            }
            Ok(Performed::Simulated) => prose!(
                "Copied the alias. Paste it into your shell's config to keep it.\n~This is a \
                 demo, so nothing was copied.~"
            ),
            Err(error) => prose!("Couldn't copy the alias: {reason}", reason = error),
        },
    }
}

/// `path` as the viewer knows it, with `~` in the place of `home`.
fn shown<'a>(path: &'a Path, home: Option<&'a Path>) -> RichDisplay<'a> {
    let shown = path.display_rich();
    match home {
        Some(home) => shown.tilde(home),
        None => shown,
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::{fs, io};

    use atuin_common::clipboard::CopyError;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use ratatui::layout::Rect;
    use rstest::{fixture, rstest};

    use super::*;
    use crate::command::client::wrapped::alias::ShellKind;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::facts::typo::Typo;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::draw::prompt_line;
    use crate::command::client::wrapped::player::playback::{Input, Player};
    use crate::command::client::wrapped::player::prose::{Piece, Role};
    use crate::command::client::wrapped::player::script::{Choice, Ending, Step};
    use crate::command::client::wrapped::scenes::resolve_viewer_shell;
    use crate::command::client::wrapped::unix_separators;

    const HOME: &str = "/home/viewer";

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// The facts of the typical demo profile, whose user mistyped `gti` for `git` 41 times in a
    /// shell that isn't recorded.
    #[fixture]
    fn facts(year: WrappedYear) -> Facts {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.history.typo = Some(typo("gti", "git"));
        facts
    }

    fn typo(typo: &str, fix: &str) -> Typo {
        Typo {
            typo: typo.to_owned(),
            fix: fix.to_owned(),
            count: 41,
            shell: None,
        }
    }

    /// `facts` with the typo recorded in the shell that has the name `shell`.
    fn typed_in(mut facts: Facts, shell: Option<&str>) -> Facts {
        let typo = facts.history.typo.as_mut().expect("the facts have a typo");
        typo.shell = shell.map(str::to_owned);
        facts
    }

    /// A viewer whose shell is `shell`, on whose search path no command is found.
    fn env(shell: ShellKind) -> SceneEnv {
        SceneEnv {
            home: Some(PathBuf::from(HOME)),
            zdotdir: None,
            config_home: None,
            shell,
            search_path: OsString::new(),
        }
    }

    fn scene_for(facts: &Facts, env: &SceneEnv) -> Option<Scene> {
        scene(facts, &Verdicts::of(facts), env)
    }

    /// The text of a step: a box's text in brackets and a choice's labels in parentheses.
    fn text(step: &Step) -> Option<String> {
        match step {
            Step::Line(prose) | Step::Heading(prose) | Step::Reveal { prose, .. } => {
                Some(prose.to_string())
            }
            Step::Boxed { prose, .. } => Some(format!("[{prose}]")),
            Step::Choice(choice) => {
                let labels: Vec<&str> =
                    choice.options.iter().map(|option| option.label.as_str()).collect();
                Some(unix_separators(&format!("({})", labels.join(" | "))))
            }
            Step::NewScreen => Some("---".to_owned()),
            _ => None,
        }
    }

    fn texts(steps: &[Step]) -> Vec<String> {
        steps.iter().filter_map(text).collect()
    }

    fn choice(scene: &Scene) -> &Choice {
        let mut choices = scene.steps.iter().filter_map(|step| match step {
            Step::Choice(choice) => Some(choice),
            _ => None,
        });
        choices.next().expect("the scene offers the alias")
    }

    #[rstest]
    fn mistakes_prose(facts: Facts) {
        let scene = scene_for(&facts, &env(ShellKind::Zsh)).expect("`gti` can be aliased");

        assert_eq!(texts(&scene.steps), [
            "mistkaes",
            "You mistyped gti for git 41 times.",
            "Should we alias it for you?",
            "[alias gti='git']",
            "(Add to ~/.zshrc | I'll do better)",
        ]);
        assert!(matches!(scene.steps[0], Step::Heading(_)), "{:?}", scene.steps[0]);
        let Some(Step::Boxed { prose: preview, .. }) =
            scene.steps.iter().find(|step| matches!(step, Step::Boxed { .. }))
        else {
            panic!("the scene previews the alias: {:#?}", scene.steps);
        };
        assert!(
            preview.pieces().iter().all(|piece| matches!(piece, Piece::Text {
                role: Role::Code,
                ..
            })),
            "{preview:?}"
        );
        assert_eq!(scene.ending, Ending::AutoAdvance(AUTO_ADVANCE));
    }

    #[rstest]
    #[case::bash("bash", "Add to ~/.bashrc", Action::AppendLine {
        path: "/home/viewer/.bashrc".into(),
        line: "alias gti='git'".to_owned(),
    })]
    #[case::zsh("zsh", "Add to ~/.zshrc", Action::AppendLine {
        path: "/home/viewer/.zshrc".into(),
        line: "alias gti='git'".to_owned(),
    })]
    #[case::fish("fish", "Add to ~/.config/fish/config.fish", Action::AppendLine {
        path: "/home/viewer/.config/fish/config.fish".into(),
        line: "alias gti 'git'".to_owned(),
    })]
    #[case::nu("nu", "Copy alias", Action::Copy("alias gti = git".to_owned()))]
    #[case::xonsh("xonsh", "Copy alias", Action::Copy("aliases['gti'] = 'git'".to_owned()))]
    #[case::powershell(
        "powershell",
        "Copy alias",
        Action::Copy("Set-Alias -Name gti -Value git".to_owned())
    )]
    fn mistakes_option_cases(
        facts: Facts,
        #[case] shell: &str,
        #[case] label: &str,
        #[case] action: Action,
    ) {
        let facts = typed_in(facts, Some(shell));
        let scene = scene_for(&facts, &env(ShellKind::Zsh)).expect("`gti` can be aliased");
        let [fix, better] = choice(&scene).options.as_slice() else {
            panic!("the scene offers two options: {:#?}", scene.steps);
        };

        assert_eq!(unix_separators(&fix.label), label);
        assert_eq!(fix.action.as_ref(), Some(&action));
        assert!(fix.then.is_empty(), "{:?}", fix.then);
        assert_eq!(better.label, "I'll do better");
        assert_eq!(better.action, None);
        assert_eq!(texts(&better.then), ["We'll check again next year."]);
    }

    /// The highlight starts on "I'll do better", so that a key that lands on the choice leaves the
    /// alias alone.
    #[rstest]
    fn highlight_starts_on_do_better(facts: Facts) {
        let scene = scene_for(&facts, &env(ShellKind::Zsh)).expect("`gti` can be aliased");
        let labels: Vec<String> =
            choice(&scene).options.iter().map(|option| option.label.clone()).collect();
        let mut player = Player::new(vec![scene], Rect::new(0, 0, 80, 24));
        player.tick(std::time::Duration::from_secs(60));

        let selected = player.view().selection.expect("the choice is waiting for an answer");
        assert_eq!(labels[selected], "I'll do better");
    }

    /// The alias is for the shell in which the typo happened. If the history doesn't record a shell
    /// that Atuin supports, the alias is for the viewer's shell.
    #[rstest]
    #[case::typo_shell(Some("fish"), ShellKind::Zsh, "Add to ~/.config/fish/config.fish")]
    #[case::unsupported_typo_shell(Some("tcsh"), ShellKind::Zsh, "Add to ~/.zshrc")]
    #[case::unrecorded_typo_shell(None, ShellKind::Bash, "Add to ~/.bashrc")]
    fn alias_shell_cases(
        facts: Facts,
        #[case] typo_shell: Option<&str>,
        #[case] viewer: ShellKind,
        #[case] label: &str,
    ) {
        let facts = typed_in(facts, typo_shell);
        let scene = scene_for(&facts, &env(viewer)).expect("`gti` can be aliased");
        assert_eq!(unix_separators(&choice(&scene).options[0].label), label);
    }

    /// A typo in a shell that Atuin doesn't support, from a viewer whose environment doesn't name
    /// a supported shell either, gets an alias for the platform's usual shell.
    #[rstest]
    #[case::unsupported(Some("tcsh"))]
    #[case::sh(Some("sh"))]
    #[case::unrecorded(None)]
    fn mistakes_never_says_nothing_for_an_unknown_shell(
        facts: Facts,
        #[case] typo_shell: Option<&str>,
    ) {
        let facts = typed_in(facts, typo_shell);
        let env = env(resolve_viewer_shell(|_| None, || None));
        let scene = scene_for(&facts, &env).expect("the scene shows the typo");

        let rc = if cfg!(target_os = "macos") {
            "~/.zshrc"
        } else {
            "~/.bashrc"
        };
        assert_eq!(texts(&scene.steps), [
            "mistkaes",
            "You mistyped gti for git 41 times.",
            "Should we alias it for you?",
            "[alias gti='git']",
            &format!("(Add to {rc} | I'll do better)"),
        ]);
    }

    /// Zsh reads `.zshrc` from `$ZDOTDIR`, which can be outside the home directory.
    #[rstest]
    #[case::inside_home("/home/viewer/.config/zsh", "Add to ~/.config/zsh/.zshrc")]
    #[case::outside_home("/etc/zsh/viewer", "Add to /etc/zsh/viewer/.zshrc")]
    fn mistakes_label_follows_zdotdir(facts: Facts, #[case] zdotdir: &str, #[case] label: &str) {
        let env = SceneEnv {
            zdotdir: Some(zdotdir.into()),
            ..env(ShellKind::Zsh)
        };
        let scene = scene_for(&facts, &env).expect("`gti` can be aliased");
        assert_eq!(unix_separators(&choice(&scene).options[0].label), label);
    }

    /// fish reads `fish/config.fish` from `$XDG_CONFIG_HOME` if the variable is set, and from
    /// `~/.config` otherwise.
    #[rstest]
    #[case::unset(None, "Add to ~/.config/fish/config.fish")]
    #[case::inside_home(Some("/home/viewer/.xdg"), "Add to ~/.xdg/fish/config.fish")]
    #[case::outside_home(Some("/etc/xdg/viewer"), "Add to /etc/xdg/viewer/fish/config.fish")]
    fn mistakes_label_follows_config_home(
        facts: Facts,
        #[case] config_home: Option<&str>,
        #[case] label: &str,
    ) {
        let env = SceneEnv {
            config_home: config_home.map(PathBuf::from),
            ..env(ShellKind::Fish)
        };
        let scene = scene_for(&facts, &env).expect("`gti` can be aliased");
        assert_eq!(unix_separators(&choice(&scene).options[0].label), label);
    }

    /// The demo profiles show each kind of offer, and the tie profile shows the film without the
    /// scene. The ancient profile's typo happened in csh, which Atuin doesn't support, so its alias
    /// is for the profile's viewer shell.
    #[rstest]
    #[case::typical(
        DemoProfile::Typical,
        Some("(Add to ~/.config/fish/config.fish | I'll do better)")
    )]
    #[case::agent_heavy(
        DemoProfile::AgentHeavy,
        Some("(Add to ~/.config/fish/config.fish | I'll do better)")
    )]
    #[case::artisan(DemoProfile::Artisan, Some("(Add to ~/.zshrc | I'll do better)"))]
    #[case::ancient(DemoProfile::Ancient, Some("(Add to ~/.bashrc | I'll do better)"))]
    #[case::toddler(DemoProfile::Toddler, Some("(Copy alias | I'll do better)"))]
    #[case::insomniac(DemoProfile::Insomniac, Some("(Add to ~/.zshrc | I'll do better)"))]
    #[case::tie(DemoProfile::Tie, None)]
    #[case::solo(DemoProfile::Solo, Some("(Add to ~/.zshrc | I'll do better)"))]
    fn demo_profile_cases(
        year: WrappedYear,
        #[case] profile: DemoProfile,
        #[case] last: Option<&str>,
    ) {
        let facts = profile.facts(year);
        let scene = scene_for(&facts, &env(profile.viewer_shell()));
        let texts = scene.map(|scene| texts(&scene.steps));
        assert_eq!(texts.as_ref().and_then(|texts| texts.last()).map(String::as_str), last);
    }

    #[rstest]
    fn mistakes_none_without_typo(mut facts: Facts) {
        facts.history.typo = None;
        assert!(scene_for(&facts, &env(ShellKind::Zsh)).is_none());
    }

    /// A typo that has become a real command since the user mistyped it keeps its name.
    #[cfg(unix)]
    #[rstest]
    fn mistakes_none_when_typo_is_real_command(facts: Facts) {
        use std::os::unix::fs::PermissionsExt as _;

        // Next to the test binary, because a temporary directory can be on a mount that doesn't let
        // files run.
        let exe = std::env::current_exe().unwrap();
        let bin = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let env = SceneEnv {
            search_path: bin.path().as_os_str().to_owned(),
            ..env(ShellKind::Zsh)
        };
        assert!(scene_for(&facts, &env).is_some(), "`gti` isn't a command yet");

        let gti = bin.path().join("gti");
        fs::write(&gti, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&gti, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(scene_for(&facts, &env).is_none());
    }

    /// A typo that can't be an alias name in the shell, or an alias line too wide to preview on
    /// one line, gets the mistake without an offer.
    #[rstest]
    #[case::unsafe_name("./gti", "./git", "You mistyped ./gti for ./git 41 times.")]
    #[case::builtin("fg", "rg", "You mistyped fg for rg 41 times.")]
    #[case::too_wide(
        "gti",
        &"git".repeat(30),
        &format!("You mistyped gti for {} 41 times.", "git".repeat(30))
    )]
    fn unaliasable_typo_gets_no_offer(
        mut facts: Facts,
        #[case] name: &str,
        #[case] fix: &str,
        #[case] mistyped: &str,
    ) {
        facts.history.typo = Some(typo(name, fix));
        let scene = scene_for(&facts, &env(ShellKind::Zsh)).expect("the scene shows the typo");
        assert_eq!(texts(&scene.steps), ["mistkaes", mistyped, "Maybe slow down a little."]);
        assert_eq!(scene.ending, Ending::WaitForKey);
    }

    fn append(path: &str) -> Action {
        Action::AppendLine {
            path: path.into(),
            line: "alias gti='git'".to_owned(),
        }
    }

    fn copy() -> Action {
        Action::Copy("alias gti='git'".to_owned())
    }

    fn denied() -> ActionError {
        ActionError::Write(io::Error::from(io::ErrorKind::PermissionDenied))
    }

    fn no_clipboard() -> ActionError {
        ActionError::Copy(CopyError::Terminal(io::Error::other("no terminal")))
    }

    #[rstest]
    #[case::added(
        append("/home/viewer/.zshrc"),
        Ok(Performed::Done),
        "Added to ~/.zshrc. New shells will pick it up."
    )]
    #[case::added_in_a_demo(
        append("/home/viewer/.zshrc"),
        Ok(Performed::Simulated),
        "Added to ~/.zshrc. New shells will pick it up.\nThis is a demo, so nothing was written."
    )]
    #[case::not_written(
        append("/home/viewer/.zshrc"),
        Err(denied()),
        "Couldn't write ~/.zshrc: permission denied"
    )]
    #[case::outside_home(
        append("/etc/zsh/.zshrc"),
        Ok(Performed::Done),
        "Added to /etc/zsh/.zshrc. New shells will pick it up."
    )]
    #[case::already_there(
        append("/home/viewer/.zshrc"),
        Ok(Performed::AlreadyThere),
        "The alias is already in ~/.zshrc."
    )]
    #[case::copied(
        copy(),
        Ok(Performed::Done),
        "Copied the alias. Paste it into your shell's config to keep it."
    )]
    #[case::copied_in_a_demo(
        copy(),
        Ok(Performed::Simulated),
        "Copied the alias. Paste it into your shell's config to keep it.\nThis is a demo, so \
         nothing was copied."
    )]
    #[case::not_copied(
        copy(),
        Err(no_clipboard()),
        "Couldn't copy the alias: couldn't write to the terminal"
    )]
    fn report_cases(
        #[case] action: Action,
        #[case] outcome: Result<Performed, ActionError>,
        #[case] expected: &str,
    ) {
        let report = report(&action, &outcome, Some(Path::new(HOME)));
        assert_eq!(unix_separators(&report.to_string()), expected);
    }

    /// The demo's note is muted, so it reads as an aside.
    #[rstest]
    #[case::append(append("/home/viewer/.zshrc"))]
    #[case::copy(copy())]
    fn demo_note_is_muted(#[case] action: Action) {
        let report = report(&action, &Ok(Performed::Simulated), Some(Path::new(HOME)));
        let Some(Piece::Text { text, role }) = report.pieces().last() else {
            panic!("the report ends with the note: {report:?}");
        };
        assert!(text.starts_with("This is a demo"), "{text:?}");
        assert_eq!(*role, Role::Muted);
    }

    /// The report takes up no more rows than the screen keeps free below the choice, so nothing
    /// on the screen moves when the report appears.
    #[rstest]
    fn report_keeps_the_layout(
        facts: Facts,
        #[values("zsh", "fish", "nu")] shell: &str,
        #[values(Performed::Done, Performed::AlreadyThere, Performed::Simulated)]
        performed: Performed,
        #[values(Rect::new(0, 0, 80, 24), Rect::new(0, 0, 120, 40))] area: Rect,
    ) {
        let facts = typed_in(facts, Some(shell));
        let scene = scene_for(&facts, &env(ShellKind::Zsh)).expect("`gti` can be aliased");
        let mut player = Player::new(vec![scene], area);
        player.tick(std::time::Duration::from_secs(60));
        let top = |player: &Player| player.view().composition.cells[0].y;
        let before = top(&player);

        player.input(Input::Number(1));
        let action = player.take_action().expect("the first option has an action");
        player.action_done(report(&action, &Ok(performed), Some(Path::new(HOME))));
        player.tick(std::time::Duration::from_secs(60));
        assert_eq!(top(&player), before);
    }

    /// Either answer plays out, and then the next scene starts without a key.
    #[rstest]
    fn answering_moves_on_by_itself(facts: Facts, #[values(1, 2)] answer: u8) {
        let scene = scene_for(&facts, &env(ShellKind::Zsh)).expect("`gti` can be aliased");
        let next = Scene {
            name: "next",
            steps: vec![Step::Line(prose!("The next scene."))],
            ending: Ending::WaitForKey,
        };
        let mut player = Player::new(vec![scene, next], Rect::new(0, 0, 80, 24));
        let shown = |player: &Player| -> String {
            player.view().composition.cells.iter().map(|cell| cell.symbol.as_str()).collect()
        };
        player.tick(std::time::Duration::from_secs(60));
        assert!(shown(&player).contains("alias it"), "{}", shown(&player));

        player.input(Input::Number(answer));
        if let Some(action) = player.take_action() {
            player.action_done(report(&action, &Ok(Performed::Done), Some(Path::new(HOME))));
        }
        player.tick(std::time::Duration::from_secs(60));
        assert!(shown(&player).contains("The next scene."), "{}", shown(&player));
    }

    /// The report goes on the screen of the choice, which still fits above the prompt with the
    /// longest report.
    #[rstest]
    fn report_fits_above_the_prompt(
        facts: Facts,
        #[values("bash", "zsh", "fish", "nu", "xonsh", "powershell")] shell: &str,
        #[values(Rect::new(0, 0, 80, 24), Rect::new(0, 0, 120, 40))] area: Rect,
    ) {
        let facts = typed_in(facts, Some(shell));
        let scene = scene_for(&facts, &env(ShellKind::Zsh)).expect("`gti` can be aliased");
        let mut player = Player::new(vec![scene], area);
        player.tick(std::time::Duration::from_secs(60));
        player.input(Input::Number(1));
        let action = player.take_action().expect("the first option has an action");
        let long_error = ActionError::Write(io::Error::other("x".repeat(200)));
        player.action_done(report(&action, &Err(long_error), Some(Path::new(HOME))));
        player.tick(std::time::Duration::from_secs(60));

        let view = player.view();
        let prompt = prompt_line(area);
        assert!(view.composition.cells.iter().all(|cell| cell.y < prompt.y));
        let shown: String =
            view.composition.cells.iter().map(|cell| cell.symbol.as_str()).collect();
        assert!(shown.contains("Couldn't"), "{shown}");
    }
}
