use std::future::{self, Future};
use std::io::{self, IsTerminal as _, Write as _};
use std::sync::Arc;

use atuin_client::database::Sqlite;
use atuin_client::settings::Settings;
use atuin_common::logs::LogConfig;
use atuin_wrapped_film::Terminals;
use eyre::{Result, ensure};
use futures_util::future::Either;
use jiff::Timestamp;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tracing::instrument;

use self::alias::Effects;
pub use self::demo::DemoProfile;
use self::facts::Facts;
use self::facts::load::{self, CountedRows, load_facts};
use self::period::WrappedYear;
use self::player::final_card::FinalCard;
use self::player::logo::Logo;
use self::player::palette::Palette;
use self::player::prose::Prose;
use self::player::script::Action;
use self::player::terminal::{Feature, play};
use self::scenes::intro::intro;
use self::scenes::{SceneEnv, detect_viewer_shell, mistakes};
use self::summary::SummaryCard;
use self::verdict::Verdicts;
use self::verdict::age::AgeExplanation;
use crate::i18n::fl;

mod alias;
mod content;
mod demo;
mod facts;
mod period;
mod player;
mod scenes;
mod sidecar;
mod summary;
mod verdict;
mod wording;

/// Which version of the film plays on a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum Mode {
    /// The gfx version in the terminals where it's known to play well, and the TUI version elsewhere
    #[default]
    Auto,
    /// The gfx version in any terminal that can show it, or an error
    Gfx,
    /// The TUI version
    Tui,
}

/// Plays the year in the terminal full screen, or prints the year's summary card when stdout isn't
/// a terminal.
///
/// `mode` picks the version of the film. `demo` plays the film on a synthetic user's facts, and only debug builds accept it. An action
/// that the viewer picks in a demo, such as adding an alias or copying the card, changes nothing.
/// For a year in which the film wouldn't show any scene, both paths print a message that says so.
#[instrument(level = "trace", skip_all, err(level = "debug"))]
pub async fn run(
    year: Option<i32>,
    mode: Mode,
    demo: Option<DemoProfile>,
    db: &Sqlite,
    settings: Arc<Settings>,
) -> Result<()> {
    run_on(StdoutTarget::detect(), year, mode, demo, db, settings).await
}

/// Plays the year in the terminal full screen if `stdout` is a terminal, or prints the year's
/// summary card otherwise.
async fn run_on(
    stdout: StdoutTarget,
    year: Option<i32>,
    mode: Mode,
    demo: Option<DemoProfile>,
    db: &Sqlite,
    settings: Arc<Settings>,
) -> Result<()> {
    check_demo(demo)?;
    let now = Timestamp::now().to_zoned_datetime(settings.timezone.time_zone());
    let year = WrappedYear::resolve(year, &now)?;
    let number = year.year;
    // A demo takes the viewer's shell from its profile, so that the demo never runs a command to
    // look the shell up.
    let shell = demo.map_or_else(detect_viewer_shell, DemoProfile::viewer_shell);
    let env = SceneEnv::detect(shell);
    let facts = match demo {
        Some(profile) => Either::Left(future::ready(Ok(profile.facts(year)))),
        None => match own_facts(&settings, db, year, &env).await? {
            Some(facts) => Either::Right(facts),
            None => return write_empty_year(&mut io::stdout().lock(), number),
        },
    };
    if stdout == StdoutTarget::Other {
        return print_card(&facts.await?, &mut io::stdout().lock());
    }

    let opening = move |logo| intro(number, logo);
    let effects = effects(demo);
    let build = |facts: &Facts| feature(facts, &env, effects);
    let perform = |action: &Action| perform_action(action, effects, &env);
    let facts: sidecar::LoadFacts<'_> = Box::pin(facts);
    let terminals = match mode {
        Mode::Auto => Terminals::Proven,
        Mode::Gfx => Terminals::Any,
        Mode::Tui => return play(opening, facts, build, perform).await,
    };
    // The shader film plays when the terminal and the GPU can; otherwise the facts, maybe still
    // loading, go on to the cell film.
    let played = sidecar::play(number, demo.is_some(), facts, terminals, &build, &perform).await?;
    let facts = match played {
        sidecar::Outcome::Played => return Ok(()),
        sidecar::Outcome::Declined(facts) => facts,
    };
    play(opening, facts, build, perform).await
}

/// The facts of the viewer's own `year` for the film or the card, which can still be loading, or
/// `None` if the film wouldn't show any scene between the intro and the outro.
///
/// The facts of a year with commands finish loading as the intro plays. A year without commands
/// can only have scenes from threads, so its facts load first to tell whether the film has a
/// scene.
async fn own_facts<'a>(
    settings: &'a Arc<Settings>,
    db: &'a Sqlite,
    year: WrappedYear,
    env: &SceneEnv,
) -> Result<Option<impl Future<Output = Result<Facts>> + use<'a>>> {
    let rows = CountedRows::of(db, &year).await?;
    if !rows.is_empty() {
        // The totals scene shows for any counted command, so the film isn't empty.
        return Ok(Some(Either::Left(rows.load_facts(settings, db, year))));
    }
    let facts = rows.load_facts(settings, db, year).await?;
    let has_scene = !scenes::of_the_year(&facts, &Verdicts::of(&facts), env).is_empty();
    Ok(has_scene.then(|| Either::Right(future::ready(Ok(facts)))))
}

/// Writes the message for a `year` in which Atuin didn't find any history to `out`.
fn write_empty_year(out: &mut impl io::Write, year: i16) -> Result<()> {
    writeln!(out, "{}", fl!("wrapped-history-empty", year = year))?;
    Ok(())
}

/// The facts of `year`: the facts of the demo profile `demo` if there's one, and the user's own
/// facts otherwise.
async fn year_facts(
    demo: Option<DemoProfile>,
    settings: &Arc<Settings>,
    db: &Sqlite,
    year: WrappedYear,
) -> Result<Facts> {
    match demo {
        Some(profile) => Ok(profile.facts(year)),
        None => load_facts(settings, db, load::read_history(db, &year).await?, year).await,
    }
}

/// Prints the candidates for the manners quotes of the year instead of playing the film, so that
/// the user can judge the quotes on their own prompts.
///
/// It also prints the lines that the totals count but that no quote can use. It shows each line as
/// the film would show it, and only debug builds accept it.
pub async fn explain_quotes(year: Option<i32>, settings: &Settings) -> Result<()> {
    check_explain_quotes()?;
    let now = Timestamp::now().to_zoned_datetime(settings.timezone.time_zone());
    let year = WrappedYear::resolve(year, &now)?;
    load::explain_quotes(settings, &year, &mut io::stdout()).await
}

/// Rejects `--explain-quotes` in a build that isn't for debugging.
fn check_explain_quotes() -> Result<()> {
    ensure!(cfg!(debug_assertions), "--explain-quotes is only available in debug builds");
    Ok(())
}

/// What the film's actions do when the viewer picks them.
///
/// A demo plays on synthetic facts, so its actions change nothing.
const fn effects(demo: Option<DemoProfile>) -> Effects {
    match demo {
        Some(_) => Effects::Simulated,
        None => Effects::Real,
    }
}

/// Performs an action that the viewer picked, and returns the line that tells the viewer how it
/// went.
fn perform_action(action: &Action, effects: Effects, env: &SceneEnv) -> Prose {
    mistakes::report(action, &alias::perform(action, effects), env.home.as_deref())
}

/// The logging for `atuin wrapped`, which keeps log lines off the screen while the film plays.
pub fn log_config() -> LogConfig {
    StdoutTarget::detect().log_config()
}

/// What stdout is connected to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StdoutTarget {
    Terminal,
    Other,
}

impl StdoutTarget {
    /// What stdout is connected to now.
    fn detect() -> Self {
        if io::stdout().is_terminal() {
            Self::Terminal
        } else {
            Self::Other
        }
    }

    /// The logging for `atuin wrapped` when stdout is connected to `self`.
    fn log_config(self) -> LogConfig {
        match self {
            // The film plays on a terminal. A log line on stderr would scroll the film, and the
            // cells that don't change would stay where the scroll left them.
            Self::Terminal => LogConfig {
                file: None,
                stderr: None,
            },
            Self::Other => LogConfig::stderr_only(),
        }
    }
}

/// Rejects a `demo` in a build that isn't for debugging.
fn check_demo(demo: Option<DemoProfile>) -> Result<()> {
    if demo.is_some() {
        ensure!(cfg!(debug_assertions), "--demo is only available in debug builds");
    }
    Ok(())
}

/// Prints how the user's tools and slang make up the terminal age of the year instead of playing
/// the film, so that the user can check the age's drivers on their own data.
///
/// `demo` explains a synthetic user's age instead. Only debug builds accept it.
pub async fn explain_age(
    year: Option<i32>,
    demo: Option<DemoProfile>,
    db: &Sqlite,
    settings: Arc<Settings>,
) -> Result<()> {
    check_explain_age()?;
    let now = Timestamp::now().to_zoned_datetime(settings.timezone.time_zone());
    let year = WrappedYear::resolve(year, &now)?;
    let facts = year_facts(demo, &settings, db, year).await?;
    let mut out = io::stdout().lock();
    match AgeExplanation::of(&facts.history.tools, facts.slang.as_ref(), facts.year.year) {
        Ok(explanation) => write!(out, "{explanation}")?,
        Err(too_few) => writeln!(
            out,
            "There's no terminal age to explain for {}: Atuin found {too_few}.",
            facts.year.year
        )?,
    }
    Ok(())
}

/// Rejects `--explain-age` in a build that isn't for debugging.
fn check_explain_age() -> Result<()> {
    ensure!(cfg!(debug_assertions), "--explain-age is only available in debug builds");
    Ok(())
}

/// The film after the intro: its scenes, and the summary card, which copies through `effects`.
fn feature(facts: &Facts, env: &SceneEnv, effects: Effects) -> Feature {
    let verdicts = Verdicts::of(facts);
    Feature {
        scenes: scenes::all(facts, &verdicts, env),
        card: Box::new(FilmCard {
            card: SummaryCard::new(facts, &verdicts),
            effects,
        }),
    }
}

/// The summary card as the film's final card, which copies its text version.
struct FilmCard {
    card: SummaryCard,
    effects: Effects,
}

impl FinalCard for FilmCard {
    fn draw(&self, logo: Option<&mut Logo>, palette: &Palette, area: Rect, buf: &mut Buffer) {
        self.card.draw(logo, palette, area, buf);
    }

    fn copy(&self) -> Result<()> {
        alias::perform(&Action::Copy(self.card.text().to_string()), self.effects)?;
        Ok(())
    }
}

/// Prints the text version of the summary card of `facts` to `out`.
fn print_card(facts: &Facts, out: &mut impl io::Write) -> Result<()> {
    let card = SummaryCard::new(facts, &Verdicts::of(facts));
    write!(out, "{}", card.text())?;
    Ok(())
}

/// `text` with `/` in the place of the platform's path separator, so that a test can compare a
/// path that the film shows with the path as Unix writes it.
#[cfg(test)]
fn unix_separators(text: &str) -> String {
    text.replace(std::path::MAIN_SEPARATOR, "/")
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;

    use atuin_client::history::History;
    use atuin_common::path::AbsPathBuf;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::*;
    use crate::command::client::wrapped::alias::ShellKind;
    use crate::command::client::wrapped::facts::activity::Activity;
    use crate::command::client::wrapped::facts::history::{AuthorStats, ToolUsage};
    use crate::command::client::wrapped::player::script::{Choice, Step};
    use crate::command::client::wrapped::wording::Noun;

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// A home directory that is removed with everything in it when the test ends.
    #[fixture]
    fn home() -> TempDir {
        tempfile::tempdir().expect("a temporary home directory")
    }

    /// A Zsh user in `home`, on whose search path no command is found.
    ///
    /// The typical demo profile's typo happened in fish, so its alias goes to fish's rc file.
    fn env(home: &TempDir) -> SceneEnv {
        SceneEnv {
            home: Some(home.path().to_owned()),
            zdotdir: None,
            config_home: None,
            shell: ShellKind::Zsh,
            search_path: OsString::new(),
        }
    }

    /// Settings whose data directory is `home`, in which no threads database exists.
    fn settings_in(home: &TempDir) -> Arc<Settings> {
        let mut settings = Settings::utc();
        settings.data_dir = AbsPathBuf::new(home.path()).unwrap();
        Arc::new(settings)
    }

    /// A database whose history holds `rows`.
    async fn database(settings: &Settings, rows: &[History]) -> Sqlite {
        let db = Sqlite::in_memory(settings.local_timeout).await.unwrap();
        db.save_bulk(rows).await.unwrap();
        db
    }

    /// A command that the user ran at 10:00 UTC on `day`.
    fn command_on(day: jiff::civil::Date) -> History {
        let at = day.at(10, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap().timestamp();
        History::import().timestamp(at).command("ls").cwd("/home/u").exit(0).build().into()
    }

    /// A row that fish imported at 9:30 UTC on `day`, with the time that its history file recorded.
    fn fish_import_on(day: jiff::civil::Date) -> History {
        let at = day.at(9, 30, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap().timestamp();
        History::import().shell("fish").timestamp(at).command("cargo build").build().into()
    }

    /// The facts of the `Tie` profile without any commands.
    fn without_commands(year: WrappedYear) -> Facts {
        let mut facts = DemoProfile::Tie.facts(year);
        facts.history.user = AuthorStats::default();
        facts.history.agent = AuthorStats::default();
        facts.history.first_command = None;
        facts.history.longest_command = None;
        facts.history.user_activity = Activity::default();
        facts.activity = Activity::default();
        facts.history.tools = ToolUsage::default();
        facts
    }

    /// A year without commands or threads doesn't have any scene before the outro.
    #[rstest]
    fn a_year_without_commands_or_threads_has_no_scene(year: WrappedYear, home: TempDir) {
        let facts = without_commands(year);
        assert!(facts.threads.is_none());

        let scenes = scenes::of_the_year(&facts, &Verdicts::of(&facts), &env(&home));
        let names: Vec<&str> = scenes.iter().map(|scene| scene.name).collect();
        assert_eq!(names, [] as [&str; 0]);
    }

    /// A year with threads and without commands has scenes, and its card shows the threads.
    #[rstest]
    fn threads_without_commands_have_a_scene(year: WrappedYear, home: TempDir) {
        let mut facts = without_commands(year.clone());
        facts.threads = DemoProfile::Typical.facts(year).threads;

        assert!(!scenes::of_the_year(&facts, &Verdicts::of(&facts), &env(&home)).is_empty());
        let mut out = Vec::new();
        print_card(&facts, &mut out).expect("writing to a Vec can't fail");
        let card = String::from_utf8(out).expect("the card is UTF-8");
        assert!(card.contains("Threads"), "{card}");
    }

    /// Neither the film nor the card shows for a year without any history, and the caller prints
    /// the message.
    #[rstest]
    #[case::no_rows(vec![])]
    #[case::rows_of_another_year(vec![command_on(date(2025, 12, 31))])]
    #[case::made_up_import_rows(
        (0..3)
            .map(|millis| {
                let at = date(2026, 11, 28).at(21, 14, 0, millis * 1_000_000);
                let at = at.to_zoned_datetime(TimeZone::UTC).unwrap().timestamp();
                History::import().shell("bash").timestamp(at).command("make").build().into()
            })
            .collect()
    )]
    #[tokio::test]
    async fn an_empty_year_skips_the_film(
        year: WrappedYear,
        home: TempDir,
        #[case] rows: Vec<History>,
    ) {
        let settings = settings_in(&home);
        let db = database(&settings, &rows).await;

        let facts = own_facts(&settings, &db, year, &env(&home)).await.unwrap();
        assert!(facts.is_none());
    }

    /// The film plays for a year with a command, whether Atuin recorded the command or an importer
    /// took it from a history file that recorded its time. The film tells the totals, and the card
    /// shows the user's commands.
    #[rstest]
    #[case::a_recorded_command(vec![command_on(date(2026, 3, 1))])]
    #[case::imports_with_recorded_times(
        vec![fish_import_on(date(2026, 2, 3)), fish_import_on(date(2026, 2, 4))]
    )]
    #[tokio::test]
    async fn a_year_with_a_command_plays_the_film(
        year: WrappedYear,
        home: TempDir,
        #[case] rows: Vec<History>,
    ) {
        let settings = settings_in(&home);
        let db = database(&settings, &rows).await;

        let facts = own_facts(&settings, &db, year, &env(&home)).await.unwrap();
        let facts = facts.expect("the film plays").await.unwrap();
        assert_eq!(usize::try_from(facts.history.user.commands), Ok(rows.len()));
        let scenes = scenes::of_the_year(&facts, &Verdicts::of(&facts), &env(&home));
        assert!(scenes.iter().any(|scene| scene.name == "totals"), "{scenes:#?}");
        let mut out = Vec::new();
        print_card(&facts, &mut out).expect("writing to a Vec can't fail");
        let card = String::from_utf8(out).expect("the card is UTF-8");
        let commands = Noun::new(facts.history.user.commands, "command");
        let row = format!("You           {} {commands}", facts.history.user.commands);
        assert!(card.contains(&row), "{card}");
    }

    #[rstest]
    fn empty_year_message() {
        let mut out = Vec::new();
        write_empty_year(&mut out, 2019).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Atuin didn't find any history from 2019.\nMaybe 'atuin import' could help you import \
             your previous history 🪄\n"
        );
    }

    /// A year that hasn't started fails before `atuin wrapped` picks between the film and the
    /// printed card.
    #[rstest]
    #[tokio::test]
    async fn printed_card_rejects_a_future_year(home: TempDir) {
        let settings = settings_in(&home);
        let db = database(&settings, &[]).await;

        let result = run_on(StdoutTarget::Other, Some(9999), Mode::Auto, None, &db, settings).await;
        assert_eq!(
            result.map_err(|err| err.to_string()),
            Err("9999 hasn't started yet".to_owned())
        );
    }

    #[rstest]
    fn a_year_with_commands_has_the_scenes(year: WrappedYear, home: TempDir) {
        let facts = DemoProfile::Typical.facts(year);

        let scenes = feature(&facts, &env(&home), Effects::Simulated).scenes;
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

    /// A demo's card reports a copy without putting anything on the clipboard.
    #[rstest]
    fn demo_card_copies_nothing(year: WrappedYear, home: TempDir) {
        let facts = DemoProfile::Typical.facts(year);
        let card = feature(&facts, &env(&home), Effects::Simulated).card;
        assert!(card.copy().is_ok());
    }

    /// When stdout isn't a terminal, `atuin wrapped` prints the card's text version.
    #[rstest]
    fn non_terminal_prints_card_text(
        year: WrappedYear,
        #[values(DemoProfile::Typical, DemoProfile::Solo)] profile: DemoProfile,
    ) {
        let facts = profile.facts(year);
        let mut out = Vec::new();
        print_card(&facts, &mut out).expect("writing to a Vec can't fail");

        let printed = String::from_utf8(out).expect("the card is UTF-8");
        let card = SummaryCard::new(&facts, &Verdicts::of(&facts));
        assert_eq!(printed, card.text().to_string());
        assert!(printed.starts_with('╭') && printed.ends_with("╯\n"), "{printed}");
        assert!(printed.contains("ATUIN WRAPPED 2026"), "{printed}");
    }

    #[rstest]
    #[case::demo(Some(DemoProfile::Typical), Effects::Simulated)]
    #[case::own_history(None, Effects::Real)]
    fn effects_cases(#[case] demo: Option<DemoProfile>, #[case] expected: Effects) {
        assert_eq!(effects(demo), expected);
    }

    /// The action of the option that adds the alias, in the mistakes scene of the demo.
    fn add_alias(year: WrappedYear, env: &SceneEnv) -> Action {
        let facts = DemoProfile::Typical.facts(year);
        let scenes = feature(&facts, env, Effects::Simulated).scenes;
        let mistakes = scenes.iter().find(|scene| scene.name == "mistakes");
        let mistakes = mistakes.expect("the typical profile has a typo");
        let choice = mistakes.steps.iter().find_map(|step| match step {
            Step::Choice(Choice { options }) => options[0].action.clone(),
            _ => None,
        });
        choice.expect("the first option adds the alias")
    }

    /// Picking "Add to ~/.config/fish/config.fish" in a demo reports success without writing any
    /// file.
    #[rstest]
    fn demo_alias_writes_nothing(year: WrappedYear, home: TempDir) {
        let env = env(&home);
        let action = add_alias(year, &env);

        let report = perform_action(&action, effects(Some(DemoProfile::Typical)), &env);
        assert_eq!(
            unix_separators(&report.to_string()),
            "Added to ~/.config/fish/config.fish. New shells will pick it up.\nThis is a demo, so \
             nothing was written."
        );
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
    }

    /// Picking "Add to ~/.config/fish/config.fish" on the viewer's own history appends the alias
    /// to `config.fish`.
    #[rstest]
    fn own_alias_appends_to_the_rc_file(year: WrappedYear, home: TempDir) {
        let env = env(&home);
        let rc = home.path().join(".config/fish/config.fish");
        fs::create_dir_all(rc.parent().unwrap()).unwrap();
        fs::write(&rc, "set -gx EDITOR vim").unwrap();
        let action = add_alias(year, &env);

        let report = perform_action(&action, effects(None), &env);
        assert_eq!(
            unix_separators(&report.to_string()),
            "Added to ~/.config/fish/config.fish. New shells will pick it up."
        );
        assert_eq!(
            fs::read_to_string(&rc).unwrap(),
            "set -gx EDITOR vim\n# Added by Atuin Wrapped\nalias gti 'git'\n"
        );
    }

    /// A write error shows in the scene.
    #[rstest]
    fn own_alias_reports_a_write_error(year: WrappedYear, home: TempDir) {
        let env = env(&home);
        // A directory in the place of the rc file can't be appended to, even by `root`.
        fs::create_dir_all(home.path().join(".config/fish/config.fish")).unwrap();
        let action = add_alias(year, &env);

        let report = unix_separators(&perform_action(&action, effects(None), &env).to_string());
        assert!(report.starts_with("Couldn't write ~/.config/fish/config.fish: "), "{report}");
    }

    #[rstest]
    fn film_keeps_logs_off_the_screen() {
        let config = StdoutTarget::Terminal.log_config();
        assert!(config.stderr.is_none(), "{config:?}");
    }

    #[rstest]
    fn printed_stats_keep_logs_on_stderr() {
        let config = StdoutTarget::Other.log_config();
        assert!(config.stderr.is_some(), "{config:?}");
    }

    #[rstest]
    fn explain_age_needs_a_debug_build() {
        let checked = check_explain_age().map_err(|err| err.to_string());
        let expected = if cfg!(debug_assertions) {
            Ok(())
        } else {
            Err("--explain-age is only available in debug builds".to_owned())
        };
        assert_eq!(checked, expected);
    }

    /// A demo plays on a terminal and prints its card elsewhere, in debug builds only.
    #[rstest]
    #[case::no_demo(None, Ok(()))]
    #[cfg_attr(debug_assertions, case::demo(Some(DemoProfile::Typical), Ok(())))]
    #[cfg_attr(
        not(debug_assertions),
        case::demo_in_a_release_build(
            Some(DemoProfile::Typical),
            Err("--demo is only available in debug builds")
        )
    )]
    fn check_demo_cases(#[case] demo: Option<DemoProfile>, #[case] expected: Result<(), &str>) {
        let checked = check_demo(demo).map_err(|err| err.to_string());
        assert_eq!(checked, expected.map_err(str::to_owned));
    }

    #[rstest]
    fn explain_quotes_needs_a_debug_build() {
        let checked = check_explain_quotes().map_err(|err| err.to_string());
        let expected = if cfg!(debug_assertions) {
            Ok(())
        } else {
            Err("--explain-quotes is only available in debug builds".to_owned())
        };
        assert_eq!(checked, expected);
    }
}
