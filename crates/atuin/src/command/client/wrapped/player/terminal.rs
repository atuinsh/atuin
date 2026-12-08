//! Playing the film full screen in the terminal.

mod guard;
mod keys;
mod signals;

use std::pin::pin;
use std::time::{Duration, Instant};
use std::{io, thread};

use atuin_common::env;
use crossterm::event::Event;
use eyre::{Result, ensure, eyre};
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use tokio::sync::mpsc;

use self::guard::{TerminalGuard, erase_images_on_exit};
use self::keys::key_to_input;
use self::signals::{Signals, stop_process};
use super::compose::Playhead;
use super::draw::{
    COUNTING, SIZE_NOTE, draw_composition, draw_note, draw_prompt, draw_selection, draw_stage,
    shown_logo,
};
use super::effects::{apply_effects, apply_shine, mark_for_leave, shine_sweep, taken_to_stage};
use super::final_card::{FinalCard, Notice};
use super::game::draw_game;
use super::logo::Logo;
use super::palette::{ColorDepth, Palette};
use super::playback::{Input, Outcome, Player, View, Waiting};
use super::prose::Prose;
use super::script::{Action, Ending, LogoForm, Scene};
use super::timing::{FRAME_FAST, FRAME_SLOW, MAX_FRAME_STEP, MIN_HEIGHT, MIN_WIDTH, PROMPT_FADE};
use super::tmux::Tmux;

/// The part of the film that follows the intro: its scenes, and the card that ends it.
pub struct Feature {
    pub scenes: Vec<Scene>,
    pub card: Box<dyn FinalCard>,
}

/// Plays the scene that `intro` makes for the form of the logo that the terminal can show, full
/// screen, then the feature that `build` makes from the facts, until the viewer quits.
///
/// The feature's card ends the film on a screen of its own, after the feature's scenes.
///
/// `facts` loads in the background as the intro plays. The terminal is restored however the film
/// ends, including on an error from `facts` and on a panic.
///
/// `perform` runs the action of an option that the viewer picks, at most once for each pick, and
/// returns the line that tells the viewer how the action went.
///
/// Nothing after `play` may use crossterm's event API, because the thread that reads the
/// terminal's events keeps waiting for one more event after `play` returns.
pub async fn play<F>(
    intro: impl FnOnce(LogoForm) -> Scene,
    facts: impl Future<Output = Result<F>>,
    build: impl FnOnce(&F) -> Feature,
    mut perform: impl FnMut(&Action) -> Prose,
) -> Result<()> {
    // The receivers start before the terminal changes, so that a signal during the image query
    // waits for the loop and doesn't end the process with the terminal as the film left it.
    let mut signals = Signals::new()?;
    let mut guard = TerminalGuard::new(io::stdout());
    let mut terminal = ratatui::try_init()?;
    guard.hold();
    let tmux = tokio::task::spawn_blocking(Tmux::detect).await?;
    let depth = ColorDepth::detect(env::var("COLORTERM").ok().as_deref(), &tmux);
    // The terminal answers this query on stdin, so the query runs before the thread that reads
    // the terminal's events starts. Raw mode keeps the answer off the screen. A terminal that
    // doesn't answer holds the query until it times out, so the query runs off the runtime.
    let logo = tokio::task::spawn_blocking(move || Logo::detect(&tmux)).await?;
    if let Some(eraser) = logo.as_ref().and_then(Logo::eraser) {
        erase_images_on_exit(eraser);
    }
    // A terminal that doesn't understand part of the query may print it, so draw everything anew.
    // The cursor query in `clear` waits for its answer, and the terminal answers queries in order,
    // so the late answers to the image query reach the film and not the shell.
    terminal.clear()?;

    let area = Rect::from((Position::ORIGIN, terminal.size()?));
    let palette = Palette::new(depth);
    let form = logo.as_ref().map_or(LogoForm::Text, |logo| LogoForm::Image(logo.shape()));
    let mut film = Film::new(Player::new(vec![intro(form)], area), palette, logo, area);
    film.player.set_waiting(Waiting::ForFacts);

    let mut events = read_events();
    let mut facts = pin!(facts);
    // Taken once the facts have arrived.
    let mut build = Some(build);
    let mut last_frame = Instant::now();
    loop {
        // A panic on another thread has restored the terminal already, and frames drawn now would
        // land in the scrollback.
        ensure!(guard.holds(), "a panic restored the terminal");
        let now = Instant::now();
        let step = now.duration_since(last_frame).min(MAX_FRAME_STEP);
        film.frame(step, &mut terminal)?;
        last_frame = now;

        tokio::select! {
            event = events.recv() => {
                let event = event.ok_or_else(|| eyre!("the terminal stopped sending input"))??;
                match film.event(&event) {
                    Outcome::Quit => return Ok(()),
                    Outcome::Suspend => {
                        suspend(&mut guard, &mut terminal, &mut film)?;
                        last_frame = Instant::now();
                    }
                    Outcome::Continue => {}
                }
                film.act(&mut perform);
            }
            signal = signals.recv() => match signal.outcome() {
                Outcome::Quit => return Ok(()),
                Outcome::Suspend => {
                    suspend(&mut guard, &mut terminal, &mut film)?;
                    last_frame = Instant::now();
                }
                Outcome::Continue => {}
            },
            loaded = &mut facts, if build.is_some() => {
                let loaded = loaded?;
                if let Some(build) = build.take() {
                    film.add_feature(build(&loaded));
                }
            }
            () = tokio::time::sleep(film.frame_interval()) => {}
        }
    }
}

/// Gives the terminal to the shell, stops until the shell continues the process, and then takes
/// the terminal over again and draws the film in full.
fn suspend(
    guard: &mut TerminalGuard,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    film: &mut Film,
) -> Result<()> {
    guard.suspend()?;
    stop_process()?;
    guard.resume()?;
    // The terminal can have changed size while the process was stopped.
    let area = Rect::from((Position::ORIGIN, terminal.size()?));
    film.resumed(area);
    // `clear` would ask the terminal for the cursor's position. The thread that reads the
    // terminal's events would take the answer.
    terminal.resize(area)?;
    Ok(())
}

/// Reads the terminal's events on a thread of their own, because reading blocks.
///
/// The thread ends at the first event after the receiver drops. Nothing joins the thread, so it
/// doesn't hold up the end of the process.
///
/// The thread holds crossterm's global event lock as it waits in `read`. Anything that queries
/// the terminal and reads the answer, such as the image picker, has to run before the thread
/// starts.
fn read_events() -> mpsc::UnboundedReceiver<io::Result<Event>> {
    let (sender, receiver) = mpsc::unbounded_channel();
    thread::spawn(move || {
        loop {
            let event = crossterm::event::read();
            let failed = event.is_err();
            if sender.send(event).is_err() || failed {
                break;
            }
        }
    });
    receiver
}

/// The film on a terminal: the player, and what the frame loop draws around it.
struct Film {
    player: Player,
    palette: Palette,
    /// The logo image, if the terminal can show images.
    logo: Option<Logo>,
    /// The size of the terminal.
    area: Rect,
    /// The time that the film has played, which the shine of the loading note follows.
    played: Duration,
    /// The card that ends the film, once the facts have arrived.
    card: Option<Box<dyn FinalCard>>,
    /// The notice that shows in place of the final card's prompt, if one is showing.
    notice: Option<Notice>,
}

impl Film {
    fn new(player: Player, palette: Palette, logo: Option<Logo>, area: Rect) -> Self {
        Self {
            player,
            palette,
            logo,
            area,
            played: Duration::ZERO,
            card: None,
            notice: None,
        }
    }

    /// Advances the film by `dt`, and draws it.
    ///
    /// Below the minimum size, the terminal shows only a note, and the film waits.
    fn frame<B: Backend>(
        &mut self,
        dt: Duration,
        terminal: &mut Terminal<B>,
    ) -> Result<(), B::Error> {
        if fits(self.area) {
            self.player.tick(dt);
            self.played = self.played.saturating_add(dt);
            self.tick_notice(dt);
        }
        terminal.draw(|frame| self.draw(frame.area(), frame.buffer_mut()))?;
        Ok(())
    }

    /// Acts on an event from the terminal.
    fn event(&mut self, event: &Event) -> Outcome {
        match *event {
            Event::Key(key) => key_to_input(key, self.player.input_mode())
                .map_or(Outcome::Continue, |input| self.input(input)),
            Event::Resize(width, height) => {
                self.resized(Rect::new(0, 0, width, height));
                Outcome::Continue
            }
            _ => Outcome::Continue,
        }
    }

    /// Lays the film out for the terminal's size `area`, and makes the logo image transmit again,
    /// after the film has given the terminal back and taken it over again.
    fn resumed(&mut self, area: Rect) {
        self.resized(area);
        if let Some(logo) = &mut self.logo {
            logo.forget_encoded();
        }
    }

    fn resized(&mut self, area: Rect) {
        self.area = area;
        self.player.resize(area);
    }

    fn input(&mut self, input: Input) -> Outcome {
        // The viewer can't see the film below the minimum size, so only quitting works there.
        if !fits(self.area) && !matches!(input, Input::Quit | Input::Interrupt | Input::Suspend) {
            return Outcome::Continue;
        }
        if input == Input::Copy {
            self.copy();
            return Outcome::Continue;
        }
        self.notice = None;
        self.player.input(input)
    }

    /// Copies the final card if the film is showing it, and shows a notice that says how the copy
    /// went.
    fn copy(&mut self) {
        let Some(card) = self.card.as_ref().filter(|_| self.player.view().final_card) else {
            return;
        };
        let copied = card.copy();
        if let Err(err) = &copied {
            tracing::debug!(%err, "copying the final screen failed");
        }
        self.notice = Some(Notice::of_copy(&copied));
    }

    /// Advances the notice by `dt`, and takes it away once it has ended.
    fn tick_notice(&mut self, dt: Duration) {
        if let Some(notice) = &mut self.notice {
            notice.tick(dt);
        }
        if self.notice.is_some_and(|notice| notice.has_ended()) {
            self.notice = None;
        }
    }

    /// Runs the action of the option that the viewer picked with `perform`, if the action hasn't
    /// run yet, and shows the line that `perform` returns.
    fn act(&mut self, perform: &mut impl FnMut(&Action) -> Prose) {
        if let Some(action) = self.player.take_action() {
            self.player.action_done(perform(&action));
        }
    }

    /// Plays the scenes of `feature` after the scenes so far, followed by the feature's card, and
    /// stops waiting for more.
    fn add_feature(&mut self, feature: Feature) {
        let card = Scene {
            name: "final card",
            steps: vec![],
            ending: Ending::Final,
        };
        self.player.push_scenes(feature.scenes.into_iter().chain([card]));
        self.player.set_waiting(Waiting::No);
        self.card = Some(feature.card);
    }

    /// The time to wait for the next frame.
    ///
    /// The wait is short if the film is showing and anything on it is moving, which includes an
    /// effect that loops until its segment ends.
    fn frame_interval(&self) -> Duration {
        let view = noticed(self.player.view(), self.notice.as_ref());
        if fits(self.area) && is_moving(&view, self.played) {
            FRAME_FAST
        } else {
            FRAME_SLOW
        }
    }

    fn draw(&mut self, area: Rect, buf: &mut Buffer) {
        draw_stage(&self.palette, area, buf);
        let view = noticed(self.player.view(), self.notice.as_ref());
        if !fits(area) {
            draw_note(SIZE_NOTE, area, &self.palette, buf);
        } else if view.waiting && view.leaving.is_none() {
            let line = draw_note(COUNTING, area, &self.palette, buf);
            let highlight = Style::new().fg(self.palette.text).add_modifier(Modifier::BOLD);
            apply_shine(line, highlight, self.played, buf);
        } else {
            draw_view(&view, &self.palette, self.logo.as_mut(), area, buf);
            if view.final_card
                && let Some(card) = &self.card
            {
                card.draw(self.logo.as_mut(), &self.palette, area, buf);
            }
        }
    }
}

/// `view` with `notice`, if there's one, in place of the final card's prompt.
fn noticed<'a>(mut view: View<'a>, notice: Option<&Notice>) -> View<'a> {
    if view.final_card
        && let Some(notice) = notice
    {
        view.prompt = Some(notice.prompt());
    }
    view
}

/// Draws the screen of `view`, or the screen that is leaving, with its selection, prompt,
/// effects and logo image. A game that has taken a screen over shows in place of the screen.
///
/// Between two scenes, the stage stays empty once the old scene has gone.
fn draw_view(
    view: &View<'_>,
    palette: &Palette,
    logo: Option<&mut Logo>,
    area: Rect,
    buf: &mut Buffer,
) {
    if let Some(leaving) = &view.leaving {
        if leaving.has_gone() {
            return;
        }
        if let Some(game) = leaving.game {
            draw_game(game.state, game.game, palette, area, buf);
        } else {
            draw_composition(leaving.composition, &Playhead::COMPLETE, palette, buf);
        }
        if let Some(prompt) = &leaving.prompt {
            draw_prompt(prompt, area, palette, buf);
        }
    } else if let Some(game) = view.game {
        // The game floods the prompt along with the rest of the screen, so the prompt comes
        // first.
        if let Some(prompt) = &view.prompt {
            draw_prompt(prompt, area, palette, buf);
        }
        draw_game(game.state, game.game, palette, area, buf);
    } else {
        draw_composition(view.composition, &view.playhead, palette, buf);
        if let Some(selected) = view.selection {
            draw_selection(view.composition, &view.playhead, selected, palette, buf);
        }
        if let Some(prompt) = &view.prompt {
            draw_prompt(prompt, area, palette, buf);
        }
    }
    // An image sits out of the effects, so it shows over them. As its screen leaves, marks in
    // its cells show which of them the leave has taken to the stage.
    let leaving_logo = logo.as_ref().and_then(|_| leaving_logo(view));
    if let Some(rect) = leaving_logo {
        mark_for_leave(rect, palette, buf);
    }
    apply_effects(view, palette, area, buf);
    let Some(logo) = logo else {
        return;
    };
    if let Some(rect) = leaving_logo {
        logo.render_part(rect, palette.stage_style(), buf, taken_to_stage);
    } else if view.leaving.is_none()
        && view.game.is_none()
        && let Some(rect) = shown_logo(view.composition, &view.playhead)
    {
        logo.render(rect, buf);
    }
}

/// The cells of the logo image of the screen that is leaving in `view`, if the screen shows
/// the image and a game hasn't taken the screen over.
fn leaving_logo(view: &View<'_>) -> Option<Rect> {
    let leaving = view.leaving.as_ref().filter(|leaving| leaving.game.is_none())?;
    shown_logo(leaving.composition, &Playhead::COMPLETE)
}

/// Whether anything in `view` is moving: typing, an effect, a ticker that cycles, a leave, the
/// prompt's fade, a game that isn't over, or a sweep of the shine over the prompt or the counting
/// note. The shine of the counting note follows `played`, the time that the film has played.
///
/// A segment of a composition lasts until its effects have finished, except for the effects that
/// loop, and a ticker cycles after its segment. The shine rests between its sweeps, so the film
/// can draw at the slow rate during the rest.
fn is_moving(view: &View<'_>, played: Duration) -> bool {
    let segment = view.composition.segments.get(view.playhead.segment);
    let playing = segment.is_some_and(|segment| view.playhead.elapsed < segment.duration);
    // A game draws its own effects in place of the composition's effects.
    let looping = view.game.is_none() && view.composition.has_looping_effects(&view.playhead);
    let fading_in = view.prompt.is_some_and(|prompt| prompt.shown < PROMPT_FADE);
    let prompt_shine_sweeps =
        view.prompt.and_then(|prompt| prompt.shine_elapsed()).and_then(shine_sweep).is_some();
    let gaming = view.game.is_some_and(|game| !game.state.finished());
    let note_shine_sweeps = view.waiting && shine_sweep(played).is_some();
    let leaving = view.leaving.is_some();
    playing || looping || fading_in || prompt_shine_sweeps || gaming || note_shine_sweeps || leaving
}

/// Whether a terminal of the size of `area` is big enough for the film.
const fn fits(area: Rect) -> bool {
    area.width >= MIN_WIDTH && area.height >= MIN_HEIGHT
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::{Buffer, Cell};
    use ratatui::layout::{Position, Rect};
    use ratatui::style::{Color, Modifier};
    use rstest::{fixture, rstest};

    use super::{Feature, Film, is_moving};
    use crate::command::client::wrapped::alias::ShellKind;
    use crate::command::client::wrapped::content::logotype::LOGOTYPE;
    use crate::command::client::wrapped::content::painted_art::Painting;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::facts::Facts;
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::compose::{
        Blocker, Composition, EffectKind, Playhead,
    };
    use crate::command::client::wrapped::player::draw::{
        COUNTING, NOTICE_COPIED, NOTICE_COPY_FAILED, PROMPT_CHOOSE, PROMPT_CONTINUE, PROMPT_FINAL,
        PROMPT_REVEAL_AGE, PROMPT_REVEAL_ARCHETYPE, PROMPT_SKIP, PROMPT_START, SIZE_NOTE,
        draw_note,
    };
    use crate::command::client::wrapped::player::effects::leave;
    use crate::command::client::wrapped::player::final_card::FinalCard;
    use crate::command::client::wrapped::player::game::{GamePhase, Stroke, TypingGame};
    use crate::command::client::wrapped::player::logo::Logo;
    use crate::command::client::wrapped::player::palette::{
        ColorDepth, Floods, Palette, lightness,
    };
    use crate::command::client::wrapped::player::playback::{
        Input, InputMode, Outcome, Player, Prompt, PromptPlace, Shine, Transition, View, Waiting,
    };
    use crate::command::client::wrapped::player::prose::{Prose, prose};
    use crate::command::client::wrapped::player::script::{
        Action, Art, Choice, ChoiceOption, Ending, Engulf, Flood, LogoForm, Reveals, Scene, Step,
        Ticker, TickerEntry,
    };
    use crate::command::client::wrapped::player::ticker::TICKER_ROWS;
    use crate::command::client::wrapped::player::timing::{
        BEAT_SHORT, FLOOD, FRAME_FAST, FRAME_SLOW, GAME_AFTER, GAME_COUNT, GAME_COUNT_FROM,
        GAME_ENDING, GAME_GET_READY, GAME_GO, LEAVE, MIN_HEIGHT, MIN_WIDTH, NOTICE, PROMPT_FADE,
        SCENE_GAP, SCENE_LEAVE, SHINE_BAND, SHINE_REST, SHINE_SWEEP,
    };
    use crate::command::client::wrapped::scenes::intro::intro;
    use crate::command::client::wrapped::scenes::{SceneEnv, age, mistakes, totals};
    use crate::command::client::wrapped::unix_separators;
    use crate::command::client::wrapped::verdict::Verdicts;

    /// The playhead at the start of a screen.
    const START: Playhead = Playhead {
        segment: 0,
        elapsed: Duration::ZERO,
    };

    /// A wait before the next screen that is longer than any test plays the screen for.
    const LONG_WAIT: Duration = Duration::from_secs(60);

    #[fixture]
    fn palette() -> Palette {
        Palette::new(ColorDepth::TrueColor)
    }

    #[fixture]
    fn area() -> Rect {
        Rect::new(0, 0, 80, 24)
    }

    fn scene() -> Scene {
        Scene {
            name: "test",
            steps: vec![Step::Line(prose!("one line of typing"))],
            ending: Ending::WaitForKey,
        }
    }

    /// A reveal, on `flood` if there's one, followed by a choice of three options.
    fn choice_scene(flood: Option<Flood>) -> Scene {
        let option = |label: &str| ChoiceOption {
            label: label.to_owned(),
            then: vec![],
            action: None,
        };
        Scene {
            name: "choice",
            steps: vec![
                Step::Reveal {
                    lead: None,
                    prose: prose!("Guess!"),
                    flood,
                },
                Step::Choice(Choice {
                    options: vec![option("Yes"), option("No"), option("What?")],
                }),
            ],
            ending: Ending::WaitForKey,
        }
    }

    /// A film of `scenes` for a terminal of the size of `area`.
    fn film_of(scenes: Vec<Scene>, palette: Palette, area: Rect) -> Film {
        Film::new(Player::new(scenes, area), palette, None, area)
    }

    /// A film of one scene for a terminal of the size of `area`.
    fn film(palette: Palette, area: Rect) -> Film {
        film_of(vec![scene()], palette, area)
    }

    fn terminal(area: Rect) -> Terminal<TestBackend> {
        Terminal::new(TestBackend::new(area.width, area.height)).expect("a test terminal")
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// Resizes both the film and the terminal to `width` × `height`.
    fn resize(film: &mut Film, terminal: &mut Terminal<TestBackend>, width: u16, height: u16) {
        assert_eq!(film.event(&Event::Resize(width, height)), Outcome::Continue);
        terminal.backend_mut().resize(width, height);
    }

    /// The text of row `y`, trimmed.
    fn row(buf: &Buffer, y: u16) -> String {
        let mut text = String::new();
        for x in 0..buf.area.width {
            text.push_str(buf[(x, y)].symbol());
        }
        text.trim().to_owned()
    }

    fn rows(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height).map(|y| row(buf, y)).filter(|row| !row.is_empty()).collect()
    }

    /// The cells of the prompt's text on the bottom row of `buf`.
    fn prompt_cells(buf: &Buffer) -> Vec<&Cell> {
        let y = buf.area.bottom() - 1;
        let cells = (0..buf.area.width).map(|x| &buf[(x, y)]);
        cells.filter(|cell| cell.symbol() != " ").collect()
    }

    /// How far apart two RGB colors are, as the largest difference in a channel.
    fn color_gap(a: Color, b: Color) -> u8 {
        let (Color::Rgb(ar, ag, ab), Color::Rgb(br, bg, bb)) = (a, b) else {
            panic!("{a:?} and {b:?} aren't RGB colors");
        };
        ar.abs_diff(br).max(ag.abs_diff(bg)).max(ab.abs_diff(bb))
    }

    /// Whether `buf` shows only the empty stage.
    fn is_empty_stage(buf: &Buffer, palette: &Palette) -> bool {
        buf.content.iter().all(|cell| cell.symbol() == " " && cell.bg == palette.stage)
    }

    #[rstest]
    fn size_note_names_the_minimum() {
        assert!(SIZE_NOTE.ends_with(&format!("{MIN_WIDTH}×{MIN_HEIGHT}")), "{SIZE_NOTE}");
    }

    #[rstest]
    fn small_terminal_shows_note_and_pauses(palette: Palette, area: Rect) {
        let mut film = film(palette, area);
        let mut terminal = terminal(area);
        let typed = Duration::from_millis(50);
        film.frame(typed, &mut terminal).unwrap();
        let before = film.player.view().playhead;
        assert_eq!(before.elapsed, typed);
        assert_eq!(film.frame_interval(), FRAME_FAST, "the line is still typing");

        resize(&mut film, &mut terminal, 70, 20);
        film.frame(Duration::from_secs(1), &mut terminal).unwrap();
        assert_eq!(film.player.view().playhead, before);
        assert_eq!(film.frame_interval(), FRAME_SLOW);
        let buf = terminal.backend().buffer();
        assert_eq!(rows(buf), [SIZE_NOTE]);
        assert!(buf.content.iter().all(|cell| cell.bg == palette.stage));

        // The viewer can't see the film, so only quitting works.
        assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
        assert_eq!(film.player.view().playhead, before);
        assert_eq!(film.event(&key(KeyCode::Char('q'))), Outcome::Quit);

        // Growing back resumes the film where it paused.
        resize(&mut film, &mut terminal, area.width, area.height);
        film.frame(Duration::from_millis(10), &mut terminal).unwrap();
        assert_eq!(film.player.view().playhead.elapsed, typed + Duration::from_millis(10));
        assert!(!rows(terminal.backend().buffer()).contains(&SIZE_NOTE.to_owned()));
    }

    #[rstest]
    fn waiting_draws_counting(palette: Palette, area: Rect) {
        let mut film = film(palette, area);
        let mut terminal = terminal(area);
        film.player.set_waiting(Waiting::ForFacts);
        film.player.input(Input::Next);
        film.player.input(Input::Next);

        let leave = Transition::Sweep.duration();
        film.frame(leave, &mut terminal).unwrap();
        assert!(film.player.view().waiting);
        let buf = terminal.backend().buffer();
        let middle_row = area.height / 2;
        assert_eq!(rows(buf), [COUNTING]);
        assert_eq!(row(buf, middle_row), COUNTING);
        let start = (0..area.width).find(|&x| buf[(x, middle_row)].symbol() != " ").unwrap();
        let width = u16::try_from(COUNTING.chars().count()).unwrap();
        assert_eq!(start, (area.width - width) / 2);

        // The shine has run for the leave. Move it on to where its band is over the middle of the
        // note, in the next cycle.
        let middle = start + width / 2;
        let along = f64::from(width / 2 + SHINE_BAND / 2) / f64::from(width + SHINE_BAND);
        let cycle = SHINE_SWEEP + SHINE_REST;
        let rest_of_cycle = cycle.checked_sub(leave).expect("the leave is the shorter");
        film.frame(SHINE_SWEEP.mul_f64(along) + rest_of_cycle, &mut terminal).unwrap();
        let buf = terminal.backend().buffer();
        assert!(
            buf[(middle, middle_row)].modifier.contains(Modifier::BOLD),
            "the shine isn't over the middle of the note"
        );
    }

    #[rstest]
    #[case::on_the_stage(None)]
    #[case::on_a_flood(Some(Palette::new(ColorDepth::TrueColor).floods.prompt_engineer))]
    fn selection_is_highlighted(palette: Palette, area: Rect, #[case] flood: Option<Flood>) {
        let mut film = film_of(vec![choice_scene(flood)], palette, area);
        let mut terminal = terminal(area);
        film.player.input(Input::Next);
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        let view = film.player.view();
        let Blocker::Choice { options, .. } =
            &view.composition.segments[view.playhead.segment].blocker
        else {
            panic!("the choice is holding the playback");
        };
        let options = options.clone();
        // The number of reversed cells in each option.
        let reversed = |terminal: &Terminal<TestBackend>| -> Vec<usize> {
            let buf = terminal.backend().buffer();
            let count = |option: &Rect| {
                let cells = option.positions();
                cells.filter(|&cell| buf[cell].modifier.contains(Modifier::REVERSED)).count()
            };
            options.iter().map(count).collect()
        };
        let whole = |option: usize| usize::from(options[option].width);
        assert_eq!(reversed(&terminal), [whole(0), 0, 0]);

        film.event(&key(KeyCode::Right));
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert_eq!(reversed(&terminal), [0, whole(1), 0]);
    }

    /// The alias scene, whose first option runs `action`, between two other scenes.
    fn action_scenes(action: &Action) -> Vec<Scene> {
        let add = ChoiceOption {
            label: "Add".to_owned(),
            then: vec![],
            action: Some(action.clone()),
        };
        let skip = ChoiceOption {
            label: "Skip".to_owned(),
            then: vec![Step::Line(prose!("Fine"))],
            action: None,
        };
        let alias = Scene {
            name: "alias",
            steps: vec![
                Step::Line(prose!("Add the alias?")),
                Step::Choice(Choice {
                    options: vec![add, skip],
                }),
            ],
            ending: Ending::WaitForKey,
        };
        vec![scene(), alias, scene()]
    }

    /// The picked option's action runs once, and its report stays when the viewer comes back to
    /// the screen, however the viewer comes back and regardless of the keys that the viewer presses there.
    #[rstest]
    fn picked_action_runs_once(palette: Palette, area: Rect) {
        let action = Action::AppendLine {
            path: "/home/viewer/.zshrc".into(),
            line: "alias gti='git'".to_owned(),
        };
        let mut film = film_of(action_scenes(&action), palette, area);
        let mut terminal = terminal(area);
        let runs = std::cell::Cell::new(0);
        let mut perform = |performed: &Action| {
            assert_eq!(performed, &action);
            runs.set(runs.get() + 1);
            prose!("Added the alias.")
        };
        // Presses each key as the frame loop does: the film reacts to the key, runs any action,
        // and then plays on.
        let mut press = |film: &mut Film, terminal: &mut Terminal<TestBackend>, code: KeyCode| {
            assert_eq!(film.event(&key(code)), Outcome::Continue);
            film.act(&mut perform);
            film.frame(Duration::from_secs(60), terminal).unwrap();
        };

        film.frame(Duration::from_secs(60), &mut terminal).unwrap();
        press(&mut film, &mut terminal, KeyCode::Char(' '));
        press(&mut film, &mut terminal, KeyCode::Left);
        assert_eq!(runs.get(), 0, "the viewer hasn't picked yet");
        press(&mut film, &mut terminal, KeyCode::Enter);
        assert_eq!(runs.get(), 1);
        let picked = rows(terminal.backend().buffer());
        assert!(picked.iter().any(|row| row == "Added the alias."), "{picked:?}");

        for code in [
            // On to the last scene, and back to the alias screen, which shows complete.
            KeyCode::Char(' '),
            KeyCode::Left,
            KeyCode::Char('1'),
            KeyCode::Char('2'),
            KeyCode::Enter,
            KeyCode::Left,
            // Back past the alias screen, and then forward to replay it from its start.
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Char('1'),
            KeyCode::Enter,
        ] {
            press(&mut film, &mut terminal, code);
            assert_eq!(runs.get(), 1, "after {code:?}");
        }

        press(&mut film, &mut terminal, KeyCode::Left);
        let revisited = rows(terminal.backend().buffer());
        assert!(revisited.iter().any(|row| row == "Added the alias."), "{revisited:?}");
        assert_eq!(runs.get(), 1);
    }

    /// A film of the typical demo's mistakes scene, for a Zsh user in `/home/viewer`, and then
    /// another scene.
    fn mistakes_film(palette: Palette, area: Rect) -> Film {
        film_of(vec![mistakes_scene(), scene()], palette, area)
    }

    /// The typical demo's mistakes scene, for a Zsh user in `/home/viewer`.
    fn mistakes_scene() -> Scene {
        let facts = demo_facts(DemoProfile::Typical);
        let env = SceneEnv {
            home: Some("/home/viewer".into()),
            zdotdir: None,
            config_home: None,
            shell: ShellKind::Zsh,
            search_path: OsString::new(),
        };
        let mistakes = mistakes::scene(&facts, &Verdicts::of(&facts), &env);
        mistakes.expect("the typical profile has a typo to alias")
    }

    /// The facts of the demo `profile`.
    fn demo_facts(profile: DemoProfile) -> Facts {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        profile.facts(WrappedYear::resolve(Some(2026), &now).unwrap())
    }

    /// A film of the typical demo's totals scene, whose first screen asks for a guess, and then
    /// another scene.
    fn totals_film(palette: Palette, area: Rect) -> Film {
        film_of(vec![totals_scene(), scene()], palette, area)
    }

    /// The typical demo's totals scene, whose first screen asks for a guess.
    fn totals_scene() -> Scene {
        let facts = demo_facts(DemoProfile::Typical);
        let totals = totals::scene(&facts, &Verdicts::of(&facts));
        totals.expect("the typical profile has totals")
    }

    /// A scene of the typical demo whose guess sits on the screen that a flood engulfs.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Guessed {
        Totals,
        Age,
    }

    impl Guessed {
        fn scene(self) -> Scene {
            let facts = demo_facts(DemoProfile::Typical);
            let verdicts = Verdicts::of(&facts);
            let scene = match self {
                Self::Totals => totals::scene(&facts, &verdicts),
                Self::Age => age::scene(&facts, &verdicts),
            };
            scene.expect("the typical profile has the scene")
        }

        /// The prompt on the guess's screen once the viewer has answered and come back to it.
        const fn reveal(self) -> &'static str {
            match self {
                Self::Totals => PROMPT_REVEAL_ARCHETYPE,
                Self::Age => PROMPT_REVEAL_AGE,
            }
        }
    }

    /// Left from the revealed screen shows the guess's screen complete with its answer, and Right
    /// from there plays the engulf again.
    #[rstest]
    fn back_from_an_archetype_then_forward_replays_the_engulf(
        palette: Palette,
        area: Rect,
        #[values(Guessed::Totals, Guessed::Age)] guessed: Guessed,
    ) {
        let mut film = film_of(vec![guessed.scene()], palette, area);
        let mut terminal = terminal(area);
        let prompt = |film: &Film| film.player.view().prompt.map(|prompt| prompt.text);
        let engulfing = |film: &Film| {
            let transition = film.player.view().leaving.map(|leaving| leaving.transition);
            matches!(transition, Some(Transition::Engulf(_)))
        };
        film.frame(SETTLED, &mut terminal).unwrap();
        assert_eq!(prompt(&film), Some(PROMPT_CHOOSE));
        film.event(&key(KeyCode::Enter));
        film.frame(SETTLED, &mut terminal).unwrap();
        // The age moves on to its reveal by itself, and the other guesses wait for Space.
        let answered = (guessed == Guessed::Totals).then(|| {
            assert_eq!(prompt(&film), Some(guessed.reveal()));
            let answered = rows(terminal.backend().buffer());
            film.event(&key(KeyCode::Char(' ')));
            assert!(engulfing(&film));
            film.frame(SETTLED, &mut terminal).unwrap();
            answered
        });
        assert_ne!(prompt(&film), Some(guessed.reveal()), "the flood has revealed the screen");

        film.event(&key(KeyCode::Left));
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert_eq!(film.player.view().selection, None);
        assert_eq!(prompt(&film), Some(guessed.reveal()));
        if let Some(answered) = answered {
            assert_eq!(rows(terminal.backend().buffer()), answered);
        }

        film.event(&key(KeyCode::Right));
        assert!(engulfing(&film), "the engulf plays again");
    }

    /// A scene that comes before the choice of a test.
    fn before_scene() -> Scene {
        Scene {
            name: "before",
            steps: vec![Step::Line(prose!("Before the choice"))],
            ending: Ending::WaitForKey,
        }
    }

    /// A gap between two keys that lets every screen settle.
    const SETTLED: Duration = Duration::from_secs(60);

    /// Presses `code` a key at a time, each once the screen has settled, until a row on the screen
    /// contains `needle`.
    fn press_until(
        film: &mut Film,
        terminal: &mut Terminal<TestBackend>,
        code: KeyCode,
        needle: &str,
        perform: &mut impl FnMut(&Action) -> Prose,
    ) {
        for _ in 0..20 {
            if rows(terminal.backend().buffer()).iter().any(|row| row.contains(needle)) {
                return;
            }
            press_for(film, terminal, code, SETTLED, perform);
        }
        panic!("{needle:?} never showed");
    }

    /// Going back past the totals guess clears the answer. Coming forward shows the guess
    /// complete at once and unanswered, and another guess gets its own reaction.
    #[rstest]
    fn going_back_resets_the_totals_guess(palette: Palette, area: Rect) {
        let mut film = film_of(vec![before_scene(), totals_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        let mut perform = |_: &Action| prose!("Nothing to do.");
        film.frame(SETTLED, &mut terminal).unwrap();
        press_for(&mut film, &mut terminal, KeyCode::Char(' '), SETTLED, &mut perform);
        assert_eq!(highlighted(terminal.backend().buffer()), "More");
        press_for(&mut film, &mut terminal, KeyCode::Enter, SETTLED, &mut perform);
        assert!(rows(terminal.backend().buffer()).iter().any(|row| row == "Not quite."));
        press_until(&mut film, &mut terminal, KeyCode::Char(' '), "one line", &mut perform);
        press_until(&mut film, &mut terminal, KeyCode::Left, "Before the choice", &mut perform);

        let arrival = Transition::Sweep.duration();
        press_for(&mut film, &mut terminal, KeyCode::Char(' '), arrival, &mut perform);
        let buf = terminal.backend().buffer();
        let shown = rows(buf);
        assert!(shown.iter().any(|row| row.contains("How many do you think")), "{shown:?}");
        assert!(!shown.iter().any(|row| row == "Not quite."), "{shown:?}");
        assert_eq!(highlighted(buf), "More");
        assert_eq!(row(buf, buf.area.bottom() - 1), PROMPT_CHOOSE);

        press_for(&mut film, &mut terminal, KeyCode::Right, SETTLED, &mut perform);
        press_for(&mut film, &mut terminal, KeyCode::Enter, SETTLED, &mut perform);
        let shown = rows(terminal.backend().buffer());
        assert!(shown.iter().any(|row| row == "You got it!"), "{shown:?}");
    }

    /// An alias that the viewer added keeps its answer and its report when the viewer goes back,
    /// because the line can't come out of the rc file again. The alias is added once.
    #[rstest]
    fn alias_that_was_added_keeps_its_answer(palette: Palette, area: Rect) {
        let mut film = film_of(vec![before_scene(), mistakes_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        let runs = std::cell::Cell::new(0);
        let mut perform = |_: &Action| {
            runs.set(runs.get() + 1);
            prose!("Added the alias.")
        };
        let added = |terminal: &Terminal<TestBackend>| {
            rows(terminal.backend().buffer()).iter().any(|row| row == "Added the alias.")
        };
        film.frame(SETTLED, &mut terminal).unwrap();
        for code in [KeyCode::Char(' '), KeyCode::Left, KeyCode::Enter] {
            press_for(&mut film, &mut terminal, code, SETTLED, &mut perform);
        }
        assert_eq!(runs.get(), 1);
        assert!(added(&terminal));
        press_until(&mut film, &mut terminal, KeyCode::Char(' '), "one line", &mut perform);

        press_for(&mut film, &mut terminal, KeyCode::Left, SETTLED, &mut perform);
        let buf = terminal.backend().buffer();
        assert!(added(&terminal), "{:?}", rows(buf));
        assert_eq!(row(buf, buf.area.bottom() - 1), PROMPT_CONTINUE);
        assert_eq!(highlighted(buf), "");

        press_until(&mut film, &mut terminal, KeyCode::Left, "Before the choice", &mut perform);
        press_for(&mut film, &mut terminal, KeyCode::Char(' '), SETTLED, &mut perform);
        assert!(added(&terminal), "{:?}", rows(terminal.backend().buffer()));
        // Answering again plays the kept answer, and then the scene moves on. The alias isn't
        // added a second time.
        press_for(&mut film, &mut terminal, KeyCode::Char('1'), SETTLED, &mut perform);
        let shown = rows(terminal.backend().buffer());
        assert!(shown.iter().any(|row| row.contains("one line")), "{shown:?}");
        assert_eq!(runs.get(), 1);
    }

    /// A viewer who declined the alias can go back and add it after all.
    #[rstest]
    fn declined_alias_can_be_added_later(palette: Palette, area: Rect) {
        let mut film = film_of(vec![before_scene(), mistakes_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        let runs = std::cell::Cell::new(0);
        let mut perform = |_: &Action| {
            runs.set(runs.get() + 1);
            prose!("Added the alias.")
        };
        film.frame(SETTLED, &mut terminal).unwrap();
        press_for(&mut film, &mut terminal, KeyCode::Char(' '), SETTLED, &mut perform);
        press_for(&mut film, &mut terminal, KeyCode::Enter, SETTLED, &mut perform);
        let shown = rows(terminal.backend().buffer());
        assert!(shown.iter().any(|row| row == "We'll check again next year."), "{shown:?}");
        press_until(&mut film, &mut terminal, KeyCode::Char(' '), "one line", &mut perform);
        press_until(&mut film, &mut terminal, KeyCode::Left, "Before the choice", &mut perform);

        press_for(&mut film, &mut terminal, KeyCode::Char(' '), SETTLED, &mut perform);
        let buf = terminal.backend().buffer();
        assert!(
            !rows(buf).iter().any(|row| row == "We'll check again next year."),
            "{:?}",
            rows(buf)
        );
        assert_eq!(highlighted(buf), "I'll do better");
        assert_eq!(row(buf, buf.area.bottom() - 1), PROMPT_CHOOSE);

        press_for(&mut film, &mut terminal, KeyCode::Left, SETTLED, &mut perform);
        press_for(&mut film, &mut terminal, KeyCode::Enter, SETTLED, &mut perform);
        assert_eq!(runs.get(), 1);
        let shown = rows(terminal.backend().buffer());
        assert!(shown.iter().any(|row| row == "Added the alias."), "{shown:?}");
    }

    /// Backspace at a choice goes back a screen at once, whichever option the highlight is on.
    /// The choice asks again when the viewer comes forward.
    #[rstest]
    #[case::first_option(totals_scene(), &[], "More")]
    #[case::later_option(totals_scene(), &[KeyCode::Right], "Fewer")]
    #[case::alias(mistakes_scene(), &[], "I'll do better")]
    fn backspace_at_a_choice_goes_back(
        palette: Palette,
        area: Rect,
        #[case] asking: Scene,
        #[case] moves: &[KeyCode],
        #[case] highlight: &str,
    ) {
        let mut film = film_of(vec![before_scene(), asking, scene()], palette, area);
        let mut terminal = terminal(area);
        let runs = std::cell::Cell::new(0);
        let mut perform = |_: &Action| {
            runs.set(runs.get() + 1);
            prose!("Added the alias.")
        };
        film.frame(SETTLED, &mut terminal).unwrap();
        press_for(&mut film, &mut terminal, KeyCode::Char(' '), SETTLED, &mut perform);
        for &code in moves {
            press_for(&mut film, &mut terminal, code, SETTLED, &mut perform);
        }
        assert_eq!(highlighted(terminal.backend().buffer()), highlight);

        press_for(&mut film, &mut terminal, KeyCode::Backspace, SETTLED, &mut perform);
        let shown = rows(terminal.backend().buffer());
        assert!(shown.iter().any(|row| row == "Before the choice"), "{shown:?}");
        assert_eq!(runs.get(), 0);

        press_for(&mut film, &mut terminal, KeyCode::Char(' '), SETTLED, &mut perform);
        let buf = terminal.backend().buffer();
        assert_eq!(row(buf, buf.area.bottom() - 1), PROMPT_CHOOSE);
    }

    /// How far the screen after [`before_scene`] has played when the viewer presses a key.
    #[derive(Debug, Clone, Copy)]
    enum Played {
        /// The screen before is still leaving.
        Arriving,
        /// The line is typing out.
        Typing,
        /// The line has typed out, and the screen waits for a key.
        Settled,
    }

    impl Played {
        /// Plays `film` from the moment that the viewer pressed Space on [`before_scene`].
        fn play(self, film: &mut Film, terminal: &mut Terminal<TestBackend>) {
            match self {
                Self::Arriving => assert!(film.player.view().leaving.is_some()),
                Self::Typing => {
                    while film.player.view().leaving.is_some() {
                        film.frame(FRAME_FAST, terminal).unwrap();
                    }
                    assert_eq!(film.player.view().prompt, None, "the line is still typing");
                }
                Self::Settled => film.frame(SETTLED, terminal).unwrap(),
            }
        }
    }

    /// Backspace goes back a screen from an ordinary screen, however far the screen has played.
    #[rstest]
    fn backspace_on_an_ordinary_screen_goes_back(
        palette: Palette,
        area: Rect,
        #[values(Played::Arriving, Played::Typing, Played::Settled)] played: Played,
    ) {
        let mut film = film_of(vec![before_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        let mut perform = |_: &Action| prose!("Nothing to do.");
        film.frame(SETTLED, &mut terminal).unwrap();
        film.event(&key(KeyCode::Char(' ')));
        played.play(&mut film, &mut terminal);

        press_for(&mut film, &mut terminal, KeyCode::Backspace, SETTLED, &mut perform);
        let shown = rows(terminal.backend().buffer());
        assert!(shown.iter().any(|row| row == "Before the choice"), "{shown:?}");
        assert!(!shown.iter().any(|row| row.contains("one line")), "{shown:?}");
    }

    /// A held Backspace goes back one screen for each repeat of the key, as a held Left does.
    #[rstest]
    fn held_backspace_goes_back_as_fast_as_held_left(
        palette: Palette,
        area: Rect,
        #[values(KeyCode::Left, KeyCode::Backspace)] code: KeyCode,
    ) {
        let numbered = |number: u8| Scene {
            name: "numbered",
            steps: vec![Step::Line(prose!("Screen {n}", n = number))],
            ending: Ending::WaitForKey,
        };
        let mut film = film_of((1..=5).map(numbered).collect(), palette, area);
        let mut terminal = terminal(area);
        let mut perform = |_: &Action| prose!("Nothing to do.");
        film.frame(SETTLED, &mut terminal).unwrap();
        press_until(&mut film, &mut terminal, KeyCode::Char(' '), "Screen 5", &mut perform);

        for _ in 0..3 {
            press_for(&mut film, &mut terminal, code, KEY_REPEAT, &mut perform);
        }
        let shown = rows(terminal.backend().buffer());
        assert!(shown.iter().any(|row| row == "Screen 2"), "{shown:?}");
    }

    /// The time from the start of a game to the moment that the viewer can type and the time
    /// left shows.
    fn typing_at() -> Duration {
        GAME_GET_READY + GAME_COUNT * u32::from(GAME_COUNT_FROM) + GAME_GO
    }

    /// Backspace in the typing game deletes the last typed key, and the game keeps the screen.
    #[rstest]
    fn backspace_in_the_game_deletes(palette: Palette, area: Rect) {
        let mut film = film_of(vec![before_scene(), dare_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        let strokes = |film: &Film| {
            let game = film.player.view().game.expect("the game holds the screen");
            game.state.strokes().to_vec()
        };
        to_the_dare(&mut film, &mut terminal);
        to_the_game(&mut film, &mut terminal);
        film.frame(typing_at(), &mut terminal).unwrap();
        film.event(&key(KeyCode::Char('l')));
        film.event(&key(KeyCode::Char('x')));
        assert_eq!(strokes(&film), [Stroke::Right, Stroke::Wrong]);

        film.event(&key(KeyCode::Backspace));
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert_eq!(strokes(&film), [Stroke::Right]);
        assert_eq!(film.player.input_mode(), InputMode::Typing);
        let phase = film.player.view().game.map(|game| game.state.phase());
        assert_eq!(phase, Some(GamePhase::Typing));
    }

    /// A moment of the game in which the viewer can't type.
    #[derive(Debug, Clone, Copy)]
    enum Untyped {
        GetReady,
        Count,
        /// The viewer gave up, and the result shows.
        Result,
    }

    impl Untyped {
        /// Plays `film` from the start of its game to the moment.
        fn reach(self, film: &mut Film, terminal: &mut Terminal<TestBackend>) {
            match self {
                Self::GetReady => {}
                Self::Count => film.frame(GAME_GET_READY, terminal).unwrap(),
                Self::Result => {
                    film.frame(typing_at(), terminal).unwrap();
                    film.event(&key(KeyCode::Esc));
                }
            }
            film.frame(Duration::ZERO, terminal).unwrap();
        }
    }

    /// The game's countdown and result ignore Backspace, so the screen stays as it is.
    #[rstest]
    fn backspace_in_the_game_countdown_does_nothing(
        palette: Palette,
        area: Rect,
        #[values(Untyped::GetReady, Untyped::Count, Untyped::Result)] moment: Untyped,
    ) {
        let mut film = film_of(vec![before_scene(), dare_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        let phase = |film: &Film| film.player.view().game.map(|game| game.state.phase());
        to_the_dare(&mut film, &mut terminal);
        to_the_game(&mut film, &mut terminal);
        moment.reach(&mut film, &mut terminal);
        let before = (phase(&film), rows(terminal.backend().buffer()));
        assert!(before.0.is_some(), "the game holds the screen");

        assert_eq!(film.event(&key(KeyCode::Backspace)), Outcome::Continue);
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert_eq!((phase(&film), rows(terminal.backend().buffer())), before);
        assert_eq!(film.player.input_mode(), InputMode::Typing);
    }

    /// Presses `code` as the frame loop does: the film reacts to the key, runs any action with
    /// `perform`, and then plays on for `gap`.
    fn press_for(
        film: &mut Film,
        terminal: &mut Terminal<TestBackend>,
        code: KeyCode,
        gap: Duration,
        perform: &mut impl FnMut(&Action) -> Prose,
    ) -> Outcome {
        let outcome = film.event(&key(code));
        if outcome == Outcome::Continue {
            film.act(perform);
            film.frame(gap, terminal).unwrap();
        }
        outcome
    }

    /// The text of the cells that `buf` highlights.
    fn highlighted(buf: &Buffer) -> String {
        let cells = buf.content.iter().filter(|cell| cell.modifier.contains(Modifier::REVERSED));
        cells.map(Cell::symbol).collect::<String>().trim().to_owned()
    }

    /// The time between the presses that a held key sends.
    const KEY_REPEAT: Duration = Duration::from_millis(30);

    /// A choice of the typical demo.
    #[derive(Debug, Clone, Copy)]
    enum DemoChoice {
        /// The guess of the totals scene, whose options don't have actions.
        Guess,
        /// The alias choice of the mistakes scene.
        Alias,
    }

    impl DemoChoice {
        /// A film of the scene that asks the choice, and then another scene.
        fn film(self, palette: Palette, area: Rect) -> Film {
            match self {
                Self::Guess => totals_film(palette, area),
                Self::Alias => mistakes_film(palette, area),
            }
        }

        /// The option that the highlight starts on.
        const fn start(self) -> &'static str {
            match self {
                Self::Guess => "More",
                Self::Alias => "I'll do better",
            }
        }
    }

    /// Space never answers a choice, whether the viewer holds Space down or presses it once each
    /// screen has settled. The choice keeps its highlight and keeps asking for enter.
    #[rstest]
    fn space_never_answers_the_demo_choices(
        palette: Palette,
        area: Rect,
        #[values(DemoChoice::Guess, DemoChoice::Alias)] asked: DemoChoice,
        #[values(KEY_REPEAT, Duration::from_secs(60))] gap: Duration,
    ) {
        let mut film = asked.film(palette, area);
        let mut terminal = terminal(area);
        let runs = std::cell::Cell::new(0);
        let mut perform = |_: &Action| {
            runs.set(runs.get() + 1);
            prose!("Added the alias.")
        };
        let mut press_space = |film: &mut Film, terminal: &mut Terminal<TestBackend>| {
            for _ in 0..200 {
                let outcome = press_for(film, terminal, KeyCode::Char(' '), gap, &mut perform);
                assert_eq!(outcome, Outcome::Continue);
            }
        };
        film.frame(gap, &mut terminal).unwrap();
        press_space(&mut film, &mut terminal);
        let at_choice = rows(terminal.backend().buffer());
        press_space(&mut film, &mut terminal);

        let buf = terminal.backend().buffer();
        assert_eq!(rows(buf), at_choice);
        assert_eq!(highlighted(buf), asked.start());
        assert_eq!(row(buf, buf.area.bottom() - 1), PROMPT_CHOOSE);
        assert_eq!(runs.get(), 0);
    }

    /// The highlight starts on "I'll do better". With "Add to …" selected, Space leaves the alias
    /// alone and the prompt asks for enter, which adds the alias.
    #[rstest]
    fn only_enter_adds_the_alias(palette: Palette, area: Rect) {
        let settled = Duration::from_secs(60);
        let mut film = mistakes_film(palette, area);
        let mut terminal = terminal(area);
        let runs = std::cell::Cell::new(0);
        let mut perform = |_: &Action| {
            runs.set(runs.get() + 1);
            prose!("Added the alias.")
        };
        film.frame(settled, &mut terminal).unwrap();
        let buf = terminal.backend().buffer();
        assert_eq!(highlighted(buf), "I'll do better");
        assert_eq!(row(buf, buf.area.bottom() - 1), PROMPT_CHOOSE);

        press_for(&mut film, &mut terminal, KeyCode::Left, settled, &mut perform);
        let buf = terminal.backend().buffer();
        assert_eq!(unix_separators(&highlighted(buf)), "Add to ~/.config/fish/config.fish");
        assert_eq!(row(buf, buf.area.bottom() - 1), PROMPT_CHOOSE);

        press_for(&mut film, &mut terminal, KeyCode::Char(' '), settled, &mut perform);
        assert_eq!(runs.get(), 0);
        let buf = terminal.backend().buffer();
        assert_eq!(unix_separators(&highlighted(buf)), "Add to ~/.config/fish/config.fish");

        press_for(&mut film, &mut terminal, KeyCode::Enter, settled, &mut perform);
        assert_eq!(runs.get(), 1);
        let added = rows(terminal.backend().buffer());
        assert!(added.iter().any(|row| row == "Added the alias."), "{added:?}");
    }

    /// A film whose first scene shows the logo image above a line, followed by a second scene.
    fn logo_film(palette: Palette, area: Rect) -> Film {
        let logo_scene = Scene {
            name: "logo",
            steps: vec![Step::Art(Art::Logo(LogoForm::IMAGE)), Step::Line(prose!("hello"))],
            ending: Ending::WaitForKey,
        };
        let player = Player::new(vec![logo_scene, scene()], area);
        Film::new(player, palette, Some(Logo::kitty(7)), area)
    }

    /// The number of cells of `terminal` that hold Kitty's placeholder for an image.
    fn image_cells(terminal: &Terminal<TestBackend>) -> usize {
        let buf = terminal.backend().buffer();
        buf.content.iter().filter(|cell| cell.symbol().contains('\u{10EEEE}')).count()
    }

    #[rstest]
    fn logo_image_shows_until_the_screen_leaves(palette: Palette, area: Rect) {
        let mut film = logo_film(palette, area);
        let mut terminal = terminal(area);
        // The image appears at once, inside the rows that the screen keeps for it.
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        let shown = image_cells(&terminal);
        assert!(shown > 0);
        film.player.input(Input::Next);
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert_eq!(image_cells(&terminal), shown);

        // The image is still whole as the screen starts to leave, and has gone once the screen
        // has left.
        film.player.input(Input::Next);
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert!(film.player.view().leaving.is_some());
        assert_eq!(image_cells(&terminal), shown);
        film.frame(SCENE_LEAVE, &mut terminal).unwrap();
        let buf = terminal.backend().buffer();
        assert!(is_empty_stage(buf, &palette), "{buf:?}");

        // Going back shows the image again.
        film.player.input(Input::Left);
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert!(film.player.view().leaving.is_none());
        assert_eq!(image_cells(&terminal), shown);
    }

    /// A film whose first screen shows the logo image above a line, and changes to a second
    /// screen of the same scene with `change`.
    fn logo_film_changing_screen(change: Step, palette: Palette, area: Rect) -> Film {
        let logo_scene = Scene {
            name: "logo",
            steps: vec![
                Step::Art(Art::Logo(LogoForm::IMAGE)),
                Step::Line(prose!("hello")),
                change,
                Step::Line(prose!("the next screen")),
            ],
            ending: Ending::WaitForKey,
        };
        let player = Player::new(vec![logo_scene], area);
        Film::new(player, palette, Some(Logo::kitty(7)), area)
    }

    /// A film of the intro with the logo image, followed by a second scene.
    fn intro_logo_film(palette: Palette, area: Rect) -> Film {
        let player = Player::new(vec![intro(2026, LogoForm::IMAGE), scene()], area);
        Film::new(player, palette, Some(Logo::kitty(7)), area)
    }

    /// Plays the first screen of `film` to its end, starts its leave, and returns the rect of the
    /// leaving logo image.
    fn start_leave(film: &mut Film, terminal: &mut Terminal<TestBackend>) -> Rect {
        film.frame(Duration::ZERO, terminal).unwrap();
        film.player.input(Input::Next);
        film.frame(Duration::ZERO, terminal).unwrap();
        film.player.input(Input::Next);
        let view = film.player.view();
        let leaving = view.leaving.expect("the first screen is leaving");
        leaving.composition.logo.expect("the first screen shows the logo image").rect
    }

    /// The cells of `rect` that still show the image on `terminal`.
    fn placed(terminal: &Terminal<TestBackend>, rect: Rect) -> Vec<Position> {
        let buf = terminal.backend().buffer();
        rect.positions().filter(|&position| buf[position].symbol().contains('\u{10EEEE}')).collect()
    }

    /// Partway through the sweep, each column of the image has gone exactly if the sweep has
    /// taken the blank row above the image to the stage in that column.
    #[rstest]
    fn image_cells_leave_with_the_sweep(palette: Palette, area: Rect) {
        let mut film = intro_logo_film(palette, area);
        let mut terminal = terminal(area);
        let rect = start_leave(&mut film, &mut terminal);
        assert_eq!(
            film.player.view().leaving.map(|leaving| leaving.transition),
            Some(Transition::Sweep)
        );
        film.frame(SCENE_LEAVE / 2, &mut terminal).unwrap();

        let placed = placed(&terminal, rect);
        let buf = terminal.backend().buffer();
        let swept = |x: u16| buf[(x, rect.y - 1)].fg == palette.stage;
        for position in rect.positions() {
            assert_eq!(placed.contains(&position), !swept(position.x), "{position:?}");
        }
        let mut columns = rect.left()..rect.right();
        assert!(columns.clone().any(swept) && !columns.all(swept), "{rect:?}");
    }

    /// Partway through the dissolve, the cells of the image that have gone are exactly the cells
    /// that the dissolve has taken to the stage.
    #[rstest]
    fn image_cells_leave_with_the_dissolve(palette: Palette, area: Rect) {
        let mut film = logo_film_changing_screen(Step::NewScreen, palette, area);
        let mut terminal = terminal(area);
        let rect = start_leave(&mut film, &mut terminal);
        assert_eq!(
            film.player.view().leaving.map(|leaving| leaving.transition),
            Some(Transition::Dissolve)
        );
        let elapsed = LEAVE / 2;
        film.frame(elapsed, &mut terminal).unwrap();

        let mut marked = Buffer::filled(area, Cell::new("x"));
        leave(area, &palette).process(elapsed, &mut marked, area);
        let dissolved: Vec<Position> =
            rect.positions().filter(|&position| marked[position].symbol() == " ").collect();
        let placed = placed(&terminal, rect);
        for position in rect.positions() {
            assert_eq!(placed.contains(&position), !dissolved.contains(&position), "{position:?}");
        }
        assert!(!dissolved.is_empty() && !placed.is_empty(), "{dissolved:?}");
    }

    /// Nothing of the image is left once its screen has left, by any transition.
    #[rstest]
    fn no_image_cell_survives_the_leave(
        palette: Palette,
        area: Rect,
        #[values(
            Transition::Sweep,
            Transition::Dissolve,
            Transition::Engulf(Floods::full_color().artisan)
        )]
        transition: Transition,
    ) {
        let mut film = match transition {
            Transition::Sweep | Transition::Finale => intro_logo_film(palette, area),
            Transition::Dissolve => logo_film_changing_screen(Step::NewScreen, palette, area),
            Transition::Engulf(flood) => {
                let engulf = Engulf {
                    flood,
                    reveals: Reveals::Archetype,
                };
                logo_film_changing_screen(Step::Engulf(engulf), palette, area)
            }
        };
        let mut terminal = terminal(area);
        let rect = start_leave(&mut film, &mut terminal);
        let last_frame = Duration::from_millis(1);
        film.frame(transition.exit().saturating_sub(last_frame), &mut terminal).unwrap();
        film.frame(last_frame, &mut terminal).unwrap();
        assert_eq!(placed(&terminal, rect), []);
        assert_eq!(image_cells(&terminal), 0);
    }

    /// A resize in the middle of a leave takes the rest of the image away at once.
    #[rstest]
    fn resize_mid_leave_leaves_no_image(palette: Palette, area: Rect) {
        let mut film = intro_logo_film(palette, area);
        let mut terminal = terminal(area);
        let rect = start_leave(&mut film, &mut terminal);
        film.frame(SCENE_LEAVE / 4, &mut terminal).unwrap();
        assert!(!placed(&terminal, rect).is_empty());
        resize(&mut film, &mut terminal, 100, 30);
        film.frame(Duration::from_millis(1), &mut terminal).unwrap();
        assert!(film.player.view().leaving.is_some());
        assert_eq!(image_cells(&terminal), 0);
    }

    /// The first frame of a leave shows the screen as its last frame did, and the heading keeps
    /// shimmering as the screen sweeps out.
    #[rstest]
    fn leave_starts_from_the_last_frame_of_the_screen(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let heading = Scene {
            name: "heading",
            steps: vec![Step::Art(Art::Heading)],
            ending: Ending::WaitForKey,
        };
        let mut film = film_of(vec![heading, scene()], Palette::new(depth), area);
        let mut terminal = terminal(area);
        let shimmer = film
            .player
            .view()
            .composition
            .effects
            .iter()
            .find_map(|effect| (effect.kind == EffectKind::Shimmer).then_some(effect.area));
        let shimmer = shimmer.expect("the heading shimmers");
        let colors = |terminal: &Terminal<TestBackend>| {
            let buf = terminal.backend().buffer();
            shimmer.positions().map(|position| buf[position].fg).collect::<Vec<_>>()
        };

        film.frame(Duration::from_secs(5), &mut terminal).unwrap();
        let before = colors(&terminal);
        film.player.input(Input::Next);
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert!(film.player.view().leaving.is_some());
        assert_eq!(colors(&terminal), before);

        // The sweep reaches the right end of the heading last.
        let right_end = |colors: Vec<Color>| -> Vec<Color> {
            let width = usize::from(shimmer.width);
            colors.chunks(width).flat_map(|row| row[width - 12..].to_vec()).collect()
        };
        film.frame(Duration::from_millis(100), &mut terminal).unwrap();
        let early = right_end(colors(&terminal));
        film.frame(Duration::from_millis(200), &mut terminal).unwrap();
        let later = right_end(colors(&terminal));
        assert!(film.player.view().leaving.is_some());
        assert_ne!(early, later);
    }

    /// Whether `buf` shows every cell of the logotype at `palette`'s depth, with the logotype's own
    /// colors, in the logotype's rect on the film's screen.
    fn shows_logotype(film: &Film, palette: &Palette, buf: &Buffer) -> bool {
        let view = film.player.view();
        let Some(logotype) = view.composition.logotype else {
            return false;
        };
        let painting: Painting = match palette.depth {
            ColorDepth::TrueColor => LOGOTYPE.truecolor,
            ColorDepth::Ansi256 => LOGOTYPE.ansi256,
        };
        painting.cells().all(|cell| {
            let shown = &buf[(logotype.rect.x + cell.column, logotype.rect.y + cell.row)];
            let fg = cell.style.fg.unwrap_or(palette.stage);
            let bg = cell.style.bg.unwrap_or(palette.stage);
            let symbol = cell.glyph.to_string();
            (shown.symbol(), shown.fg, shown.bg) == (symbol.as_str(), fg, bg)
        })
    }

    /// The first frame of the film shows the whole logo: the image, or every cell of the
    /// logotype in its own colors.
    #[rstest]
    fn logo_is_complete_on_the_first_frame(
        area: Rect,
        #[values(LogoForm::IMAGE, LogoForm::Text)] form: LogoForm,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let logo = matches!(form, LogoForm::Image(_)).then(|| Logo::kitty(7));
        let mut film = Film::new(Player::new(vec![intro(2026, form)], area), palette, logo, area);
        let mut terminal = terminal(area);
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        if matches!(form, LogoForm::Image(_)) {
            assert!(image_cells(&terminal) > 0);
            return;
        }
        let buf = terminal.backend().buffer();
        assert!(shows_logotype(&film, &palette, buf), "{:#?}", rows(buf));
    }

    /// Going back to the intro shows the logotype again at once.
    #[rstest]
    fn logotype_comes_back_at_once(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let mut film = film_of(vec![intro(2026, LogoForm::Text), scene()], palette, area);
        let mut terminal = terminal(area);
        film.player.input(Input::Next);
        film.player.input(Input::Next);
        film.frame(Transition::Sweep.duration(), &mut terminal).unwrap();
        assert!(!shows_logotype(&film, &palette, terminal.backend().buffer()));

        film.player.input(Input::Left);
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert!(film.player.view().leaving.is_none());
        assert!(shows_logotype(&film, &palette, terminal.backend().buffer()));
    }

    /// The time after a typed prompt has appeared at which the prompt's shine is `into_cycle` into
    /// its second cycle of a sweep and a rest.
    fn prompt_shine_at(into_cycle: Duration) -> Duration {
        PROMPT_FADE + SHINE_SWEEP + SHINE_REST + into_cycle
    }

    /// At `after` past the moment when a screen of `step` has appeared, the film keeps the fast
    /// frame rate if anything on the screen is still moving. The screen hands over with `ending`.
    #[rstest]
    #[case::shimmer(
        Step::Art(Art::Heading),
        Ending::AutoAdvance(LONG_WAIT),
        Duration::from_secs(10),
        FRAME_FAST
    )]
    #[case::prompt_sweeping(
        Step::Line(prose!("A line")),
        Ending::WaitForKey,
        prompt_shine_at(SHINE_SWEEP / 2),
        FRAME_FAST
    )]
    #[case::prompt_resting(
        Step::Line(prose!("A line")),
        Ending::WaitForKey,
        prompt_shine_at(SHINE_SWEEP + SHINE_REST / 2),
        FRAME_SLOW
    )]
    #[case::still(
        Step::Line(prose!("A line")),
        Ending::AutoAdvance(LONG_WAIT),
        Duration::from_secs(10),
        FRAME_SLOW
    )]
    fn looping_effects_keep_the_frame_rate(
        palette: Palette,
        area: Rect,
        #[case] step: Step,
        #[case] ending: Ending,
        #[case] after: Duration,
        #[case] interval: Duration,
    ) {
        let first = Scene {
            name: "first",
            steps: vec![step],
            ending,
        };
        let mut film = film_of(vec![first, scene()], palette, area);
        let mut terminal = terminal(area);
        let appeared = film.player.view().composition.segments[0].duration;
        film.frame(appeared + after, &mut terminal).unwrap();
        let view = film.player.view();
        assert!(view.leaving.is_none(), "the first screen still shows");
        assert_eq!(view.prompt.is_some(), ending == Ending::WaitForKey);
        assert_eq!(film.frame_interval(), interval);
    }

    /// The shine of the counting note keeps the fast frame rate during each sweep, and it lets the
    /// film draw at the slow rate during each rest.
    #[rstest]
    #[case::sweeping(SHINE_SWEEP / 2, FRAME_FAST)]
    #[case::resting(SHINE_SWEEP + SHINE_REST / 2, FRAME_SLOW)]
    fn counting_shine_keeps_the_frame_rate_during_its_sweeps(
        palette: Palette,
        area: Rect,
        #[case] into_cycle: Duration,
        #[case] interval: Duration,
    ) {
        let mut film = film(palette, area);
        let mut terminal = terminal(area);
        film.player.set_waiting(Waiting::ForFacts);
        film.player.input(Input::Next);
        film.player.input(Input::Next);
        film.frame(Transition::Sweep.duration(), &mut terminal).unwrap();
        let view = film.player.view();
        assert!(view.waiting && view.leaving.is_none(), "the counting note shows");

        // The shine of the counting note follows the time that the film has played.
        let cycle = SHINE_SWEEP + SHINE_REST;
        let to_next_cycle = cycle.checked_sub(film.played).expect("still in the first cycle");
        film.frame(to_next_cycle + into_cycle, &mut terminal).unwrap();
        assert_eq!(film.frame_interval(), interval);
    }

    /// A prompt counts as motion while it fades in and during each sweep of its shine, on the
    /// bottom row and in the content alike. The skip prompt never shines, so a screen that shows
    /// only the skip prompt draws at the slow rate once the prompt has faded in.
    #[rstest]
    #[case::fading_in(Shine::Sweeps, PROMPT_FADE / 2, true)]
    #[case::sweeping(Shine::Sweeps, PROMPT_FADE + SHINE_SWEEP / 2, true)]
    #[case::resting(Shine::Sweeps, PROMPT_FADE + SHINE_SWEEP + SHINE_REST / 2, false)]
    #[case::skip_prompt_fading_in(Shine::Never, PROMPT_FADE / 2, true)]
    #[case::skip_prompt_faded_in(Shine::Never, PROMPT_FADE + SHINE_SWEEP / 2, false)]
    fn prompt_moves_while_it_fades_in_or_its_shine_sweeps(
        #[case] shine: Shine,
        #[case] shown: Duration,
        #[case] moving: bool,
        #[values(
            PromptPlace::Bottom,
            PromptPlace::Content {
                rect: Rect::new(20, 12, 36, 1),
                flood: Floods::full_color().age,
            }
        )]
        place: PromptPlace,
    ) {
        let text = match shine {
            Shine::Sweeps => PROMPT_CONTINUE,
            Shine::Never => PROMPT_SKIP,
        };
        let composition = Composition::default();
        let view = View {
            composition: &composition,
            playhead: START,
            selection: None,
            prompt: Some(Prompt {
                text,
                place,
                shown,
                shine,
            }),
            leaving: None,
            waiting: false,
            game: None,
            final_card: false,
        };
        assert_eq!(is_moving(&view, Duration::ZERO), moving);
    }

    #[rstest]
    fn frame_interval_follows_the_motion(palette: Palette, area: Rect) {
        let mut film = film(palette, area);
        let mut terminal = terminal(area);
        film.player.set_waiting(Waiting::ForFacts);
        assert_eq!(film.frame_interval(), FRAME_FAST, "typing");

        film.player.input(Input::Next);
        assert_eq!(film.frame_interval(), FRAME_FAST, "the prompt's shine sweeps");

        film.player.input(Input::Next);
        assert_eq!(film.frame_interval(), FRAME_FAST, "leaving");

        film.frame(Transition::Sweep.duration(), &mut terminal).unwrap();
        assert_eq!(film.frame_interval(), FRAME_FAST, "the counting note's shine sweeps");
    }

    #[rstest]
    fn frame_interval_is_fast_while_the_prompt_fades_in(palette: Palette, area: Rect) {
        let mut film = film_of(vec![scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        let typed = film.player.view().composition.segments[0].duration;
        film.frame(typed, &mut terminal).unwrap();
        assert_eq!(film.frame_interval(), FRAME_FAST, "fading in");
    }

    /// Ten seconds after a screen with a ticker has appeared, the film keeps the fast frame rate if
    /// the ticker cycles. A ticker with too few entries to cycle holds still.
    #[rstest]
    #[case::cycling(usize::from(TICKER_ROWS), FRAME_FAST)]
    #[case::too_few(usize::from(TICKER_ROWS) - 1, FRAME_SLOW)]
    fn ticker_keeps_the_frame_rate(
        palette: Palette,
        area: Rect,
        #[case] count: usize,
        #[case] interval: Duration,
    ) {
        let entry = |n| TickerEntry {
            label: format!("{n}:00am"),
            code: format!("cmd-{n}"),
        };
        let ticker = Scene {
            name: "ticker",
            steps: vec![Step::Ticker(Ticker {
                entries: (0..count).map(entry).collect(),
            })],
            ending: Ending::AutoAdvance(Duration::from_secs(60)),
        };
        let mut film = film_of(vec![ticker, scene()], palette, area);
        let mut terminal = terminal(area);
        let appeared = film.player.view().composition.segments[0].duration;
        film.frame(appeared + Duration::from_secs(10), &mut terminal).unwrap();
        assert!(film.player.view().leaving.is_none(), "the ticker's screen still shows");
        assert_eq!(film.frame_interval(), interval);
    }

    #[rstest]
    fn scene_change_sweeps_then_holds_empty_stage(palette: Palette, area: Rect) {
        let mut film = film_of(vec![scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        film.player.input(Input::Next);
        film.player.input(Input::Next);
        let leaving = film.player.view().leaving.map(|leaving| leaving.transition);
        assert_eq!(leaving, Some(Transition::Sweep));

        // The sweep has covered the left of the screen and not yet the right.
        film.frame(SCENE_LEAVE / 2, &mut terminal).unwrap();
        let buf = terminal.backend().buffer();
        let text_row = (0..area.height).find(|&y| !row(buf, y).is_empty()).expect("a text row");
        let text: Vec<u16> =
            (0..area.width).filter(|&x| buf[(x, text_row)].symbol() != " ").collect();
        let (first, last) = (text[0], text[text.len() - 1]);
        // The swept text on the left has become spaces.
        assert!(first > 0, "{text:?}");
        assert_ne!(buf[(last, text_row)].fg, palette.stage);

        // The stage stays empty until the next scene starts.
        let tick = Duration::from_millis(50);
        film.frame(SCENE_LEAVE / 2, &mut terminal).unwrap();
        let mut waited = SCENE_LEAVE;
        while waited + tick < SCENE_LEAVE + SCENE_GAP {
            assert!(is_empty_stage(terminal.backend().buffer(), &palette), "{waited:?}");
            assert_eq!(film.player.view().playhead, START, "{waited:?}");
            film.frame(tick, &mut terminal).unwrap();
            waited += tick;
        }
        let rest = (SCENE_LEAVE + SCENE_GAP).saturating_sub(waited);
        film.frame(rest.saturating_sub(Duration::from_millis(1)), &mut terminal).unwrap();
        assert!(is_empty_stage(terminal.backend().buffer(), &palette));
        assert!(film.player.view().leaving.is_some());

        film.frame(Duration::from_millis(1), &mut terminal).unwrap();
        let view = film.player.view();
        assert!(view.leaving.is_none());
        assert_eq!(view.playhead, START);
    }

    /// What the first screen of a film waits for once it has played.
    #[derive(Debug, Clone, Copy)]
    enum Waits {
        /// Space, which starts the film.
        Key,
        /// An answer to a guess.
        Choice,
    }

    impl Waits {
        /// A film whose first screen waits for this, and then another scene.
        fn film(self, palette: Palette, area: Rect) -> Film {
            let first = match self {
                Self::Key => scene(),
                Self::Choice => Scene {
                    name: "guess",
                    steps: vec![
                        Step::Line(prose!("A guess")),
                        Step::Choice(Choice {
                            options: vec![
                                ChoiceOption {
                                    label: "More".to_owned(),
                                    then: vec![Step::Line(prose!("Right"))],
                                    action: None,
                                },
                                ChoiceOption {
                                    label: "Fewer".to_owned(),
                                    then: vec![Step::Line(prose!("Wrong"))],
                                    action: None,
                                },
                            ],
                        }),
                    ],
                    ending: Ending::WaitForKey,
                },
            };
            film_of(vec![first, scene()], palette, area)
        }

        /// The prompt of the first screen once it has played.
        const fn prompt(self) -> &'static str {
            match self {
                Self::Key => PROMPT_START,
                Self::Choice => PROMPT_CHOOSE,
            }
        }
    }

    #[rstest]
    fn prompt_fades_in_then_shines(
        palette: Palette,
        area: Rect,
        #[values(Waits::Key, Waits::Choice)] waits: Waits,
    ) {
        let mut film = waits.film(palette, area);
        let mut terminal = terminal(area);
        let typed = film.player.view().composition.segments[0].duration;
        film.frame(typed, &mut terminal).unwrap();
        let prompt = film.player.view().prompt.expect("the screen waits for the viewer");
        assert_eq!(prompt.text, waits.prompt());

        // The prompt starts out close to the stage, and brightens without the shine.
        let buf = terminal.backend().buffer();
        let cells = prompt_cells(buf);
        // Text that hasn't left the stage's color yet shows as spaces.
        assert!(cells.len() <= waits.prompt().replace(' ', "").len());
        for cell in &cells {
            assert!(color_gap(cell.fg, palette.stage) <= 8, "{cell:?}");
        }
        let tick = Duration::from_millis(50);
        let mut faded = Duration::ZERO;
        let mut gap = 0;
        while faded + tick < PROMPT_FADE {
            film.frame(tick, &mut terminal).unwrap();
            faded += tick;
            let cells = prompt_cells(terminal.backend().buffer());
            assert!(cells.iter().all(|cell| !cell.modifier.contains(Modifier::BOLD)));
            let brighter = color_gap(cells[0].fg, palette.stage);
            assert!(brighter >= gap, "{faded:?}");
            gap = brighter;
        }

        // Once the fade is done, the prompt has its full color, and the shine sweeps over it.
        film.frame(PROMPT_FADE.saturating_sub(faded), &mut terminal).unwrap();
        for cell in prompt_cells(terminal.backend().buffer()) {
            assert_eq!(cell.fg, palette.muted, "{cell:?}");
            assert!(!cell.modifier.contains(Modifier::BOLD));
        }
        let mut shone = false;
        for _ in 0..SHINE_SWEEP.as_millis() / tick.as_millis() {
            film.frame(tick, &mut terminal).unwrap();
            let cells = prompt_cells(terminal.backend().buffer());
            shone |= cells.iter().any(|cell| cell.modifier.contains(Modifier::BOLD));
        }
        assert!(shone);
    }

    /// How a screen comes to show complete at once.
    #[derive(Debug, Clone, Copy)]
    enum AtOnce {
        /// The viewer skips the typing.
        Skip,
        /// The viewer goes back to the screen.
        Back,
    }

    #[rstest]
    #[case::skip(AtOnce::Skip, Waits::Key)]
    #[case::back(AtOnce::Back, Waits::Key)]
    #[case::skip_to_a_choice(AtOnce::Skip, Waits::Choice)]
    fn revealed_screen_shows_prompt_at_once(
        palette: Palette,
        area: Rect,
        #[case] reveal: AtOnce,
        #[case] waits: Waits,
    ) {
        let mut film = waits.film(palette, area);
        let mut terminal = terminal(area);
        film.frame(Duration::from_millis(10), &mut terminal).unwrap();
        let expected = match reveal {
            AtOnce::Skip => {
                film.player.input(Input::Next);
                waits.prompt()
            }
            AtOnce::Back => {
                film.player.input(Input::Next);
                film.player.input(Input::Next);
                film.frame(Transition::Sweep.duration(), &mut terminal).unwrap();
                film.player.input(Input::Left);
                PROMPT_CONTINUE
            }
        };
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert_eq!(film.player.view().prompt.map(|prompt| prompt.text), Some(expected));
        let buf = terminal.backend().buffer();
        let cells = prompt_cells(buf);
        assert_eq!(cells.len(), expected.replace(' ', "").len());
        for cell in cells {
            assert_eq!(cell.fg, palette.muted, "{cell:?}");
        }
    }

    /// A dare to type `ls` with one option, which leads to the game.
    fn dare_scene() -> Scene {
        let game = TypingGame {
            target: "ls".to_owned(),
            allowed: Duration::from_secs(3),
        };
        Scene {
            name: "dare",
            steps: vec![
                Step::Line(prose!("Dare")),
                Step::Choice(Choice {
                    options: vec![ChoiceOption {
                        label: "Yes".to_owned(),
                        then: vec![Step::Game(game)],
                        action: None,
                    }],
                }),
            ],
            ending: Ending::AutoAdvance(GAME_AFTER),
        }
    }

    /// Plays [`before_scene`] at the start of `film`, and moves on to the [`dare_scene`] after it.
    fn to_the_dare(film: &mut Film, terminal: &mut Terminal<TestBackend>) {
        film.frame(Duration::from_secs(60), terminal).unwrap();
        assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
    }

    /// Goes back from the scene after the [`dare_scene`] to the [`before_scene`], and comes
    /// forward to the dare, which asks again.
    fn back_past_the_dare(film: &mut Film, terminal: &mut Terminal<TestBackend>) {
        film.event(&key(KeyCode::Left));
        film.frame(Duration::from_secs(60), terminal).unwrap();
        film.event(&key(KeyCode::Left));
        film.frame(Duration::from_secs(60), terminal).unwrap();
        let shown = rows(terminal.backend().buffer());
        assert!(shown.iter().any(|row| row == "Before the choice"), "{shown:?}");
        film.event(&key(KeyCode::Char(' ')));
    }

    /// Plays `film` to the start of the game of [`dare_scene`], once the dare has dissolved.
    fn to_the_game(film: &mut Film, terminal: &mut Terminal<TestBackend>) {
        film.frame(Duration::from_secs(60), terminal).unwrap();
        assert_eq!(film.event(&key(KeyCode::Enter)), Outcome::Continue);
        film.frame(Duration::from_secs(60), terminal).unwrap();
        film.frame(LEAVE, terminal).unwrap();
    }

    /// A game that the viewer plays again shows "press esc to skip" on the prompt row, which the
    /// first play leaves empty. Escape gives the replay up.
    #[rstest]
    fn replay_draws_the_skip_prompt(palette: Palette, area: Rect) {
        let mut film = film_of(vec![before_scene(), dare_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        let prompt_row = |terminal: &Terminal<TestBackend>| {
            let buf = terminal.backend().buffer();
            row(buf, buf.area.bottom() - 1)
        };
        to_the_dare(&mut film, &mut terminal);
        to_the_game(&mut film, &mut terminal);
        film.frame(GAME_GET_READY, &mut terminal).unwrap();
        assert_eq!(prompt_row(&terminal), "");

        film.event(&key(KeyCode::Esc));
        film.frame(GAME_ENDING, &mut terminal).unwrap();
        film.frame(GAME_AFTER, &mut terminal).unwrap();
        film.frame(Duration::from_secs(60), &mut terminal).unwrap();
        assert!(rows(terminal.backend().buffer()).iter().any(|row| row == "one line of typing"));
        back_past_the_dare(&mut film, &mut terminal);

        to_the_game(&mut film, &mut terminal);
        film.frame(GAME_GET_READY, &mut terminal).unwrap();
        let shown = rows(terminal.backend().buffer()).join("\n");
        assert!(shown.contains("Get ready to type!"), "{shown}");
        assert_eq!(prompt_row(&terminal), PROMPT_SKIP);

        film.event(&key(KeyCode::Esc));
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert_eq!(prompt_row(&terminal), "");
        let phase = film.player.view().game.map(|game| game.state.phase());
        assert_eq!(phase, Some(GamePhase::OutOfTime));
    }

    /// Plays `film` of [`dare_scene`] through the game once, giving the game up, and then back to
    /// the start of the game again.
    fn to_the_replay(film: &mut Film, terminal: &mut Terminal<TestBackend>) {
        to_the_dare(film, terminal);
        to_the_game(film, terminal);
        film.event(&key(KeyCode::Esc));
        film.frame(GAME_ENDING, terminal).unwrap();
        film.frame(Duration::from_secs(60), terminal).unwrap();
        film.frame(Duration::from_secs(60), terminal).unwrap();
        back_past_the_dare(film, terminal);
        to_the_game(film, terminal);
    }

    /// The skip prompt shows only while the replayed game is running, and the running game keeps
    /// the fast frame rate by itself.
    #[rstest]
    fn skip_prompt_leaves_the_frame_rate_to_the_game(palette: Palette, area: Rect) {
        let mut film = film_of(vec![before_scene(), dare_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        to_the_replay(&mut film, &mut terminal);
        let mut shown = 0;
        while film.player.view().prompt.is_some_and(|prompt| prompt.text == PROMPT_SKIP) {
            let game = film.player.view().game.expect("the game shows with the skip prompt");
            assert!(!game.state.finished(), "{:?}", game.state.phase());
            assert_eq!(film.frame_interval(), FRAME_FAST, "{:?}", game.state.phase());
            shown += 1;
            film.frame(Duration::from_millis(50), &mut terminal).unwrap();
        }
        assert!(shown > 0, "the skip prompt showed");
    }

    /// The skip prompt fades in to the muted color and stays there: it never takes the bold
    /// highlight of the shine.
    #[rstest]
    fn skip_prompt_never_shines(palette: Palette, area: Rect) {
        let mut film = film_of(vec![before_scene(), dare_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        to_the_replay(&mut film, &mut terminal);

        let tick = Duration::from_millis(50);
        let mut faded = 0;
        while film.player.view().prompt.is_some_and(|prompt| prompt.text == PROMPT_SKIP) {
            let prompt = film.player.view().prompt.expect("the skip prompt shows");
            for cell in prompt_cells(terminal.backend().buffer()) {
                assert!(!cell.modifier.contains(Modifier::BOLD), "{:?}: {cell:?}", prompt.shown);
                assert_ne!(cell.fg, palette.text, "{:?}: {cell:?}", prompt.shown);
                if prompt.shown >= PROMPT_FADE {
                    assert_eq!(cell.fg, palette.muted, "{:?}: {cell:?}", prompt.shown);
                }
            }
            faded += usize::from(prompt.shown >= PROMPT_FADE);
            film.frame(tick, &mut terminal).unwrap();
        }
        let cycle = (SHINE_SWEEP + SHINE_REST).as_millis() / tick.as_millis();
        assert!(
            faded > usize::try_from(cycle).unwrap(),
            "the prompt showed through a shine's cycle"
        );
    }

    #[rstest]
    fn game_draws_in_place_of_its_screen(palette: Palette, area: Rect) {
        let mut film = film_of(vec![dare_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        to_the_game(&mut film, &mut terminal);
        film.frame(GAME_GET_READY, &mut terminal).unwrap();
        let shown = rows(terminal.backend().buffer()).join("\n");
        assert!(shown.contains("Get ready to type!"), "{shown}");
        assert!(!shown.contains("Dare"), "{shown}");
        assert_eq!(film.frame_interval(), FRAME_FAST, "the game is moving");
    }

    #[rstest]
    fn game_reads_keys_as_typing(palette: Palette, area: Rect) {
        let mut film = film_of(vec![dare_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        to_the_game(&mut film, &mut terminal);

        // Space does nothing during the countdown.
        assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
        film.frame(GAME_GET_READY + GAME_COUNT * u32::from(GAME_COUNT_FROM), &mut terminal)
            .unwrap();
        let typed = |film: &Film| film.player.view().game.map(|game| game.state.strokes().len());
        assert_eq!(typed(&film), Some(0));

        for code in [KeyCode::Char('q'), KeyCode::Char(' '), KeyCode::Enter, KeyCode::Left] {
            assert_eq!(film.event(&key(code)), Outcome::Continue, "{code:?}");
        }
        assert_eq!(typed(&film), Some(2));
        film.event(&key(KeyCode::Backspace));
        assert_eq!(typed(&film), Some(1));

        assert_eq!(film.event(&key(KeyCode::Esc)), Outcome::Continue);
        let phase = film.player.view().game.map(|game| game.state.phase());
        assert_eq!(phase, Some(GamePhase::OutOfTime));
        let ctrl_c = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(film.event(&ctrl_c), Outcome::Quit);
    }

    /// Longer than any screen of the demo takes to play.
    const LONG: Duration = Duration::from_secs(60);

    /// A scene, and then the solo demo's totals scene, whose stats end before Artisan, and then
    /// another scene.
    fn solo_totals_film(palette: Palette, area: Rect) -> Film {
        let facts = demo_facts(DemoProfile::Solo);
        let totals = totals::scene(&facts, &Verdicts::of(&facts));
        let totals = totals.expect("the solo profile has totals");
        film_of(vec![scene(), totals, scene()], palette, area)
    }

    /// The flood of Artisan at `palette`'s depth.
    fn artisan(palette: &Palette) -> Flood {
        palette.depth.quantize_flood(Floods::full_color().artisan)
    }

    /// Plays `film` to the end of the stats of [`solo_totals_film`], and returns the screen there.
    fn to_the_stats(film: &mut Film, terminal: &mut Terminal<TestBackend>) -> Buffer {
        film.frame(LONG, terminal).unwrap();
        assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
        film.frame(LONG, terminal).unwrap();
        let buf = terminal.backend().buffer().clone();
        let shown = rows(&buf).join("\n");
        assert!(shown.contains("None of your commands were run by agents."), "{shown}");
        buf
    }

    /// The named prompt on the stats keeps the fast frame rate during each sweep of its shine, and
    /// lets the film draw at the slow rate during each rest. The engulf that the prompt leads to
    /// is a leave, so the engulf draws at the fast rate.
    #[rstest]
    fn named_prompt_and_engulf_keep_the_frame_rate(palette: Palette, area: Rect) {
        let mut film = solo_totals_film(palette, area);
        let mut terminal = terminal(area);
        to_the_stats(&mut film, &mut terminal);
        let cycle = (SHINE_SWEEP + SHINE_REST).as_millis();
        let (mut fast, mut slow) = (0, 0);
        for _ in 0..2 * cycle / 10 {
            let prompt = film.player.view().prompt.expect("the named prompt shows");
            assert_eq!(prompt.text, PROMPT_REVEAL_ARCHETYPE);
            let shining = prompt.shine_elapsed().expect("the named prompt shines");
            let into_cycle = shining.as_millis() % cycle;
            let sweeping = into_cycle < SHINE_SWEEP.as_millis();
            let expected = if sweeping {
                FRAME_FAST
            } else {
                FRAME_SLOW
            };
            assert_eq!(film.frame_interval(), expected, "{into_cycle} ms into the shine's cycle");
            fast += usize::from(sweeping);
            slow += usize::from(!sweeping);
            film.frame(Duration::from_millis(10), &mut terminal).unwrap();
        }
        assert!(fast > 0 && slow > 0, "{fast} fast frames, {slow} slow frames");

        assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
        film.frame(FRAME_FAST, &mut terminal).unwrap();
        let transition = film.player.view().leaving.map(|leaving| leaving.transition);
        assert!(matches!(transition, Some(Transition::Engulf(_))), "{transition:?}");
        assert_eq!(film.frame_interval(), FRAME_FAST, "the engulf");
    }

    /// Whether `cell` shows nothing but the flood's background.
    fn shows_only(cell: &Cell, background: Color) -> bool {
        cell.bg == background && (cell.symbol() == " " || cell.fg == background)
    }

    /// Space grows the archetype's flood over the stats. The flooded cells take the flood's
    /// background, and the stats outside the flood stay as they were, along with the prompt under
    /// them. No frame shows the empty stage, and once the flood has covered the screen, only the
    /// flood is left until "Archetype:" starts to type.
    #[rstest]
    fn archetype_flood_engulfs_the_stats(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let flood = artisan(&palette);
        let mut film = solo_totals_film(palette, area);
        let mut terminal = terminal(area);
        let stats = to_the_stats(&mut film, &mut terminal);
        let prompt_row = (0..area.height).find(|&y| row(&stats, y) == PROMPT_REVEAL_ARCHETYPE);
        let prompt_row = prompt_row.expect("the stats end with the reveal prompt");
        assert_eq!(row(&stats, area.bottom() - 1), "");

        assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
        let mut partway = false;
        let mut prompt_partway = false;
        let mut bare_flood = false;
        let mut typing = false;
        for _ in 0..200 {
            film.frame(FRAME_FAST, &mut terminal).unwrap();
            let buf = terminal.backend().buffer();
            let every_cell = || buf.content.iter();
            assert!(!is_empty_stage(buf, &palette), "{:?}", film.player.view().playhead);
            if depth == ColorDepth::Ansi256 {
                let indexed = |color| matches!(color, Color::Indexed(_));
                assert!(every_cell().all(|cell| indexed(cell.fg) && indexed(cell.bg)));
            }
            if film.player.view().leaving.is_none() {
                if rows(buf).is_empty() {
                    bare_flood |= every_cell().all(|cell| shows_only(cell, flood.background));
                    continue;
                }
                typing = rows(buf) == ["A"];
                break;
            }
            let mut flooded = 0;
            let mut outside = 0;
            let mut prompt_flooded = 0;
            let mut prompt_outside = 0;
            for position in area.positions() {
                let cell = &buf[position];
                let before = &stats[position];
                let text = usize::from(before.symbol() != " ");
                // The prompt keeps its glyphs, under a shine that keeps moving.
                if position.y == prompt_row {
                    if cell.bg == flood.background {
                        prompt_flooded += text;
                    } else {
                        assert_eq!(cell.symbol(), before.symbol(), "{position:?}");
                        prompt_outside += text;
                    }
                } else if cell.bg == flood.background {
                    flooded += text;
                } else {
                    assert_eq!(cell, before, "{position:?}");
                    outside += text;
                }
            }
            partway |= flooded > 0 && outside > 0;
            prompt_partway |= prompt_flooded > 0 && prompt_outside > 0;
        }
        assert!(partway, "no frame shows the flood partway over the stats");
        assert!(prompt_partway, "no frame shows the flood partway over the prompt");
        assert!(bare_flood, "no frame shows only the flood");
        assert!(typing, "\"Archetype:\" doesn't type onto the flood");
    }

    /// "Archetype:" types onto the flood after a beat on the bare flood, and the name lands
    /// without sweeping the flood again: every cell of every frame of the archetype keeps the
    /// flood's background, and the text shows in the flood's foreground.
    #[rstest]
    fn archetype_screen_starts_flooded(palette: Palette, area: Rect) {
        let flood = artisan(&palette);
        let mut film = solo_totals_film(palette, area);
        let mut terminal = terminal(area);
        to_the_stats(&mut film, &mut terminal);
        assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
        film.frame(FLOOD, &mut terminal).unwrap();
        let view = film.player.view();
        assert!(view.leaving.is_none());
        assert_eq!(view.playhead, START);
        let sweeps = view.composition.effects.iter();
        let sweeps = sweeps.filter(|effect| matches!(effect.kind, EffectKind::Flood(_))).count();
        assert_eq!(sweeps, 0, "the name sweeps the flood again");

        let mut texts: Vec<String> = Vec::new();
        let mut first_text = None;
        for _ in 0..300 {
            let buf = terminal.backend().buffer();
            for cell in &buf.content {
                assert_eq!(cell.bg, flood.background, "{cell:?}");
                if cell.symbol() != " " {
                    assert_eq!(cell.fg, flood.foreground, "{cell:?}");
                }
            }
            let text = rows(buf).join("\n");
            if !text.is_empty() && texts.last() != Some(&text) {
                first_text.get_or_insert_with(|| film.player.view().playhead.elapsed);
                texts.push(text);
            }
            film.frame(FRAME_FAST, &mut terminal).unwrap();
        }
        let first_text = first_text.expect("the archetype shows text");
        assert!(first_text >= BEAT_SHORT, "the text starts {first_text:?} into the flood");
        assert_eq!(texts[..3], ["A", "Ar", "Arc"]);
        assert!(texts.contains(&"Archetype:".to_owned()), "{texts:#?}");
        let last = texts.last().expect("the archetype shows text");
        assert!(last.starts_with("Archetype:\nARTISAN\n"), "{last}");
    }

    /// Going back to the archetype from the next scene shows it complete, on the bare flood.
    #[rstest]
    fn back_to_the_archetype_shows_it_flooded(palette: Palette, area: Rect) {
        let flood = artisan(&palette);
        let mut film = solo_totals_film(palette, area);
        let mut terminal = terminal(area);
        to_the_stats(&mut film, &mut terminal);
        for _ in 0..2 {
            assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
            film.frame(LONG, &mut terminal).unwrap();
        }
        assert_eq!(rows(terminal.backend().buffer())[0], "one line of typing");

        assert_eq!(film.event(&key(KeyCode::Left)), Outcome::Continue);
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        let buf = terminal.backend().buffer();
        assert!(buf.content.iter().all(|cell| cell.bg == flood.background));
        let shown = rows(buf);
        assert_eq!(shown[..2], ["Archetype:", "ARTISAN"]);
        assert_eq!(shown.last().map(String::as_str), Some(PROMPT_CONTINUE));
    }

    /// A film of a scene whose stats end with the prompt to reveal an archetype on `flood`, a
    /// flood in full color, and then another scene.
    fn reveal_film(flood: Flood, palette: Palette, area: Rect) -> Film {
        let reveal = Scene {
            name: "reveal",
            steps: vec![
                Step::Line(prose!("Some stats")),
                Step::Line(prose!("More stats")),
                Step::Engulf(Engulf {
                    flood,
                    reveals: Reveals::Archetype,
                }),
                Step::Line(prose!("NAME")),
            ],
            ending: Ending::WaitForKey,
        };
        film_of(vec![reveal, scene()], palette, area)
    }

    /// On a screen that a flood engulfs next, the prompt is the last line of the content: one
    /// blank row below the stats, and centered in the same column as the stats. The bottom row
    /// stays empty.
    #[rstest]
    fn reveal_prompt_sits_under_the_stats(
        palette: Palette,
        #[values(Rect::new(0, 0, 80, 24), Rect::new(0, 0, 120, 40))] area: Rect,
    ) {
        let mut film = reveal_film(Floods::full_color().age, palette, area);
        let mut terminal = terminal(area);
        film.frame(LONG, &mut terminal).unwrap();
        let buf = terminal.backend().buffer();
        let showing: Vec<u16> = (0..area.height).filter(|&y| !row(buf, y).is_empty()).collect();
        let shown: Vec<String> = showing.iter().map(|&y| row(buf, y)).collect();
        assert_eq!(shown, ["Some stats", "More stats", PROMPT_REVEAL_ARCHETYPE]);
        let [_, last, prompt] = showing[..] else {
            panic!("{showing:?}");
        };
        assert_eq!(prompt, last + 2);
        assert!(prompt < area.bottom() - 1, "{prompt}");
        // Twice the middle column of a row's text, which rounds the same way for each row.
        let doubled_middle = |y: u16| {
            let mut text = (0..area.width).filter(|&x| buf[(x, y)].symbol() != " ");
            let first = text.next().unwrap();
            first + text.next_back().unwrap_or(first)
        };
        let off = doubled_middle(prompt).abs_diff(doubled_middle(last));
        assert!(off <= 2, "the prompt is {off} half columns off the stats' middle");
    }

    /// The cells of the reveal prompt's text in a frame, and the time since the prompt started to
    /// fade in.
    struct PromptFrame {
        shown: Duration,
        cells: Vec<Cell>,
    }

    /// The frames of the reveal prompt of [`reveal_film`] on `flood`, from the end of the stats
    /// through two cycles of the shine.
    fn reveal_prompt_frames(flood: Flood, palette: Palette, area: Rect) -> Vec<PromptFrame> {
        let mut film = reveal_film(flood, palette, area);
        let mut terminal = terminal(area);
        let typed = film.player.view().composition.segments[0].duration;
        film.frame(typed, &mut terminal).unwrap();
        let tick = Duration::from_millis(20);
        let until = PROMPT_FADE + (SHINE_SWEEP + SHINE_REST) * 2;
        let mut frames = Vec::new();
        loop {
            let prompt = film.player.view().prompt.expect("the stats wait for space");
            if prompt.shown > until {
                return frames;
            }
            let buf = terminal.backend().buffer();
            // Text in the stage's color shows as spaces, so the prompt's row can be empty.
            let y = (0..area.height).find(|&y| row(buf, y) == prompt.text);
            let cells = y.into_iter().flat_map(|y| (0..area.width).map(move |x| (x, y)));
            frames.push(PromptFrame {
                shown: prompt.shown,
                cells: cells
                    .map(|position| buf[position].clone())
                    .filter(|cell| cell.symbol() != " ")
                    .collect(),
            });
            film.frame(tick, &mut terminal).unwrap();
        }
    }

    /// The reveal prompt fades in from the stage to the color of the flood that it leads to, and
    /// shows in that color between the sweeps of the shine. The prompt is never bold or italic.
    #[rstest]
    #[case::amber(Floods::full_color().age)]
    #[case::teal(Floods::full_color().symbiosis)]
    fn reveal_prompt_takes_the_flood_color(
        #[case] flood: Flood,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
        area: Rect,
    ) {
        let palette = Palette::new(depth);
        let color = depth.quantize(flood.background);
        let frames = reveal_prompt_frames(flood, palette, area);
        for cell in frames.iter().flat_map(|frame| &frame.cells) {
            assert!(!cell.modifier.intersects(Modifier::BOLD | Modifier::ITALIC), "{cell:?}");
            assert_eq!(cell.bg, palette.stage, "{cell:?}");
        }
        assert!(frames[0].cells.iter().all(|cell| cell.fg != color), "the prompt doesn't fade in");
        let resting = PROMPT_FADE + SHINE_SWEEP..PROMPT_FADE + SHINE_SWEEP + SHINE_REST;
        let mut rested = 0;
        for frame in frames.iter().filter(|frame| resting.contains(&frame.shown)) {
            for cell in &frame.cells {
                assert_eq!(cell.fg, color, "{:?} into the prompt", frame.shown);
            }
            rested += 1;
        }
        assert!(rested > 0);
    }

    /// The shine sweeps a band of a lighter color than the flood's over the reveal prompt, from
    /// left to right and over every letter.
    #[rstest]
    #[case::amber(Floods::full_color().age)]
    #[case::teal(Floods::full_color().symbiosis)]
    fn reveal_prompt_shines(
        #[case] flood: Flood,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
        area: Rect,
    ) {
        let palette = Palette::new(depth);
        let color = depth.quantize(flood.background);
        let frames = reveal_prompt_frames(flood, palette, area);
        let sweeping = PROMPT_FADE..PROMPT_FADE + SHINE_SWEEP;
        let letters = frames.iter().map(|frame| frame.cells.len()).max().unwrap_or_default();
        let mut ever_lit = vec![false; letters];
        let mut band_starts = Vec::new();
        for frame in frames.iter().filter(|frame| sweeping.contains(&frame.shown)) {
            let mut lit = (0..).zip(&frame.cells).filter(|(_, cell)| cell.fg != color).peekable();
            if let Some(&(start, _)) = lit.peek() {
                band_starts.push(start);
            }
            for (index, cell) in lit {
                assert!(lightness(cell.fg) > lightness(color), "{cell:?} isn't lighter");
                ever_lit[index] = true;
            }
        }
        assert!(ever_lit.iter().all(|&lit| lit), "{ever_lit:?}");
        assert!(band_starts.is_sorted(), "{band_starts:?}");
    }

    /// Each frame of the engulf at 256 colors on the smallest screen, in a debug build, takes well
    /// under the time between frames.
    ///
    /// Each frame's time is its fastest of several runs, so that the load of the machine that
    /// runs the tests doesn't count. The first run fills the memo of the color matcher, as the
    /// first engulf of a film does.
    #[rstest]
    fn engulf_frame_fits_the_frame_budget(area: Rect) {
        let palette = Palette::new(ColorDepth::Ansi256);
        let frames = usize::try_from(FLOOD.as_millis() / FRAME_FAST.as_millis()).unwrap();
        let mut fastest = vec![Duration::MAX; frames];
        let mut first_run = Vec::with_capacity(frames);
        for run in 0..5 {
            let mut film = solo_totals_film(palette, area);
            let mut terminal = terminal(area);
            to_the_stats(&mut film, &mut terminal);
            assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
            for frame in &mut fastest {
                let start = Instant::now();
                film.frame(FRAME_FAST, &mut terminal).unwrap();
                let took = start.elapsed();
                *frame = (*frame).min(took);
                if run == 0 {
                    first_run.push(took);
                }
            }
            assert!(film.player.view().leaving.is_some(), "the engulf ended early");
        }
        let slowest = fastest.iter().max().copied().unwrap_or_default();
        let first_slowest = first_run.iter().max().copied().unwrap_or_default();
        eprintln!(
            "Engulf frames at 256 colors, 80x24: slowest {slowest:?} of the fastest runs, slowest \
             {first_slowest:?} in the first run"
        );
        assert!(slowest < FRAME_FAST, "{fastest:?}");
    }

    /// The words that [`FakeCard`] draws on the middle row.
    const CARD_WORDS: &str = "the card";

    /// The number of copies that a [`FakeCard`] has made.
    type Made = Arc<AtomicUsize>;

    /// A card that draws [`CARD_WORDS`], and that counts its copies.
    struct FakeCard {
        /// Whether each copy succeeds.
        copies: Copies,
        made: Made,
    }

    /// How the copies of a [`FakeCard`] go.
    #[derive(Debug, Clone, Copy)]
    enum Copies {
        Succeed,
        Fail,
    }

    impl FinalCard for FakeCard {
        fn draw(&self, _logo: Option<&mut Logo>, palette: &Palette, area: Rect, buf: &mut Buffer) {
            draw_note(CARD_WORDS, area, palette, buf);
        }

        fn copy(&self) -> eyre::Result<()> {
            self.made.fetch_add(1, Ordering::Relaxed);
            match self.copies {
                Copies::Succeed => Ok(()),
                Copies::Fail => Err(eyre::eyre!("there's no clipboard")),
            }
        }
    }

    /// A film of one scene, followed by a feature of one scene and a [`FakeCard`] whose copies
    /// go as `copies` and add up in `made`.
    fn card_film(copies: Copies, made: &Made, palette: Palette, area: Rect) -> Film {
        let mut film = film(palette, area);
        film.add_feature(Feature {
            scenes: vec![Scene {
                name: "outro",
                steps: vec![Step::Line(prose!("See you"))],
                ending: Ending::WaitForKey,
            }],
            card: Box::new(FakeCard {
                copies,
                made: Arc::clone(made),
            }),
        });
        film
    }

    /// Plays `film` through its two scenes to its final card.
    fn to_the_card(film: &mut Film, terminal: &mut Terminal<TestBackend>) {
        for leave in [Transition::Sweep, Transition::Finale] {
            film.frame(Duration::ZERO, terminal).unwrap();
            assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
            assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
            film.frame(leave.duration(), terminal).unwrap();
        }
        film.frame(Duration::ZERO, terminal).unwrap();
        assert!(film.player.view().final_card);
    }

    /// The prompt's text on the bottom row of `terminal`.
    fn bottom_row(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        row(buf, buf.area.bottom() - 1)
    }

    /// The film draws the feature's card on the last screen, above the card's prompt, and only
    /// once the screen before it has left.
    #[rstest]
    fn final_card_ends_the_film(palette: Palette, area: Rect) {
        let made = Made::default();
        let mut film = card_film(Copies::Succeed, &made, palette, area);
        let mut terminal = terminal(area);
        for leave in [Transition::Sweep, Transition::Finale] {
            film.frame(Duration::ZERO, &mut terminal).unwrap();
            film.event(&key(KeyCode::Char(' ')));
            film.event(&key(KeyCode::Char(' ')));
            film.frame(Duration::ZERO, &mut terminal).unwrap();
            assert!(!rows(terminal.backend().buffer()).contains(&CARD_WORDS.to_owned()));
            film.frame(leave.duration(), &mut terminal).unwrap();
        }
        film.frame(PROMPT_FADE, &mut terminal).unwrap();
        assert_eq!(rows(terminal.backend().buffer()), [CARD_WORDS, PROMPT_FINAL]);
        assert_eq!(bottom_row(&terminal), PROMPT_FINAL);

        // The card holds: moving on does nothing, and quitting ends the film.
        assert_eq!(film.event(&key(KeyCode::Char(' '))), Outcome::Continue);
        film.frame(LONG_WAIT, &mut terminal).unwrap();
        assert_eq!(rows(terminal.backend().buffer()), [CARD_WORDS, PROMPT_FINAL]);
        assert_eq!(made.load(Ordering::Relaxed), 0);
        assert_eq!(film.event(&key(KeyCode::Char('q'))), Outcome::Quit);
    }

    /// `c` copies the card, and a notice that says how the copy went replaces the prompt for a
    /// moment.
    #[rstest]
    #[case::copied(Copies::Succeed, NOTICE_COPIED)]
    #[case::failed(Copies::Fail, NOTICE_COPY_FAILED)]
    fn c_copies_the_final_card(
        palette: Palette,
        area: Rect,
        #[case] copies: Copies,
        #[case] notice: &str,
    ) {
        let made = Made::default();
        let mut film = card_film(copies, &made, palette, area);
        let mut terminal = terminal(area);
        to_the_card(&mut film, &mut terminal);

        assert_eq!(film.event(&key(KeyCode::Char('c'))), Outcome::Continue);
        assert_eq!(made.load(Ordering::Relaxed), 1);
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert_eq!(bottom_row(&terminal), notice);
        let cells = prompt_cells(terminal.backend().buffer()).into_iter().map(|cell| cell.fg);
        assert!(cells.collect::<Vec<_>>().iter().all(|&fg| fg == palette.muted));
        assert!(rows(terminal.backend().buffer()).contains(&CARD_WORDS.to_owned()));

        let almost = NOTICE.checked_sub(Duration::from_millis(1)).unwrap();
        film.frame(almost, &mut terminal).unwrap();
        assert_eq!(bottom_row(&terminal), notice);
        film.frame(Duration::from_millis(1), &mut terminal).unwrap();
        assert_eq!(bottom_row(&terminal), PROMPT_FINAL);

        // Copying again shows the notice again.
        film.event(&key(KeyCode::Char('c')));
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert_eq!(made.load(Ordering::Relaxed), 2);
        assert_eq!(bottom_row(&terminal), notice);
    }

    /// Going back from the card takes its notice away, and coming back shows the card's prompt.
    #[rstest]
    fn back_ends_the_notice(palette: Palette, area: Rect) {
        let made = Made::default();
        let mut film = card_film(Copies::Succeed, &made, palette, area);
        let mut terminal = terminal(area);
        to_the_card(&mut film, &mut terminal);
        film.event(&key(KeyCode::Char('c')));

        film.event(&key(KeyCode::Backspace));
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert!(!film.player.view().final_card);
        assert_eq!(bottom_row(&terminal), PROMPT_CONTINUE);
        assert!(rows(terminal.backend().buffer()).contains(&"See you".to_owned()));

        // The notice doesn't come back with the card.
        film.event(&key(KeyCode::Char(' ')));
        film.frame(Transition::Finale.duration(), &mut terminal).unwrap();
        assert!(film.player.view().final_card);
        film.frame(PROMPT_FADE, &mut terminal).unwrap();
        assert_eq!(bottom_row(&terminal), PROMPT_FINAL);
    }

    /// `c` copies only the final card, and does nothing on the other screens.
    #[rstest]
    fn c_elsewhere_copies_nothing(palette: Palette, area: Rect) {
        let made = Made::default();
        let mut film = card_film(Copies::Succeed, &made, palette, area);
        let mut terminal = terminal(area);
        film.frame(LONG_WAIT, &mut terminal).unwrap();

        assert_eq!(film.event(&key(KeyCode::Char('c'))), Outcome::Continue);
        film.frame(Duration::ZERO, &mut terminal).unwrap();
        assert_eq!(made.load(Ordering::Relaxed), 0);
        assert_eq!(bottom_row(&terminal), PROMPT_START);
    }

    /// Ctrl+Z suspends the film below the minimum size too.
    #[cfg(unix)]
    #[rstest]
    fn ctrl_z_suspends_the_film(
        palette: Palette,
        #[values(area(), Rect::new(0, 0, 20, 5))] size: Rect,
    ) {
        let mut film = film(palette, size);
        let ctrl_z = Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(film.event(&ctrl_z), Outcome::Suspend);
    }

    /// Ctrl+Z suspends the film in the typing game.
    #[cfg(unix)]
    #[rstest]
    fn ctrl_z_suspends_the_film_in_the_game(palette: Palette, area: Rect) {
        let mut film = film_of(vec![before_scene(), dare_scene(), scene()], palette, area);
        let mut terminal = terminal(area);
        to_the_dare(&mut film, &mut terminal);
        to_the_game(&mut film, &mut terminal);
        assert!(film.player.view().game.is_some(), "the game holds the screen");
        let ctrl_z = Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(film.event(&ctrl_z), Outcome::Suspend);
    }

    /// After a suspend, the film lays itself out for the size that the terminal has now and draws
    /// the logo image again.
    #[rstest]
    fn resuming_redraws_everything(palette: Palette, area: Rect) {
        let mut film = logo_film(palette, area);
        let mut terminal = terminal(area);
        film.frame(Duration::from_millis(50), &mut terminal).unwrap();
        assert!(film.logo.as_ref().is_some_and(Logo::is_encoded));
        let smaller = Rect::new(0, 0, 40, 10);
        film.resumed(smaller);
        assert_eq!(film.area, smaller);
        assert!(film.logo.as_ref().is_some_and(|logo| !logo.is_encoded()));
    }
}
