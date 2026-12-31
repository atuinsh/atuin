//! The shader film: atuin runs itself as the side-car (`atuin wrapped-gfx`), which plays the film
//! when the terminal and the GPU can, and the cell film plays otherwise.
//!
//! This module maps the scenes, the facts, the verdicts and the summary card to the side-car's
//! wire (`atuin_wrapped_film::wire`) and keeps the actions themselves: the side-car only sees an id
//! per action, and asks for the action by its id when the viewer picks it. Copying the card is one
//! more action, whose report is her notice.
#![cfg_attr(
    not(all(unix, feature = "wrapped-gfx")),
    allow(dead_code, unused_imports, reason = "only the side-car reads the wire mapping")
)]

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use atuin_client::history::HistoryImported;
use atuin_common::path::DisplayRichExt as _;
use atuin_wrapped_film::{Terminals, wire};
use eyre::Result;
use futures_util::FutureExt as _;
use futures_util::future::BoxFuture;
use jiff::Timestamp;
use jiff::tz::{Offset, TimeZone};
use parking_lot::Mutex;
use ratatui::buffer::{Buffer, CellWidth as _};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use super::content::logotype::LOGOTYPE;
use super::facts::Facts;
use super::facts::activity::Activity;
use super::facts::history::{AuthorStats, HistoryFacts};
use super::facts::threads::ThreadSummary;
use super::player::final_card::{FinalCard, Notice};
use super::player::palette::{ColorDepth, Floods, Gradient, Palette};
use super::player::prose::{Beat, Piece, Prose, Role};
use super::player::script::{
    Action, Art, ChoiceOption, Columns, Cue, Ending, Flood, ListPart, LogoForm, Reveals, Scene,
    Step, Wrap,
};
use super::player::terminal::Feature;
use super::player::{draw, ticker, timing};
use super::scenes::intro::intro;
use super::summary::{CARD_HEIGHT, CARD_WIDTH, SummaryCard};
use super::verdict::age::{AgeRange, HabitDirection, Habits, TerminalAge};
use super::verdict::{
    CommandsArchetype, Comparison, FailuresArchetype, MannersArchetype, Rival, SleepSchedule,
    Verdicts,
};

/// The facts, maybe still loading.
pub type LoadFacts<'a> = Pin<Box<dyn Future<Output = Result<Facts>> + Send + 'a>>;

pub enum Outcome<'a> {
    /// The shader film played to its end.
    Played,
    /// Play the cell film with these facts.
    Declined(LoadFacts<'a>),
}

/// The card's copy: its id, after every action's, and the card, which copies itself.
type CardCopy = (wire::ActionId, Arc<dyn FinalCard>);

/// What the side-car can ask for, by id: an action's id is its index.
struct Performs {
    actions: Vec<Action>,
    card: Option<CardCopy>,
}

/// Plays the film with the shader side-car if it can play here, in one of `terminals`.
///
/// `build` and `perform` are the cell film's: the feature after the intro, and the line that
/// tells the viewer how an action went.
///
/// # Errors
/// The facts failed to load, or the side-car failed after its first frame. With
/// [`Terminals::Any`], the shader film couldn't play.
#[cfg(all(unix, feature = "wrapped-gfx"))]
pub async fn play<'a>(
    year: i16,
    demo: bool,
    facts: LoadFacts<'a>,
    terminals: Terminals,
    build: &'a (dyn Fn(&Facts) -> Feature + Sync),
    perform: &'a (dyn Fn(Action) -> BoxFuture<'a, Prose> + Sync),
) -> Result<Outcome<'a>> {
    use atuin_common::env;
    use atuin_wrapped_film::driver::{self, DriverError, Launch};
    use atuin_wrapped_film::{Locate, Located};

    let located = atuin_wrapped_film::locate(&Locate {
        current_exe: atuin_common::os::process::current_exe().ok(),
    });
    let binary = match located {
        Located::Found(binary) => binary,
        Located::Missing => {
            return declined(facts, terminals, "Atuin couldn't find its own executable");
        }
    };
    let home = atuin_common::dirs::try_home_dir().ok();
    let mut intro = Vec::new();
    let film = film_start(year, demo, home.as_deref(), &mut intro);
    let performs = Arc::new(Mutex::new(Performs {
        actions: intro.clone(),
        card: None,
    }));
    let scenes = {
        let performs = Arc::clone(&performs);
        move |facts: &Facts| {
            let mut actions = intro.clone();
            let (scenes, card) = film_scenes(facts, build(facts), home.as_deref(), &mut actions);
            // The driver builds the scenes once.
            *performs.lock() = Performs { actions, card };
            scenes
        }
    };
    let mut report = move |id: wire::ActionId| {
        let performs = performs.lock();
        let card = performs.card.as_ref().filter(|(copy, _)| *copy == id);
        let card = card.map(|(_, card)| Arc::clone(card));
        let action = usize::try_from(id.0).ok().and_then(|id| performs.actions.get(id)).cloned();
        drop(performs);

        async move {
            if let Some(card) = card {
                return copied(&card.copy().await);
            }
            match action {
                Some(action) => prose(&perform(action).await),
                None => wire::Prose::default(),
            }
        }
        .boxed()
    };
    let launch = Launch {
        binary,
        film,
        load: facts,
        remote: ["SSH_CONNECTION", "SSH_TTY"].into_iter().any(|name| env::var_os(name).is_some()),
        terminals,
    };
    match driver::play(launch, &scenes, &mut report).await {
        Ok(driver::Outcome::Played { exit, .. }) => {
            // The side-car ended for a signal that this process passed on to it, after its
            // teardown; this process ends the same way.
            if let Some(code) = exit.code().filter(|code| *code > 128) {
                std::process::exit(code);
            }
            Ok(Outcome::Played)
        }
        Ok(driver::Outcome::Declined { load, reason }) => {
            tracing::debug!(?reason, "the shader film declined");
            match reason {
                Some(reason) => declined(load, terminals, reason.detail),
                None => declined(load, terminals, "the side-car stopped before it played"),
            }
        }
        Ok(driver::Outcome::LoadFailed(err)) => Err(err),
        Err(err @ (DriverError::Failed(_) | DriverError::Crashed(_))) => {
            Err(eyre::Report::new(err).wrap_err(TUI_INSTEAD))
        }
        Err(err @ (DriverError::Spawn { .. } | DriverError::Io(_))) => Err(err.into()),
    }
}

/// The shader film plays on unix terminals only, and only with the `wrapped-gfx` feature.
#[cfg(not(all(unix, feature = "wrapped-gfx")))]
#[expect(clippy::unused_async, reason = "the same signature as with the side-car")]
pub async fn play<'a>(
    _year: i16,
    _demo: bool,
    facts: LoadFacts<'a>,
    terminals: Terminals,
    _build: &'a (dyn Fn(&Facts) -> Feature + Sync),
    _perform: &'a (dyn Fn(Action) -> BoxFuture<'a, Prose> + Sync),
) -> Result<Outcome<'a>> {
    declined(facts, terminals, "this build of Atuin can't play the gfx version")
}

/// The advice for a viewer whose terminal can't play the gfx version.
const TUI_INSTEAD: &str = "`atuin wrapped --mode tui` plays the TUI version";

/// The facts for the cell film after the shader film declined for `detail`, or an error with
/// [`Terminals::Any`], which insists on the shader film.
fn declined<D>(facts: LoadFacts<'_>, terminals: Terminals, detail: D) -> Result<Outcome<'_>>
where
    D: std::fmt::Display + std::fmt::Debug + Send + Sync + 'static,
{
    match terminals {
        Terminals::Proven => Ok(Outcome::Declined(facts)),
        Terminals::Any => Err(eyre::Report::msg(detail).wrap_err(
            "the gfx version can't play here; `atuin wrapped --mode tui` plays the TUI version",
        )),
    }
}

/// Her notice of how the copy went, as the report's line.
fn copied(copy: &Result<()>) -> wire::Prose {
    if let Err(err) = copy {
        tracing::debug!(%err, "copying the final card failed");
    }
    wire::Prose(vec![wire::Piece::Text {
        text: Notice::of_copy(copy).prompt().text.to_owned(),
        role: wire::Role::Muted,
    }])
}

/// The first message: the intro and the film's words, pacing and colours.
fn film_start(
    year: i16,
    demo: bool,
    home: Option<&Path>,
    actions: &mut Vec<Action>,
) -> wire::FilmStart {
    wire::FilmStart {
        protocol: atuin_wrapped_film::PROTOCOL,
        year,
        demo,
        // The side-car draws its own vector logo, so the form of the logo doesn't matter.
        intro: scene(&intro(year, LogoForm::Text), home, actions),
        strings: strings(),
        timing: film_timing(),
        palette: palette(),
    }
}

/// The feature's scenes, then the scene of its card as `Film::add_feature` appends it, with the
/// facts and verdicts that their looks draw from; and the card, which copies itself.
fn film_scenes(
    facts: &Facts,
    feature: Feature,
    home: Option<&Path>,
    actions: &mut Vec<Action>,
) -> (wire::FilmScenes, Option<CardCopy>) {
    let Feature { scenes, card } = feature;
    let ends = Scene {
        name: "final card",
        steps: vec![],
        ending: Ending::Final,
    };
    let scenes = scenes.iter().chain([&ends]).map(|it| scene(it, home, actions)).collect();
    let copy = wire::ActionId(u32::try_from(actions.len()).unwrap_or(u32::MAX));
    let wire = wire::FilmScenes {
        scenes,
        facts: film_facts(facts),
        verdicts: verdicts(facts),
        card: Some(summary_card(facts, copy)),
    };
    (wire, Some((copy, Arc::from(card))))
}

/// The summary card that `feature` ends the film with, as it draws, read back cell by cell, and
/// the text that copying it puts on the clipboard.
fn summary_card(facts: &Facts, copy: wire::ActionId) -> wire::Card {
    let card = SummaryCard::new(facts, &Verdicts::of(facts));
    let area = Rect::new(0, 0, CARD_WIDTH, CARD_HEIGHT);
    let probe = probe();
    let mut buf = Buffer::empty(area);
    draw::draw_stage(&probe, area, &mut buf);
    card.draw(None, &probe, area, &mut buf);
    let logo = logotype_at(&buf);
    let runs = (1..CARD_HEIGHT - 1).flat_map(|row| card_row(&buf, &probe, row, logo)).collect();
    wire::Card {
        cols: CARD_WIDTH,
        rows: CARD_HEIGHT,
        logo: logo.map(|logo| wire::CardRect {
            col: logo.x,
            row: logo.y,
            cols: logo.width,
            rows: logo.height,
        }),
        runs,
        text: card.text().to_string(),
        copy,
    }
}

/// Her palette with a colour of its own for each look that a card cell can have, none of which
/// her true colours use, so that a drawn cell names its look.
fn probe() -> Palette {
    Palette {
        stage: Color::Indexed(0),
        text: Color::Indexed(1),
        muted: Color::Indexed(2),
        emphasis: Color::Indexed(3),
        value: Color::Indexed(4),
        code: Color::Indexed(5),
        brand: Color::Indexed(6),
        frame: Color::Indexed(7),
        heading: Gradient::Stops { colors: &[8] },
        ..Palette::new(ColorDepth::TrueColor)
    }
}

/// Where the card's logotype is drawn, which is where her logo image goes.
fn logotype_at(buf: &Buffer) -> Option<Rect> {
    let size = LOGOTYPE.size();
    let cells: Vec<_> = LOGOTYPE.truecolor.cells().collect();
    let drawn_at = |x: u16, y: u16| {
        cells.iter().all(|cell| {
            let at = (x.saturating_add(cell.column), y.saturating_add(cell.row));
            buf.cell(at).is_some_and(|drawn| drawn.symbol().chars().eq([cell.glyph]))
        })
    };
    let area = buf.area;
    let (x, y) = area.positions().map(|at| (at.x, at.y)).find(|&(x, y)| drawn_at(x, y))?;
    Some(Rect::new(x, y, size.width, size.height))
}

/// The runs of text on `row` inside the card's frame, outside `logo`. A blank between two cells
/// of one look joins them, so a letter-spaced title is one run.
fn card_row(buf: &Buffer, probe: &Palette, row: u16, logo: Option<Rect>) -> Vec<wire::CardRun> {
    let mut runs: Vec<wire::CardRun> = Vec::new();
    let mut open = false;
    let mut blanks = String::new();
    let mut col = 1;
    while col < CARD_WIDTH - 1 {
        let at = (col, row);
        let cell = &buf[at];
        let width = cell.cell_width().max(1);
        col = col.saturating_add(width);
        if logo.is_some_and(|logo| logo.contains(at.into())) {
            open = false;
            continue;
        }
        let blank = cell.bg == probe.stage && cell.symbol().chars().all(char::is_whitespace);
        if blank {
            blanks.push_str(&" ".repeat(usize::from(width)));
            continue;
        }
        let look = card_look(cell, probe);
        match runs.last_mut() {
            Some(run) if open && run.look == look => {
                run.text.push_str(&blanks);
                run.text.push_str(cell.symbol());
            }
            Some(_) | None => runs.push(wire::CardRun {
                col: at.0,
                row,
                text: cell.symbol().to_owned(),
                look,
            }),
        }
        open = true;
        blanks.clear();
    }
    runs
}

/// How a cell of the card drawn with [`probe`] looks: on a flood, in the heading's gradient, or
/// in a role's style.
fn card_look(cell: &ratatui::buffer::Cell, probe: &Palette) -> wire::CardLook {
    if cell.bg != probe.stage {
        let wash = Flood {
            background: cell.bg,
            foreground: cell.fg,
        };
        return flood(wash).map_or(wire::CardLook::Other, |flood| wire::CardLook::Flood { flood });
    }
    if cell.fg == probe.heading.at(0.0) && cell.modifier == Modifier::BOLD {
        return wire::CardLook::Heading;
    }
    let roles = [
        Role::Plain,
        Role::Emphasis,
        Role::Value,
        Role::Code,
        Role::Muted,
        Role::Brand,
        Role::Quoted,
    ];
    let styled = |role: &Role| {
        let style = probe.role(*role);
        style.fg == Some(cell.fg) && style.add_modifier == cell.modifier
    };
    roles
        .iter()
        .find(|role| styled(role))
        .map_or(wire::CardLook::Other, |&found| wire::CardLook::Role { role: role(found) })
}

fn scene(scene: &Scene, home: Option<&Path>, actions: &mut Vec<Action>) -> wire::Scene {
    wire::Scene {
        name: scene.name.to_owned(),
        ending: match scene.ending {
            Ending::WaitForKey => wire::Ending::WaitForKey,
            Ending::AutoAdvance(after) => wire::Ending::AutoAdvance { ms: ms(after) },
            Ending::AdvanceAfterAnswer(hold) => wire::Ending::AdvanceAfterAnswer { ms: ms(hold) },
            Ending::Final => wire::Ending::Final,
        },
        steps: steps(&scene.steps, home, actions),
    }
}

fn steps(steps: &[Step], home: Option<&Path>, actions: &mut Vec<Action>) -> Vec<wire::Step> {
    steps.iter().map(|it| step(it, home, actions)).collect()
}

fn step(step: &Step, home: Option<&Path>, actions: &mut Vec<Action>) -> wire::Step {
    match step {
        Step::Line(it) => wire::Step::Line { prose: prose(it) },
        Step::Heading(it) => wire::Step::Heading { prose: prose(it) },
        Step::Subtitle(it) => wire::Step::Subtitle { prose: prose(it) },
        Step::Boxed { prose: it, wrap } => wire::Step::Boxed {
            prose: prose(it),
            wrap: match wrap {
                Wrap::Words => wire::Wrap::Words,
                Wrap::Graphemes => wire::Wrap::Graphemes,
            },
        },
        Step::Blank => wire::Step::Blank,
        Step::Pause(pause) => wire::Step::Pause { ms: ms(*pause) },
        Step::Reveal {
            lead,
            prose: it,
            flood: wash,
        } => wire::Step::Reveal {
            lead: lead.as_ref().map(prose),
            prose: prose(it),
            flood: wash.and_then(flood),
        },
        Step::Columns(columns) => self::columns(columns),
        Step::Quote(quotation) => wire::Step::Quote {
            words: prose(&quotation.words),
            attribution: prose(&quotation.attribution),
            // An accent without 24-bit colours, which her scripts never use.
            accent: rgb(quotation.accent).unwrap_or_else(|| wire::Palette::default().muted),
        },
        Step::NewScreen => wire::Step::NewScreen,
        // A flood without 24-bit colours, which her scripts never use, is a new screen.
        Step::Engulf(engulf) => {
            flood(engulf.flood).map_or(wire::Step::NewScreen, |flood| wire::Step::Engulf {
                flood,
                reveals: reveals(engulf.reveals),
            })
        }
        Step::WaitForKey => wire::Step::WaitForKey,
        Step::Choice(choice) => wire::Step::Choice {
            options: choice.options.iter().map(|it| option(it, home, actions)).collect(),
        },
        Step::Art(Art::Heading) => wire::Step::Art {
            art: wire::Art::Heading,
        },
        Step::Art(Art::Logo(_)) => wire::Step::Art {
            art: wire::Art::Logo,
        },
        Step::Game(game) => wire::Step::Game {
            target: game.target.clone(),
            allowed_ms: ms(game.allowed),
        },
        Step::Ticker(it) => wire::Step::Ticker {
            entries: it
                .entries
                .iter()
                .map(|entry| wire::TickerEntry {
                    label: entry.label.clone(),
                    code: entry.code.clone(),
                })
                .collect(),
        },
    }
}

fn columns(columns: &Columns) -> wire::Step {
    let lists = columns.lists.iter().map(|list| wire::Column {
        title: prose(&list.title),
        items: list.items.iter().map(|item| prose(&item.entry)).collect(),
        labels: list.items.iter().map(|item| prose(&item.label)).collect(),
    });
    let index = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    let part = |part: ListPart| match part {
        ListPart::Title { list } => wire::ListPart::Title { list: index(list) },
        ListPart::Label(at) => wire::ListPart::Label {
            list: index(at.list),
            item: index(at.item),
        },
        ListPart::Entry(at) => wire::ListPart::Entry {
            list: index(at.list),
            item: index(at.item),
        },
    };
    let cue = |cue: &Cue| match *cue {
        Cue::Type(it) => wire::Cue::Type { part: part(it) },
        Cue::Show(it) => wire::Cue::Show { part: part(it) },
        Cue::TypeRow(item) => wire::Cue::TypeRow { item: index(item) },
        Cue::Pause(pause) => wire::Cue::Pause { ms: ms(pause) },
    };
    wire::Step::Columns {
        columns: lists.collect(),
        cues: columns.cues.iter().map(cue).collect(),
    }
}

fn option(
    option: &ChoiceOption,
    home: Option<&Path>,
    actions: &mut Vec<Action>,
) -> wire::ChoiceOption {
    wire::ChoiceOption {
        label: option.label.clone(),
        then: steps(&option.then, home, actions),
        action: option.action.as_ref().map(|it| action(it, home, actions)),
    }
}

/// The action on the wire, its id the next free index of `actions`.
fn action(action: &Action, home: Option<&Path>, actions: &mut Vec<Action>) -> wire::Action {
    let id = wire::ActionId(u32::try_from(actions.len()).unwrap_or(u32::MAX));
    actions.push(action.clone());
    match action {
        Action::AppendLine { path, line } => wire::Action {
            id,
            kind: wire::ActionKind::AppendLine,
            line: line.clone(),
            shown_path: Some(home.map_or_else(
                || path.display_rich().to_string(),
                |home| path.display_rich().tilde(home).to_string(),
            )),
        },
        Action::Copy(line) => wire::Action {
            id,
            kind: wire::ActionKind::Copy,
            line: line.clone(),
            shown_path: None,
        },
    }
}

fn prose(prose: &Prose) -> wire::Prose {
    let piece = |piece: &Piece| match piece {
        Piece::Text { text, role } => wire::Piece::Text {
            text: text.clone(),
            role: self::role(*role),
        },
        Piece::Beat(beat) => wire::Piece::Beat {
            beat: match beat {
                Beat::Short => wire::Beat::Short,
                Beat::Long => wire::Beat::Long,
            },
        },
    };
    wire::Prose(prose.pieces().iter().map(piece).collect())
}

const fn role(role: Role) -> wire::Role {
    match role {
        // An accent is only a step's own colour, such as a quotation's bar, which prose never
        // carries.
        Role::Plain | Role::Accent(_) => wire::Role::Plain,
        Role::Emphasis => wire::Role::Emphasis,
        Role::Value => wire::Role::Value,
        Role::Code => wire::Role::Code,
        Role::Muted => wire::Role::Muted,
        Role::Brand => wire::Role::Brand,
        Role::Quoted => wire::Role::Quoted,
    }
}

/// `None` for a colour of fewer than 24 bits, which the scripts don't use: they take their floods
/// from `Floods::full_color()`.
fn rgb(color: Color) -> Option<wire::Rgb> {
    match color {
        Color::Rgb(r, g, b) => Some(wire::Rgb([r, g, b])),
        _ => None,
    }
}

fn flood(flood: Flood) -> Option<wire::Flood> {
    let floods = Floods::full_color();
    let kinds = [
        (floods.prompt_engineer, wire::FloodKind::PromptEngineer),
        (floods.symbiosis, wire::FloodKind::Symbiosis),
        (floods.artisan, wire::FloodKind::Artisan),
        (floods.agentmogged, wire::FloodKind::Agentmogged),
        (floods.training_data, wire::FloodKind::TrainingData),
        (floods.human_llm, wire::FloodKind::HumanLlm),
        (floods.out_of_time, wire::FloodKind::Failures),
        (floods.sleep, wire::FloodKind::Sleep),
        (floods.manners, wire::FloodKind::Manners),
        (floods.age, wire::FloodKind::Age),
    ];
    Some(wire::Flood {
        kind: kinds.into_iter().find(|(known, _)| *known == flood).map(|(_, kind)| kind),
        background: rgb(flood.background)?,
        foreground: rgb(flood.foreground)?,
    })
}

fn reveals(reveals: Reveals) -> wire::Reveals {
    match reveals {
        Reveals::Archetype => wire::Reveals::Archetype,
        Reveals::SleepSchedule => wire::Reveals::SleepSchedule,
        Reveals::TerminalAge => wire::Reveals::TerminalAge,
    }
}

fn ms(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

/// The player's words. The game's words are private to `player::game::draw`, so they keep the
/// wire's defaults, which are equal to them.
fn strings() -> wire::Strings {
    wire::Strings {
        prompt_start: draw::PROMPT_START.to_owned(),
        prompt_continue: draw::PROMPT_CONTINUE.to_owned(),
        prompt_choose: draw::PROMPT_CHOOSE.to_owned(),
        prompt_reveal_archetype: draw::PROMPT_REVEAL_ARCHETYPE.to_owned(),
        prompt_reveal_sleep: draw::PROMPT_REVEAL_SLEEP.to_owned(),
        prompt_reveal_age: draw::PROMPT_REVEAL_AGE.to_owned(),
        prompt_final: draw::PROMPT_FINAL.to_owned(),
        prompt_skip: draw::PROMPT_SKIP.to_owned(),
        size_note: draw::SIZE_NOTE.to_owned(),
        counting: draw::COUNTING.to_owned(),
        ..wire::Strings::default()
    }
}

#[allow(clippy::cast_possible_truncation, reason = "the shares of time left are 0.5 and 0.2")]
fn film_timing() -> wire::Timing {
    wire::Timing {
        char_ms: ms(timing::CHAR),
        jitter: timing::JITTER,
        comma_ms: ms(timing::COMMA_PAUSE),
        stop_ms: ms(timing::STOP_PAUSE),
        beat_short_ms: ms(timing::BEAT_SHORT),
        beat_long_ms: ms(timing::BEAT_LONG),
        frame_draw_ms: ms(timing::FRAME_DRAW),
        land_ms: ms(timing::LAND),
        art_land_ms: ms(timing::ART_LAND),
        flood_ms: ms(timing::FLOOD),
        engulf_fade_cols: timing::ENGULF_FADE,
        list_item_ms: ms(timing::LIST_ITEM),
        ticker_step_ms: ms(timing::TICKER_STEP),
        ticker_fade_ms: ms(timing::TICKER_FADE),
        leave_ms: ms(timing::LEAVE),
        scene_leave_ms: ms(timing::SCENE_LEAVE),
        scene_gap_ms: ms(timing::SCENE_GAP),
        finale_leave_ms: ms(timing::FINALE_LEAVE),
        finale_gap_ms: ms(timing::FINALE_GAP),
        auto_advance_ms: ms(timing::AUTO_ADVANCE),
        prompt_fade_ms: ms(timing::PROMPT_FADE),
        notice_ms: ms(timing::NOTICE),
        choice_debounce_ms: ms(timing::CHOICE_DEBOUNCE),
        choice_arm_ms: ms(timing::CHOICE_ARM),
        shine_sweep_ms: ms(timing::SHINE_SWEEP),
        shine_rest_ms: ms(timing::SHINE_REST),
        shimmer_flow_ms: ms(timing::SHIMMER_PERIOD),
        cursor_blink_ms: ms(timing::CURSOR_BLINK),
        blink_min_pause_ms: ms(timing::BLINK_MIN_PAUSE),
        max_frame_step_ms: ms(timing::MAX_FRAME_STEP),
        column_max_width: timing::COLUMN_MAX_WIDTH,
        column_margin: timing::COLUMN_MARGIN,
        heading_spacing: timing::HEADING_SPACING,
        box_padding: timing::BOX_PADDING,
        list_gap: timing::LIST_GAP,
        option_padding: timing::OPTION_PADDING,
        option_gap: timing::OPTION_GAP,
        art_margin: timing::ART_MARGIN,
        logo_rows: timing::LOGO_ROWS,
        ticker_rows: ticker::TICKER_ROWS,
        ticker_label_cols: ticker::TICKER_LABEL,
        ticker_gap: ticker::TICKER_GAP,
        ticker_code_cols: ticker::TICKER_COMMAND_WIDTH,
        min_cols: timing::MIN_WIDTH,
        min_rows: timing::MIN_HEIGHT,
        game: wire::GameTiming {
            get_ready_ms: ms(timing::GAME_GET_READY),
            bar_fill_ms: ms(timing::GAME_BAR_FILL),
            count_from: timing::GAME_COUNT_FROM,
            count_ms: ms(timing::GAME_COUNT),
            count_land_ms: ms(timing::GAME_COUNT_LAND),
            go_ms: ms(timing::GAME_GO),
            ending_ms: ms(timing::GAME_ENDING),
            warn_left: timing::GAME_WARN_LEFT as f32,
            alarm_left: timing::GAME_ALARM_LEFT as f32,
        },
    }
}

/// The true-colour palette; a colour that isn't 24-bit keeps the wire's default.
fn palette() -> wire::Palette {
    let ours = Palette::new(ColorDepth::TrueColor);
    let wire = wire::Palette::default();
    let pick = |color, default| rgb(color).unwrap_or(default);
    wire::Palette {
        stage: pick(ours.stage, wire.stage),
        text: pick(ours.text, wire.text),
        muted: pick(ours.muted, wire.muted),
        emphasis: pick(ours.emphasis, wire.emphasis),
        value: pick(ours.value, wire.value),
        code: pick(ours.code, wire.code),
        dim_code: pick(ours.dim_code, wire.dim_code),
        brand: pick(ours.brand, wire.brand),
        frame: pick(ours.frame, wire.frame),
        error: pick(ours.error, wire.error),
        warning: pick(ours.warning, wire.warning),
        heading: match ours.heading {
            Gradient::Blend { start, end } => {
                [pick(start, wire.heading[0]), pick(end, wire.heading[1])]
            }
            Gradient::Stops { .. } => wire.heading,
        },
        failures_flood: flood(ours.floods.out_of_time).unwrap_or(wire.failures_flood),
    }
}

fn film_facts(facts: &Facts) -> wire::Facts {
    let year = &facts.year;
    let history = &facts.history;
    wire::Facts {
        year: wire::Year {
            year: year.year,
            start: instant(year.start, &year.tz),
            end: instant(year.end, &year.tz),
            days_counted: year.days_counted,
            tz: zone_name(&year.tz, year.start),
        },
        history: film_history(history),
        threads: facts.threads.as_ref().map(|threads| wire::Threads {
            started: threads.started,
            messages: threads.messages,
            tokens: threads.tokens,
            talking_ns: nanos(threads.talking),
            longest: threads.longest.as_ref().map(|it| thread(it, &year.tz)),
            shortest: threads.shortest.as_ref().map(|it| thread(it, &year.tz)),
        }),
        manners: facts.manners.as_ref().map(|manners| wire::Manners {
            prompts: manners.prompts,
            berated: manners.berated,
            kind: manners.kind,
            berated_quote: manners.berated_quote.as_ref().map(|it| wire::Quote {
                text: it.text.clone(),
                at: instant(it.at, &year.tz),
            }),
            kind_quote: manners.kind_quote.as_ref().map(|it| wire::Quote {
                text: it.text.clone(),
                at: instant(it.at, &year.tz),
            }),
        }),
        slang: facts.slang.as_ref().map(|slang| wire::Slang {
            prompts: slang.prompts,
            skew_years: slang.skew_years,
        }),
        activity: activity(&facts.activity),
    }
}

fn thread(summary: &ThreadSummary, tz: &TimeZone) -> wire::ThreadSummary {
    wire::ThreadSummary {
        title: summary.title.clone(),
        messages: summary.messages,
        tokens: summary.tokens,
        start: Some(instant(summary.start, tz)),
        span_ns: nanos(summary.span),
        harness: summary.harness.map(str::to_owned),
        model: None,
    }
}

fn film_history(history: &HistoryFacts) -> wire::History {
    let counts = |tools: &std::collections::HashMap<String, u64>| {
        tools.iter().map(|(tool, count)| (tool.clone(), *count)).collect::<BTreeMap<_, _>>()
    };
    let threads = history.tools.threads.iter();
    wire::History {
        first_command: history.first_command.as_ref().map(|first| wire::FirstCommand {
            command: first.command.clone(),
            at: wire::ZonedTime {
                civil: first.at.datetime().to_string(),
                offset: offset(first.at.offset()),
                tz: zone_name(first.at.time_zone(), first.at.timestamp()),
            },
            duration_ns: first.duration.map(nanos),
            exit: first.exit,
            cwd: (!first.cwd.is_empty() && first.cwd != HistoryImported::UNKNOWN_CWD)
                .then(|| first.cwd.clone()),
        }),
        user: author(&history.user),
        agent: author(&history.agent),
        typo: history.typo.as_ref().map(|typo| wire::Typo {
            typo: typo.typo.clone(),
            fix: typo.fix.clone(),
            count: typo.count,
            shell: typo.shell.clone(),
        }),
        longest_command: history.longest_command.clone(),
        tools: wire::Tools {
            user: counts(&history.tools.user),
            agent: counts(&history.tools.agent),
            shells: counts(&history.tools.shells),
            threads: threads.map(|(&tool, &count)| (tool.to_owned(), count)).collect(),
        },
        user_activity: activity(&history.user_activity),
    }
}

fn author(stats: &AuthorStats) -> wire::AuthorStats {
    wire::AuthorStats {
        commands: stats.commands,
        failures: stats.failures,
        with_exit: stats.with_exit,
        top_failing: stats.top_failing.clone(),
        top: stats
            .top
            .iter()
            .map(|it| wire::CommandCount {
                command: it.command.clone(),
                count: it.count,
            })
            .collect(),
    }
}

fn activity(activity: &Activity) -> wire::Activity {
    wire::Activity(activity.days_per_slot().to_vec())
}

fn verdicts(facts: &Facts) -> wire::Verdicts {
    let verdicts = Verdicts::of(facts);
    wire::Verdicts {
        comparison: verdicts.comparison.map(|it| match it {
            Comparison::AgentsMore => wire::Comparison::AgentsMore,
            Comparison::AgentsFewer => wire::Comparison::AgentsFewer,
            Comparison::Same => wire::Comparison::Same,
        }),
        commands: verdicts.commands.map(|it| match it {
            CommandsArchetype::PromptEngineer => wire::CommandsArchetype::PromptEngineer,
            CommandsArchetype::Symbiosis => wire::CommandsArchetype::Symbiosis,
            CommandsArchetype::Artisan => wire::CommandsArchetype::Artisan,
        }),
        failures: verdicts.failures.map(failures),
        rival: Rival::of(&facts.history, facts.year.year).map(|it| match it {
            Rival::Agents { rate } => wire::Rival::Agents { rate },
            Rival::FrontierModel { rate, archetype } => wire::Rival::FrontierModel {
                rate,
                archetype: failures(archetype),
            },
        }),
        sleep: verdicts.sleep.map(|it| {
            let hhmm = |time: jiff::civil::Time| format!("{:02}:{:02}", time.hour(), time.minute());
            match it {
                SleepSchedule::NightOwl(w) => wire::Sleep::NightOwl {
                    start: hhmm(w.start),
                    end: hhmm(w.end),
                },
                SleepSchedule::EarlyBird(w) => wire::Sleep::EarlyBird {
                    start: hhmm(w.start),
                    end: hhmm(w.end),
                },
                SleepSchedule::ResponsibleAdult(w) => wire::Sleep::ResponsibleAdult {
                    start: hhmm(w.start),
                    end: hhmm(w.end),
                },
                SleepSchedule::NeedsHelp(w) => wire::Sleep::NeedsHelp {
                    start: hhmm(w.start),
                    end: hhmm(w.end),
                },
                SleepSchedule::AllHours => wire::Sleep::AllHours,
            }
        }),
        manners: verdicts.manners.map(|it| match it {
            MannersArchetype::TortureChamber => wire::MannersArchetype::TortureChamber,
            MannersArchetype::Grandmother => wire::MannersArchetype::Grandmother,
            MannersArchetype::ToxicEx => wire::MannersArchetype::ToxicEx,
            MannersArchetype::Politician => wire::MannersArchetype::Politician,
        }),
        age: verdicts.age.as_ref().map(age),
    }
}

const fn failures(archetype: FailuresArchetype) -> wire::FailuresArchetype {
    match archetype {
        FailuresArchetype::Agentmogged => wire::FailuresArchetype::Agentmogged,
        FailuresArchetype::TrainingData => wire::FailuresArchetype::TrainingData,
        FailuresArchetype::HumanLlm => wire::FailuresArchetype::HumanLlm,
    }
}

fn age(age: &TerminalAge) -> wire::Age {
    wire::Age {
        age: age.age,
        same_age_as: age.same_age_as.to_owned(),
        range: match age.range {
            AgeRange::Under25 => wire::AgeRange::Under25,
            AgeRange::From25To44 => wire::AgeRange::From25To44,
            AgeRange::From45To64 => wire::AgeRange::From45To64,
            AgeRange::Over65 => wire::AgeRange::Over65,
        },
        habits: age.habits.iter().map(habits).collect(),
    }
}

fn habits(habits: &Habits) -> wire::Habits {
    wire::Habits {
        direction: match habits.direction {
            HabitDirection::Oldest => wire::HabitDirection::Oldest,
            HabitDirection::Youngest => wire::HabitDirection::Youngest,
        },
        tools: habits
            .tools
            .iter()
            .map(|it| wire::ToolYear {
                tool: it.tool.to_owned(),
                year: i32::from(it.year),
            })
            .collect(),
    }
}

/// `2026-01-01T00:00:00+01:00`: `at` at its offset in `tz`.
fn instant(at: Timestamp, tz: &TimeZone) -> String {
    at.display_with_offset(tz.to_offset(at)).to_string()
}

/// `+01:00`; jiff's own display drops zero minutes.
fn offset(offset: Offset) -> String {
    let seconds = offset.seconds();
    let sign = if seconds < 0 {
        '-'
    } else {
        '+'
    };
    let minutes = seconds.unsigned_abs() / 60;
    format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

/// The IANA name, or the offset at `at` for a zone without one.
fn zone_name(tz: &TimeZone, at: Timestamp) -> String {
    tz.iana_name().map_or_else(|| offset(tz.to_offset(at)), str::to_owned)
}

fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}
