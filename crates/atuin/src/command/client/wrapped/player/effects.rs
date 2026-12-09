//! Motion on top of a drawn screen: dissolves, sweeps, engulfs, landings, floods, the prompt's
//! fade, the shine and the shimmer.
//!
//! Every effect is stateless across frames. A frame builds the effects that are active at the
//! view's time and processes each of them once with the time that has passed since it started,
//! so a frame at a given time is deterministic and a skip shows finished effects.

use std::time::Duration;

use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use tachyonfx::{ColorSpace, Effect, Interpolatable as _, Interpolation, Motion, SimpleRng, fx};

use super::compose::{Composition, EffectKind, Playhead};
use super::draw::prompt_rect;
use super::palette::{ColorDepth, Gradient, Palette};
use super::playback::{Prompt, PromptPlace, Transition, View};
use super::script::Flood;
use super::timing::{
    ENGULF_FADE, FINALE_LEAVE, FLOOD, LEAVE, PROMPT_FADE, SCENE_LEAVE, SCENE_SWEEP_EDGE,
    SHIMMER_PERIOD, SHINE_BAND, SHINE_REST, SHINE_SWEEP,
};

/// The seed of the random scatter of the dissolves, which keeps a frame at a given time the same
/// each time that it is drawn.
const SCATTER_SEED: u32 = 0x5eed;

/// The glyph that [`mark_for_leave`] puts in a cell.
const LEAVE_MARK: &str = "█";

/// Applies every effect that is active in `view` to `buf`, as of the view's time.
///
/// The caller draws the stage, then the composition (the leaving one while `view.leaving` is
/// set, complete) and its prompt, and then calls this function. The effects of a leaving screen
/// keep the screen's clock, so a shimmer keeps moving as the screen leaves. A game draws its own
/// effects, so the effects of a composition that a game has taken over don't apply.
pub fn apply_effects(view: &View<'_>, palette: &Palette, area: Rect, buf: &mut Buffer) {
    let area = area.intersection(buf.area);
    if let Some(leaving) = &view.leaving {
        if leaving.game.is_none() {
            apply_composition_effects(leaving.composition, &leaving.playhead(), palette, area, buf);
        }
        if let Some(prompt) = &leaving.prompt {
            let highlight = highlight(prompt, leaving.composition, &leaving.playhead(), palette);
            apply_prompt_effects(prompt, area, highlight, palette.depth, buf);
        }
        let mut leave = match leaving.transition {
            Transition::Dissolve => leave(area, palette),
            Transition::Sweep => scene_leave(area, palette),
            Transition::Finale => finale_leave(area, palette),
            Transition::Engulf(colors) => {
                engulf(area, palette.depth.quantize_flood(colors), palette.depth)
            }
        };
        leave.process(leaving.elapsed, buf, area);
        return;
    }
    if view.game.is_none() {
        apply_composition_effects(view.composition, &view.playhead, palette, area, buf);
    }
    if let Some(prompt) = &view.prompt {
        let highlight = highlight(prompt, view.composition, &view.playhead, palette);
        apply_prompt_effects(prompt, area, highlight, palette.depth, buf);
    }
}

/// The style of the text of `prompt` under the band of the shine, on `composition` at `playhead`.
///
/// A muted prompt turns bold in the color of the text, or of the text on the flood if a flood
/// is in force. A prompt in a flood's color takes a lighter color.
fn highlight(
    prompt: &Prompt,
    composition: &Composition,
    playhead: &Playhead,
    palette: &Palette,
) -> Style {
    match prompt.place {
        PromptPlace::Bottom => {
            let color = flood_in_force(composition, playhead)
                .map_or(palette.text, |colors| palette.depth.quantize(colors.foreground));
            Style::new().fg(color).add_modifier(Modifier::BOLD)
        }
        PromptPlace::Content { flood, .. } => Style::new().fg(palette.teaser(flood).shine),
    }
}

/// Marks every cell of `rect` with a glyph on the stage, which the leave of the screen takes to
/// the stage along with the text.
///
/// The marks stand in for something that the effects can't reach, such as an image. Mark the
/// cells before [`apply_effects`], and then ask [`taken_to_stage`] about each of them.
pub fn mark_for_leave(rect: Rect, palette: &Palette, buf: &mut Buffer) {
    for position in rect.intersection(buf.area).positions() {
        let cell = &mut buf[position];
        cell.reset();
        cell.set_symbol(LEAVE_MARK).set_style(palette.stage_style());
    }
}

/// Whether the leave has taken `cell`, which [`mark_for_leave`] marked, to the stage: the
/// dissolve has blanked the mark, or the sweep has faded the mark into the background.
pub fn taken_to_stage(cell: &Cell) -> bool {
    cell.symbol() != LEAVE_MARK || cell.fg == cell.bg
}

/// Fades in `prompt` on a screen of `area`, and then sweeps the [`shine`] in `highlight` over the
/// prompt's text if the prompt shines.
fn apply_prompt_effects(
    prompt: &Prompt,
    area: Rect,
    highlight: Style,
    depth: ColorDepth,
    buf: &mut Buffer,
) {
    let text = prompt_rect(prompt, area);
    if prompt.shown < PROMPT_FADE {
        let text = text.intersection(buf.area);
        fade_in(text, depth).process(prompt.shown, buf, text);
    } else if let Some(shining) = prompt.shine_elapsed() {
        apply_shine(text, highlight, shining, buf);
    }
}

/// Applies the [`shine`] over `area` to `buf`, as of `elapsed` since the first sweep started.
///
/// Each sweep takes [`SHINE_SWEEP`], and [`SHINE_REST`] passes before the next one.
pub fn apply_shine(area: Rect, highlight: Style, elapsed: Duration, buf: &mut Buffer) {
    let area = area.intersection(buf.area);
    if let Some(into_sweep) = shine_sweep(elapsed) {
        shine(area, highlight).process(into_sweep, buf, area);
    }
}

/// How far the shine is into its current sweep, `elapsed` since the first sweep started, or
/// `None` if the shine is resting between two sweeps.
pub fn shine_sweep(elapsed: Duration) -> Option<Duration> {
    let into_cycle = looped(elapsed, SHINE_SWEEP.saturating_add(SHINE_REST));
    (into_cycle < SHINE_SWEEP).then_some(into_cycle)
}

/// A highlight that sweeps left to right over `area` over [`SHINE_SWEEP`].
///
/// The highlighted text takes the style `highlight`, whose color has to be readable on the
/// background of `area`.
pub fn shine(area: Rect, highlight: Style) -> Effect {
    let band = f32::from(SHINE_BAND);
    fx::effect_fn((), (SHINE_SWEEP, Interpolation::Linear), move |(), context, cells| {
        let width = f32::from(context.area.width);
        let start = context.alpha().mul_add(width + band, -band);
        for (position, cell) in cells {
            let column = f32::from(position.x - context.area.x);
            if cell.symbol() != " " && (start..start + band).contains(&column) {
                cell.set_style(highlight);
            }
        }
    })
    .with_area(area)
}

/// Shows a space in `cell` if its text has the color of its background.
///
/// A terminal with a translucent background shows text in a palette color as an opaque shape, even
/// if the palette color has the background's color, so effects that hide text by recoloring it
/// have to blank the text as well.
fn blank_hidden_text(cell: &mut Cell) {
    if cell.fg == cell.bg {
        cell.set_symbol(" ");
    }
}

/// Fades in the text in `area`, from the color of its background, over [`PROMPT_FADE`].
///
/// The colors follow `depth`.
pub fn fade_in(area: Rect, depth: ColorDepth) -> Effect {
    fx::effect_fn((), (PROMPT_FADE, Interpolation::SineInOut), move |(), context, cells| {
        let alpha = context.alpha();
        for (_, cell) in cells {
            cell.set_fg(depth.quantize(cell.bg.lerp(&cell.fg, alpha)));
            blank_hidden_text(cell);
        }
    })
    .with_area(area)
}

/// Sweeps everything in `area` out to the stage over [`SCENE_LEAVE`], from the left, behind a
/// soft edge.
pub fn scene_leave(area: Rect, palette: &Palette) -> Effect {
    let timer = (SCENE_LEAVE, Interpolation::SineInOut);
    let sweep = fx::sweep_out(Motion::LeftToRight, SCENE_SWEEP_EDGE, 0, palette.stage, timer)
        .with_color_space(ColorSpace::Rgb);
    let depth = palette.depth;
    let stage = depth.quantize(palette.stage);
    let quantize = fx::effect_fn((), timer, move |(), _, cells| {
        for (_, cell) in cells {
            let (fg, bg) = (depth.quantize(cell.fg), depth.quantize(cell.bg));
            cell.set_fg(fg).set_bg(bg);
            if bg == stage {
                blank_hidden_text(cell);
            }
        }
    });
    fx::parallel(&[sweep, quantize]).with_area(area)
}

/// Dissolves the text in `area` over [`LEAVE`], while the background fades to the stage.
pub fn leave(area: Rect, palette: &Palette) -> Effect {
    dissolve_out(area, palette, (LEAVE, Interpolation::Linear))
}

/// Dissolves the text in `area` slowly over [`FINALE_LEAVE`], while the background fades to the
/// stage.
pub fn finale_leave(area: Rect, palette: &Palette) -> Effect {
    dissolve_out(area, palette, (FINALE_LEAVE, Interpolation::SineInOut))
}

fn dissolve_out(area: Rect, palette: &Palette, timer: (Duration, Interpolation)) -> Effect {
    let (stage, depth) = (palette.stage, palette.depth);
    let fade = fx::effect_fn((), timer, move |(), context, cells| {
        let alpha = context.alpha();
        for (_, cell) in cells {
            if cell.bg != stage {
                cell.set_bg(depth.quantize(cell.bg.lerp(&stage, alpha)));
            }
        }
    });
    let dissolve = fx::dissolve(timer).with_rng(SimpleRng::new(SCATTER_SEED));
    fx::parallel(&[dissolve, fade]).with_area(area)
}

/// Makes the text in `area` land over `duration`.
pub fn land(area: Rect, duration: Duration) -> Effect {
    fx::coalesce((duration, Interpolation::QuadOut))
        .with_rng(SimpleRng::new(SCATTER_SEED))
        .with_area(area)
}

/// Sweeps the colors of `flood` over `area` from the left, over [`FLOOD`].
///
/// The cells keep their modifiers, and stay flooded once the sweep has finished.
pub fn flood(area: Rect, flood: Flood) -> Effect {
    fx::effect_fn((), (FLOOD, Interpolation::SineInOut), move |(), context, cells| {
        let front = context.alpha() * f32::from(context.area.width);
        for (position, cell) in cells {
            if f32::from(position.x - context.area.x) < front {
                cell.set_fg(flood.foreground);
                cell.set_bg(flood.background);
            }
        }
    })
    .with_area(area)
}

/// Grows `flood` from the center of `area` as a box in the proportions of `area`, until the box
/// covers everything in `area`, over [`FLOOD`].
///
/// Each cell takes the flood's background as the flood reaches it, and the cell's text fades
/// into that background over the [`ENGULF_FADE`] columns behind the front. Near every edge of
/// `area`, the text fades over the columns that are left to the edge instead, so that only the
/// flood is left once the flood has covered `area`. The colors follow `depth`.
pub fn engulf(area: Rect, flood: Flood, depth: ColorDepth) -> Effect {
    let fade = f32::from(ENGULF_FADE.max(1));
    // The visible flood grows with the square of its front, so an ease-out of the front is
    // enough to make the flood burst out at first and settle at the edges.
    fx::effect_fn((), (FLOOD, Interpolation::QuadOut), move |(), context, cells| {
        let spread = Spread::new(context.area);
        let farthest = spread.farthest();
        let front = context.alpha() * farthest;
        for (position, cell) in cells {
            let distance = spread.to(position);
            let behind = front - distance;
            if behind <= 0.0 {
                continue;
            }
            // The fade goes in as many steps as ENGULF_FADE has columns, which keeps the faded
            // colors few, so the color matcher finds most of them in its memo.
            let band = fade.min(farthest - distance);
            let faded = ((behind / band * fade).ceil() / fade).min(1.0);
            let fg = ColorSpace::Rgb.lerp(&cell.fg, &flood.background, faded);
            cell.set_fg(depth.quantize(fg)).set_bg(flood.background);
            blank_hidden_text(cell);
        }
    })
    .with_area(area)
}

/// How far the box of an engulf has to grow from the center of an area to reach each cell of the
/// area, in columns from the center to the box's left or right side.
struct Spread {
    center_x: f32,
    center_y: f32,
    half_width: f32,
    /// The columns that one row counts for, which keep the box in the proportions of the area.
    row: f32,
}

impl Spread {
    fn new(area: Rect) -> Self {
        let width = f32::from(area.width);
        let height = f32::from(area.height.max(1));
        Self {
            center_x: f32::from(area.x) + width / 2.0,
            center_y: f32::from(area.y) + height / 2.0,
            half_width: width / 2.0,
            row: width / height,
        }
    }

    /// How far the box has to grow to reach the center of the cell at `position`.
    fn to(&self, position: Position) -> f32 {
        let columns = (f32::from(position.x) + 0.5 - self.center_x).abs();
        let rows = (f32::from(position.y) + 0.5 - self.center_y).abs();
        columns.max(rows * self.row)
    }

    /// How far the box has to grow to cover every cell of the area, which is to the edges of the
    /// area.
    const fn farthest(&self) -> f32 {
        self.half_width
    }
}

/// Colors the text in `area` along `gradient`, and scrolls the colors right across the text at a
/// constant speed. The colors repeat every [`SHIMMER_PERIOD`].
///
/// The shimmer mirrors `gradient`: the colors run from the gradient's start at the left edge of
/// `area` to its end at the right edge, and back to its start across a second width of `area` off
/// the screen. Both widths' worth of colors scroll through `area` over a period, so the colors
/// loop without a seam.
///
/// Process the effect with the time since the period started, which is less than the period.
pub fn shimmer(area: Rect, gradient: Gradient) -> Effect {
    fx::effect_fn((), (SHIMMER_PERIOD, Interpolation::Linear), move |(), context, cells| {
        let last_column = f32::from(context.area.width.saturating_sub(1).max(1));
        for (position, cell) in cells {
            if cell.symbol() == " " {
                continue;
            }
            let along = f32::from(position.x - context.area.x) / last_column;
            // The place of the cell in the two mirrored widths, from 0 to 2. The colors scroll
            // right, so the place falls over the period.
            let mirrored = 2.0f32.mul_add(-context.alpha(), along).rem_euclid(2.0);
            cell.set_fg(gradient.at(1.0 - (1.0 - mirrored).abs()));
        }
    })
    .with_area(area)
}

/// Draws the tickers of `c` as of `at`, and then processes the effects of `c` that have started by
/// `at`.
fn apply_composition_effects(
    c: &Composition,
    at: &Playhead,
    palette: &Palette,
    area: Rect,
    buf: &mut Buffer,
) {
    for ticker in &c.tickers {
        ticker.draw(at, palette, buf);
    }
    for timed in &c.effects {
        let Some(elapsed) = timed.elapsed_since_start(at) else {
            continue;
        };
        let target = timed.area.intersection(area);
        match timed.kind {
            // A finished landing leaves the text as drawn.
            EffectKind::Land(_) if timed.segment < at.segment => {}
            EffectKind::Land(duration) => {
                land(target, duration).process(elapsed, buf, area);
            }
            EffectKind::Flood(colors) => {
                flood(target, palette.depth.quantize_flood(colors)).process(elapsed, buf, area);
            }
            EffectKind::Flooded(colors) => {
                flood(target, palette.depth.quantize_flood(colors)).process(FLOOD, buf, area);
            }
            EffectKind::Shimmer => {
                let elapsed = looped(elapsed, SHIMMER_PERIOD);
                shimmer(target, palette.heading).process(elapsed, buf, area);
            }
        }
    }
}

/// The flood of the latest flood effect of `c` that has started by `at`.
fn flood_in_force(c: &Composition, at: &Playhead) -> Option<Flood> {
    c.effects.iter().rev().find_map(|timed| match timed.kind {
        EffectKind::Flood(colors) | EffectKind::Flooded(colors)
            if timed.elapsed_since_start(at).is_some() =>
        {
            Some(colors)
        }
        _ => None,
    })
}

/// The time since the start of the current loop of `period`.
fn looped(elapsed: Duration, period: Duration) -> Duration {
    let into_loop = elapsed.as_nanos() % period.as_nanos().max(1);
    Duration::from_nanos(u64::try_from(into_loop).expect("a loop is shorter than 584 years"))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashSet};
    use std::time::Duration;

    use ratatui::buffer::{Buffer, Cell};
    use ratatui::layout::{Position, Rect};
    use ratatui::style::{Color, Modifier, Style};
    use rstest::{fixture, rstest};
    use tachyonfx::color_to_hsl;

    use super::{
        apply_effects, apply_shine, engulf, flood, land, leave, looped, scene_leave, shimmer, shine,
    };
    use crate::command::client::wrapped::content::heading_art::HEADING;
    use crate::command::client::wrapped::player::compose::{
        Composition, EffectKind, Playhead, compose,
    };
    use crate::command::client::wrapped::player::draw::{
        PROMPT_CONTINUE, centered_on, draw_composition, draw_prompt, draw_stage, prompt_line,
    };
    use crate::command::client::wrapped::player::palette::{
        ColorDepth, Floods, HEADING_256, Palette,
    };
    use crate::command::client::wrapped::player::playback::{
        LeaveProgress, Prompt, PromptPlace, Shine, Transition, View,
    };
    use crate::command::client::wrapped::player::prose::prose;
    use crate::command::client::wrapped::player::script::{
        Art, Engulf, Flood, LogoForm, Reveals, Step,
    };
    use crate::command::client::wrapped::player::timing::{
        ART_LAND, FINALE_LEAVE, FLOOD, FRAME_FAST, LAND, LEAVE, PROMPT_FADE, SCENE_LEAVE,
        SHIMMER_PERIOD, SHINE_REST, SHINE_SWEEP,
    };

    #[fixture]
    fn area() -> Rect {
        Rect::new(0, 0, 80, 24)
    }

    #[fixture]
    fn palette() -> Palette {
        Palette::new(ColorDepth::TrueColor)
    }

    fn floods(palette: &Palette) -> Flood {
        let Floods { manners, .. } = palette.floods;
        manners
    }

    fn at(segment: usize, millis: u64) -> Playhead {
        Playhead {
            segment,
            elapsed: Duration::from_millis(millis),
        }
    }

    fn view(composition: &Composition, playhead: Playhead) -> View<'_> {
        View {
            composition,
            playhead,
            selection: None,
            prompt: None,
            leaving: None,
            waiting: false,
            game: None,
            final_card: false,
        }
    }

    /// A reveal of `*loud*` text on a flood, followed by a key wait and a second line.
    fn flooded(palette: &Palette, area: Rect) -> Composition {
        flooded_with(floods(palette), area)
    }

    /// [`flooded`], with the given flood.
    fn flooded_with(flood: Flood, area: Rect) -> Composition {
        let steps = [
            Step::Reveal {
                lead: None,
                prose: prose!("*loud*"),
                flood: Some(flood),
            },
            Step::WaitForKey,
            Step::Line(prose!("later")),
        ];
        compose(&steps, &[], area)
    }

    /// Draws the stage, the composition and the effects as of `playhead`.
    fn frame(
        composition: &Composition,
        playhead: Playhead,
        palette: &Palette,
        area: Rect,
    ) -> Buffer {
        let mut buf = Buffer::empty(area);
        draw_stage(palette, area, &mut buf);
        draw_composition(composition, &playhead, palette, &mut buf);
        apply_effects(&view(composition, playhead), palette, area, &mut buf);
        buf
    }

    fn text_cells(buf: &Buffer) -> Vec<Position> {
        buf.area.positions().filter(|&p| buf[p].symbol() != " ").collect()
    }

    #[rstest]
    #[case::mid_sweep(at(0, 300))]
    #[case::finished(at(0, 60_000))]
    #[case::later_segment(at(1, 500))]
    fn effects_are_deterministic(area: Rect, palette: Palette, #[case] playhead: Playhead) {
        let composition = flooded(&palette, area);
        let first = frame(&composition, playhead, &palette, area);
        let second = frame(&composition, playhead, &palette, area);
        assert_eq!(first, second);
    }

    #[rstest]
    fn flood_finishes_with_flood_background(area: Rect, palette: Palette) {
        let composition = flooded(&palette, area);
        let flood = floods(&palette);
        let buf = frame(&composition, at(0, 60_000), &palette, area);
        assert!(buf.content.iter().all(|cell| cell.bg == flood.background));
        let text = text_cells(&buf);
        assert!(!text.is_empty());
        for pos in text {
            assert_eq!(buf[pos].fg, flood.foreground, "{pos:?}");
        }
    }

    #[rstest]
    fn flood_keeps_modifiers_of_the_text(area: Rect, palette: Palette) {
        let composition = flooded(&palette, area);
        let buf = frame(&composition, at(0, 60_000), &palette, area);
        let pos = text_cells(&buf)[0];
        assert!(buf[pos].modifier.contains(Modifier::BOLD));
    }

    #[rstest]
    fn flood_stays_through_later_segments(area: Rect, palette: Palette) {
        let composition = flooded(&palette, area);
        let flood = floods(&palette);
        let buf = frame(&composition, at(1, 60_000), &palette, area);
        assert!(buf.content.iter().all(|cell| cell.bg == flood.background));
        let (first, second) = (text_cells(&buf)[0], *text_cells(&buf).last().unwrap());
        assert_eq!(buf[first].fg, flood.foreground);
        assert_eq!(buf[second].fg, flood.foreground);
    }

    #[rstest]
    fn flood_sweeps_in_from_the_left(area: Rect, palette: Palette) {
        let composition = flooded(&palette, area);
        let flood = floods(&palette);
        let started = composition.effects[0].at;
        let millis = u64::try_from((started + FLOOD / 2).as_millis()).unwrap();
        let buf = frame(&composition, at(0, millis), &palette, area);
        let left = buf[(0, 0)].bg;
        let right = buf[(area.width - 1, 0)].bg;
        assert_eq!(left, flood.background);
        assert_eq!(right, palette.stage);
    }

    #[rstest]
    fn flood_waits_for_its_start(area: Rect, palette: Palette) {
        let composition = flooded(&palette, area);
        let buf = frame(&composition, at(0, 0), &palette, area);
        assert!(buf.content.iter().all(|cell| cell.bg == palette.stage));
    }

    #[rstest]
    fn land_done_shows_text(area: Rect, palette: Palette) {
        let composition = compose(
            &[Step::Reveal {
                lead: None,
                prose: prose!("hello world"),
                flood: None,
            }],
            &[],
            area,
        );
        let target = composition.effects[0].at + LAND;
        let millis = u64::try_from(target.as_millis()).unwrap();
        let landed = frame(&composition, at(0, millis), &palette, area);
        let mut plain = Buffer::empty(area);
        draw_stage(&palette, area, &mut plain);
        draw_composition(&composition, &at(0, millis), &palette, &mut plain);
        assert_eq!(landed, plain);
        // A skip shows the same finished state.
        let skipped = frame(&composition, at(0, 600_000), &palette, area);
        assert_eq!(skipped, plain);
    }

    #[rstest]
    fn land_starts_with_scattered_text(area: Rect, palette: Palette) {
        let composition = compose(
            &[Step::Reveal {
                lead: None,
                prose: prose!("hello world"),
                flood: None,
            }],
            &[],
            area,
        );
        let start = composition.effects[0].at;
        let millis = u64::try_from(start.as_millis()).unwrap();
        let landing = frame(&composition, at(0, millis), &palette, area);
        let complete = frame(&composition, at(0, 600_000), &palette, area);
        assert!(text_cells(&landing).len() < text_cells(&complete).len());
    }

    #[rstest]
    fn shine_moves_over_time(area: Rect, palette: Palette) {
        let composition = compose(&[Step::Line(prose!("hi"))], &[], area);
        let prompt_row = area.height - 1;
        let row_at = |millis: u64| {
            let mut buf = Buffer::empty(area);
            draw_stage(&palette, area, &mut buf);
            draw_prompt(&faded_in(0), area, &palette, &mut buf);
            let mut shown = view(&composition, at(0, 0));
            shown.prompt = Some(faded_in(millis));
            apply_effects(&shown, &palette, area, &mut buf);
            (0..area.width).map(|x| buf[(x, prompt_row)].fg).collect::<Vec<Color>>()
        };
        assert_ne!(row_at(300), row_at(900));
        let cycle = u64::try_from((SHINE_SWEEP + SHINE_REST).as_millis()).unwrap();
        assert_eq!(row_at(900), row_at(900 + cycle));
    }

    /// The prompt, `millis` after it finished fading in.
    fn faded_in(millis: u64) -> Prompt {
        Prompt {
            text: PROMPT_CONTINUE,
            place: PromptPlace::Bottom,
            shown: PROMPT_FADE + Duration::from_millis(millis),
            shine: Shine::Sweeps,
        }
    }

    #[rstest]
    fn shine_crosses_the_prompt_text_over_a_sweep(area: Rect, palette: Palette) {
        let composition = compose(&[Step::Line(prose!("hi"))], &[], area);
        let text = centered_on(prompt_line(area), PROMPT_CONTINUE);
        let bold_at = |fraction: f64| {
            let mut buf = Buffer::empty(area);
            draw_stage(&palette, area, &mut buf);
            draw_prompt(&faded_in(0), area, &palette, &mut buf);
            let mut shown = view(&composition, at(0, 0));
            shown.prompt = Some(Prompt {
                text: PROMPT_CONTINUE,
                place: PromptPlace::Bottom,
                shown: PROMPT_FADE + SHINE_SWEEP.mul_f64(fraction),
                shine: Shine::Sweeps,
            });
            apply_effects(&shown, &palette, area, &mut buf);
            let bold = |&x: &u16| buf[(x, text.y)].modifier.contains(Modifier::BOLD);
            (text.left()..text.right()).filter(bold).collect::<Vec<u16>>()
        };
        assert!(bold_at(0.1).iter().all(|&x| x < text.x + text.width / 4), "{:?}", bold_at(0.1));
        assert!(!bold_at(0.1).is_empty());
        let late = bold_at(0.9);
        assert!(!late.is_empty() && late.iter().all(|&x| x >= text.x + text.width * 3 / 4));
    }

    #[rstest]
    fn shine_rests_between_sweeps(area: Rect, palette: Palette) {
        let line = centered_on(prompt_line(area), PROMPT_CONTINUE);
        let bold_at = |elapsed: Duration| {
            let mut buf = Buffer::empty(area);
            draw_stage(&palette, area, &mut buf);
            draw_prompt(&faded_in(0), area, &palette, &mut buf);
            let highlight = Style::new().fg(palette.text).add_modifier(Modifier::BOLD);
            apply_shine(line, highlight, elapsed, &mut buf);
            line.positions().filter(|&p| buf[p].modifier.contains(Modifier::BOLD)).count()
        };
        let every_50ms = |from: Duration, to: Duration| {
            let steps = to.saturating_sub(from).as_millis() / 50;
            (0..u32::try_from(steps).unwrap())
                .map(move |step| from + Duration::from_millis(50) * step)
        };
        let cycle = SHINE_SWEEP + SHINE_REST;
        let sweeping: usize = every_50ms(Duration::ZERO, SHINE_SWEEP).map(bold_at).sum();
        assert!(sweeping > 0);
        for elapsed in every_50ms(SHINE_SWEEP, cycle) {
            assert_eq!(bold_at(elapsed), 0, "{elapsed:?}");
        }
        let middle = SHINE_SWEEP / 2;
        assert!(bold_at(middle) > 0);
        assert_eq!(bold_at(middle), bold_at(middle + cycle));
    }

    #[rstest]
    fn shine_stays_on_the_prompt_line(area: Rect, palette: Palette) {
        let mut buf = Buffer::empty(area);
        draw_stage(&palette, area, &mut buf);
        let before = buf.clone();
        let line = Rect::new(0, area.height - 1, area.width, 1);
        let mut effect = shine(line, Style::new().fg(palette.text));
        effect.process(SHINE_SWEEP / 2, &mut buf, area);
        assert_eq!(buf, before);
    }

    #[rstest]
    fn leave_dissolves_the_old_screen(area: Rect, palette: Palette) {
        let old = compose(&[Step::Line(prose!("goodbye"))], &[], area);
        let current = Composition::default();
        let draw = |elapsed: Duration| {
            let mut buf = Buffer::empty(area);
            draw_stage(&palette, area, &mut buf);
            draw_composition(&old, &at(0, 60_000), &palette, &mut buf);
            let mut shown = view(&current, at(0, 0));
            shown.leaving = Some(LeaveProgress {
                composition: &old,
                game: None,
                transition: Transition::Dissolve,
                elapsed,
                left_at: at(0, 60_000),
                prompt: None,
            });
            apply_effects(&shown, &palette, area, &mut buf);
            buf
        };
        let start = text_cells(&draw(Duration::ZERO)).len();
        let middle = text_cells(&draw(LEAVE / 2)).len();
        let end = text_cells(&draw(LEAVE)).len();
        assert!(start > middle && middle > end, "{start} {middle} {end}");
        assert_eq!(end, 0);
    }

    /// The flooded screen, `elapsed` into its leave by `transition`.
    fn leaving_flood(
        palette: &Palette,
        area: Rect,
        transition: Transition,
        elapsed: Duration,
    ) -> Buffer {
        leaving_composition(&flooded(palette, area), palette, area, transition, elapsed)
    }

    /// The screen that `old` leaves by `transition`, `elapsed` into the leave.
    fn leaving_composition(
        old: &Composition,
        palette: &Palette,
        area: Rect,
        transition: Transition,
        elapsed: Duration,
    ) -> Buffer {
        let current = Composition::default();
        let mut buf = Buffer::empty(area);
        draw_stage(palette, area, &mut buf);
        draw_composition(old, &at(0, 60_000), palette, &mut buf);
        let mut shown = view(&current, at(0, 0));
        shown.leaving = Some(LeaveProgress {
            composition: old,
            game: None,
            transition,
            elapsed,
            left_at: at(0, 60_000),
            prompt: None,
        });
        apply_effects(&shown, palette, area, &mut buf);
        buf
    }

    /// The top left background of the flooded screen, `elapsed` into its dissolve.
    fn leaving_background(palette: &Palette, area: Rect, elapsed: Duration) -> Color {
        leaving_flood(palette, area, Transition::Dissolve, elapsed)[(0, 0)].bg
    }

    #[rstest]
    fn leave_fades_the_flood_to_the_stage(area: Rect, palette: Palette) {
        let flood = floods(&palette);
        let Color::Rgb(..) = flood.background else {
            panic!("a truecolor palette")
        };
        assert_eq!(leaving_background(&palette, area, Duration::ZERO), flood.background);
        let Color::Rgb(r, g, b) = leaving_background(&palette, area, LEAVE / 2) else {
            panic!("a blended color")
        };
        let (Color::Rgb(fr, fg, fb), Color::Rgb(sr, sg, sb)) = (flood.background, palette.stage)
        else {
            panic!("rgb colors")
        };
        for (blend, from, to) in [(r, fr, sr), (g, fg, sg), (b, fb, sb)] {
            assert!(blend >= from.min(to) && blend <= from.max(to), "{blend} {from} {to}");
        }
        assert_ne!(Color::Rgb(r, g, b), flood.background);
        assert_ne!(Color::Rgb(r, g, b), palette.stage);
        assert_eq!(leaving_background(&palette, area, LEAVE), palette.stage);
    }

    #[rstest]
    fn scene_leave_sweeps_the_flood_to_the_stage(area: Rect, palette: Palette) {
        let flood = floods(&palette);
        let row = area.height / 2;
        let backgrounds = |elapsed| {
            let buf = leaving_flood(&palette, area, Transition::Sweep, elapsed);
            (0..area.width).map(|x| buf[(x, row)].bg).collect::<Vec<Color>>()
        };
        assert!(backgrounds(Duration::ZERO).iter().all(|&bg| bg == flood.background));

        // The stage comes in from the left, behind a soft edge.
        let middle = backgrounds(SCENE_LEAVE / 2);
        assert_eq!(middle.first(), Some(&palette.stage), "{middle:?}");
        assert_eq!(middle.last(), Some(&flood.background), "{middle:?}");
        let edge = middle.iter().filter(|&&bg| bg != palette.stage && bg != flood.background);
        assert!(edge.count() > 2, "{middle:?}");

        let buf = leaving_flood(&palette, area, Transition::Sweep, SCENE_LEAVE);
        for cell in &buf.content {
            assert_eq!((cell.fg, cell.bg), (palette.stage, palette.stage), "{cell:?}");
        }
    }

    /// A screen that started on a flood leaves to the stage, as a screen that a reveal flooded
    /// does.
    #[rstest]
    fn engulfed_screen_leaves_to_the_stage(
        area: Rect,
        palette: Palette,
        #[values(Transition::Dissolve, Transition::Sweep)] transition: Transition,
    ) {
        let engulf = Engulf {
            flood: floods(&palette),
            reveals: Reveals::Archetype,
        };
        let old = compose(&[Step::Engulf(engulf), Step::Line(prose!("NIGHT OWL"))], &[], area);
        let current = Composition::default();
        let leaving_at = |elapsed: Duration| {
            let mut buf = Buffer::empty(area);
            draw_stage(&palette, area, &mut buf);
            draw_composition(&old, &Playhead::COMPLETE, &palette, &mut buf);
            let mut shown = view(&current, at(0, 0));
            shown.leaving = Some(LeaveProgress {
                composition: &old,
                game: None,
                transition,
                elapsed,
                left_at: Playhead::COMPLETE,
                prompt: None,
            });
            apply_effects(&shown, &palette, area, &mut buf);
            buf
        };
        let flood = floods(&palette);
        assert!(leaving_at(Duration::ZERO).content.iter().all(|cell| cell.bg == flood.background));
        let buf = leaving_at(transition.exit());
        for cell in &buf.content {
            assert!(shows_only_the_stage(cell, palette.stage), "{cell:?}");
        }
    }

    /// A screen of `#`s in `palette`'s value color, as the stats before an engulf stand in for.
    fn stats_screen(palette: &Palette, area: Rect) -> Buffer {
        let mut stats = Buffer::empty(area);
        draw_stage(palette, area, &mut stats);
        for position in area.positions() {
            stats[position].set_char('#').set_fg(palette.value);
        }
        stats
    }

    /// The cells of `stats` that an engulf has flooded `elapsed` into it.
    fn engulfed(stats: &Buffer, palette: &Palette, elapsed: Duration) -> HashSet<Position> {
        let area = stats.area;
        let flood = palette.depth.quantize_flood(floods(palette));
        let mut buf = stats.clone();
        engulf(area, flood, palette.depth).process(elapsed, &mut buf, area);
        let flooded = |position: &Position| buf[*position].bg == flood.background;
        area.positions().filter(flooded).collect()
    }

    /// The flood of an engulf grows from the center of the screen. Partway through, the center
    /// is flooded, and the corners and the middles of the edges aren't. The flooded cells only
    /// grow from frame to frame.
    #[rstest]
    fn engulf_grows_from_the_center(
        #[values(Rect::new(0, 0, 80, 24), Rect::new(3, 2, 120, 40))] area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let stats = stats_screen(&palette, area);

        let partway = engulfed(&stats, &palette, FLOOD / 8);
        let (left, top) = (area.left(), area.top());
        let (right, bottom) = (area.right() - 1, area.bottom() - 1);
        let center = Position::new(left + area.width / 2, top + area.height / 2);
        assert!(partway.contains(&center), "{center:?}");
        let outside = [
            Position::new(left, top),
            Position::new(right, top),
            Position::new(left, bottom),
            Position::new(right, bottom),
            Position::new(center.x, top),
            Position::new(center.x, bottom),
            Position::new(left, center.y),
            Position::new(right, center.y),
        ];
        for position in outside {
            assert!(!partway.contains(&position), "{position:?} is flooded early");
        }

        let mut before = HashSet::new();
        for millis in (0..=FLOOD.as_millis()).step_by(10) {
            let elapsed = Duration::from_millis(u64::try_from(millis).unwrap());
            let now = engulfed(&stats, &palette, elapsed);
            assert!(before.is_subset(&now), "the flood shrank at {elapsed:?}");
            before = now;
        }
    }

    /// The flood of an engulf grows for all of [`FLOOD`]: it reaches the corners only at the end.
    #[rstest]
    fn engulf_reaches_the_corners_at_the_end(
        #[values(Rect::new(0, 0, 80, 24), Rect::new(3, 2, 120, 40))] area: Rect,
        #[values(FLOOD / 2, FLOOD * 3 / 4)] elapsed: Duration,
    ) {
        let palette = Palette::new(ColorDepth::TrueColor);
        let stats = stats_screen(&palette, area);
        let flooded = engulfed(&stats, &palette, elapsed);
        let (right, bottom) = (area.right() - 1, area.bottom() - 1);
        let corners = [
            Position::new(area.left(), area.top()),
            Position::new(right, area.top()),
            Position::new(area.left(), bottom),
            Position::new(right, bottom),
        ];
        for corner in corners {
            assert!(!flooded.contains(&corner), "{corner:?} is flooded {elapsed:?} in");
        }
        let flooded = engulfed(&stats, &palette, FLOOD);
        assert!(corners.iter().all(|corner| flooded.contains(corner)));
    }

    /// The box of an engulf keeps the screen's proportions as it grows. Once the box is half as
    /// wide as the screen, its height is within a cell of the height that the screen's ratio gives
    /// its width, allowing for the width's own rounding to whole columns.
    #[rstest]
    fn engulf_box_keeps_the_screen_proportions(
        #[values(Rect::new(0, 0, 80, 24), Rect::new(0, 0, 120, 40), Rect::new(0, 0, 200, 30))]
        area: Rect,
    ) {
        let palette = Palette::new(ColorDepth::TrueColor);
        let stats = stats_screen(&palette, area);
        let halfway = (0..=FLOOD.as_millis())
            .map(|millis| Duration::from_millis(u64::try_from(millis).unwrap()))
            .map(|elapsed| engulfed(&stats, &palette, elapsed))
            .find(|flooded| {
                let columns: HashSet<u16> = flooded.iter().map(|position| position.x).collect();
                columns.len() >= usize::from(area.width / 2)
            })
            .expect("the box grows to half the screen's width");

        let columns: HashSet<u16> = halfway.iter().map(|position| position.x).collect();
        let rows: HashSet<u16> = halfway.iter().map(|position| position.y).collect();
        assert_eq!(halfway.len(), columns.len() * rows.len(), "the flood is a rectangle");
        let count = |len: usize| f32::from(u16::try_from(len).unwrap());
        let ratio = f32::from(area.height) / f32::from(area.width);
        let off = count(columns.len()).mul_add(-ratio, count(rows.len())).abs();
        assert!(off <= 1.0 + ratio, "{} columns by {} rows in {area:?}", columns.len(), rows.len());
    }

    /// The cells outside the flood of an engulf keep their colors and their text, and the flooded
    /// cells take the flood's background.
    #[rstest]
    fn engulf_leaves_the_cells_outside_it_alone(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let flood = depth.quantize_flood(floods(&palette));
        let stats = stats_screen(&palette, area);
        let mut buf = stats.clone();
        engulf(area, flood, depth).process(FLOOD / 8, &mut buf, area);
        let flooded = engulfed(&stats, &palette, FLOOD / 8);
        assert!(!flooded.is_empty() && flooded.len() < usize::try_from(area.area()).unwrap());
        for position in area.positions().filter(|position| !flooded.contains(position)) {
            assert_eq!(buf[position], stats[position], "{position:?}");
        }
    }

    /// Once an engulf has finished, only the flood is left, in the colors of the palette.
    #[rstest]
    fn engulf_ends_on_the_bare_flood(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let flood = depth.quantize_flood(floods(&palette));
        let mut buf = Buffer::empty(area);
        draw_stage(&palette, area, &mut buf);
        for position in area.positions() {
            buf[position].set_char('#').set_fg(palette.emphasis);
        }
        engulf(area, flood, depth).process(FLOOD, &mut buf, area);
        for cell in &buf.content {
            assert_eq!((cell.fg, cell.bg), (flood.background, flood.background), "{cell:?}");
        }
    }

    #[rstest]
    fn leave_fade_stays_in_the_palette_on_256_colors(
        area: Rect,
        #[values(Transition::Dissolve, Transition::Sweep)] transition: Transition,
    ) {
        let palette = Palette::new(ColorDepth::Ansi256);
        let buf = leaving_flood(&palette, area, transition, transition.exit() / 2);
        for cell in &buf.content {
            let indexed = |color| matches!(color, Color::Indexed(_));
            assert!(indexed(cell.fg) && indexed(cell.bg), "{cell:?}");
        }
    }

    /// A scene's flood is in full color, and stays in the palette on a terminal with 256 colors,
    /// on the screen and under the shine of the prompt.
    #[rstest]
    fn full_color_flood_stays_in_the_palette_on_256_colors(
        area: Rect,
        #[values(0, 700)] shine_millis: u64,
    ) {
        let palette = Palette::new(ColorDepth::Ansi256);
        let steps = [
            Step::Reveal {
                lead: None,
                prose: prose!("*loud*"),
                flood: Some(Floods::full_color().prompt_engineer),
            },
            Step::WaitForKey,
        ];
        let composition = compose(&steps, &[], area);
        let mut buf = Buffer::empty(area);
        draw_stage(&palette, area, &mut buf);
        draw_composition(&composition, &at(1, 0), &palette, &mut buf);
        draw_prompt(&faded_in(0), area, &palette, &mut buf);
        let mut shown = view(&composition, at(1, 0));
        shown.prompt = Some(faded_in(shine_millis));
        apply_effects(&shown, &palette, area, &mut buf);
        for cell in &buf.content {
            let indexed = |color| matches!(color, Color::Indexed(_));
            assert!(indexed(cell.fg) && indexed(cell.bg), "{cell:?}");
        }
    }

    #[rstest]
    fn shine_stays_readable_on_a_flood(area: Rect, palette: Palette) {
        let flood = floods(&palette);
        let steps = [
            Step::Reveal {
                lead: None,
                prose: prose!("*loud*"),
                flood: Some(flood),
            },
            Step::WaitForKey,
        ];
        let composition = compose(&steps, &[], area);
        let prompt_row = area.height - 1;
        let mut bold_cells = 0;
        let sweep = u64::try_from(SHINE_SWEEP.as_millis()).unwrap();
        for millis in (0..sweep).step_by(100) {
            let mut buf = Buffer::empty(area);
            draw_stage(&palette, area, &mut buf);
            draw_prompt(&faded_in(0), area, &palette, &mut buf);
            let mut shown = view(&composition, at(1, 0));
            shown.prompt = Some(faded_in(millis));
            apply_effects(&shown, &palette, area, &mut buf);
            for x in 0..area.width {
                let cell = &buf[(x, prompt_row)];
                assert_eq!(cell.bg, flood.background);
                if cell.symbol() != " " {
                    assert_eq!(cell.fg, flood.foreground, "{x}");
                    bold_cells += usize::from(cell.modifier.contains(Modifier::BOLD));
                }
            }
        }
        assert!(bold_cells > 0);
    }

    /// The block letters of WRAPPED land more slowly than a reveal.
    #[rstest]
    fn wrapped_lands_over_art_land(area: Rect, palette: Palette) {
        let composition = compose(&[Step::Art(Art::Heading)], &[], area);
        let land = composition
            .effects
            .iter()
            .find(|effect| matches!(effect.kind, EffectKind::Land(_)))
            .expect("WRAPPED lands");
        assert_eq!(land.kind, EffectKind::Land(ART_LAND));
        let marks_at = |after: Duration| {
            let millis = u64::try_from((land.at + after).as_millis()).unwrap();
            text_cells(&frame(&composition, at(0, millis), &palette, area)).len()
        };
        let complete = marks_at(Duration::from_mins(10));
        assert!(marks_at(LAND) < complete, "WRAPPED is still landing after LAND");
        assert_eq!(marks_at(ART_LAND), complete);
    }

    #[rstest]
    fn single_effects_finish_when_given_enough_time(area: Rect, palette: Palette) {
        let mut buf = Buffer::empty(area);
        let mut effects = [
            land(area, LAND),
            leave(area, &palette),
            flood(area, floods(&palette)),
            engulf(area, floods(&palette), palette.depth),
        ];
        for effect in &mut effects {
            effect.process(Duration::from_secs(3600), &mut buf, area);
            assert!(effect.done(), "{}", effect.name());
        }
    }

    /// The colors of the non-blank cells of row `y` of `area`, from left to right.
    fn text_colors(buf: &Buffer, area: Rect, y: u16) -> Vec<Color> {
        (area.left()..area.right())
            .filter(|&x| buf[(x, y)].symbol() != " ")
            .map(|x| buf[(x, y)].fg)
            .collect()
    }

    #[rstest]
    fn heading_runs_through_a_gradient(
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
        #[values(Rect::new(0, 0, 120, 40), Rect::new(0, 0, 80, 24))] area: Rect,
    ) {
        let palette = Palette::new(depth);
        let composition = compose(&[Step::Art(Art::Heading)], &[], area);
        let heading = composition.effects[0].area;
        let buf = frame(&composition, at(0, 60_000), &palette, area);
        let colors = text_colors(&buf, heading, heading.y);
        assert!(colors.len() > 2, "{colors:?}");
        assert_ne!(colors.first(), colors.last());
        let indexed = colors.iter().all(|color| matches!(color, Color::Indexed(_)));
        assert_eq!(indexed, depth == ColorDepth::Ansi256, "{colors:?}");
        assert_eq!(buf, frame(&composition, at(0, 60_000), &palette, area));
    }

    /// On 256 colors, the heading and its shimmer move along hand-picked colors.
    #[rstest]
    fn heading_gradient_256_uses_only_its_stops(
        #[values(Rect::new(0, 0, 120, 40), Rect::new(0, 0, 80, 24))] area: Rect,
    ) {
        let palette = Palette::new(ColorDepth::Ansi256);
        let composition = compose(&[Step::Art(Art::Heading)], &[], area);
        let heading = composition.effects[0].area;
        let mut seen = BTreeSet::new();
        let end = u64::try_from((ART_LAND + SHIMMER_PERIOD).as_millis()).unwrap();
        for millis in (0..=end).step_by(50) {
            let buf = frame(&composition, at(0, millis), &palette, area);
            for y in heading.top()..heading.bottom() {
                for color in text_colors(&buf, heading, y) {
                    let Color::Indexed(index) = color else {
                        panic!("{color:?} at {millis} ms");
                    };
                    assert!(HEADING_256.contains(&index), "{index} at {millis} ms");
                    seen.insert(index);
                }
            }
        }
        // The shimmer reaches every stop.
        assert_eq!(seen, HEADING_256.into_iter().collect(), "{seen:?}");

        // At the start of a period, the heading runs from pink to mint, like the RGB heading.
        let period = u64::try_from(SHIMMER_PERIOD.as_millis()).unwrap();
        let rest = frame(&composition, at(0, period), &palette, area);
        let left = rest[(heading.left(), heading.top())].fg;
        let right = rest[(heading.right() - 1, heading.top() + 1)].fg;
        assert_eq!([left, right], [Color::Indexed(205), Color::Indexed(86)]);
    }

    #[rstest]
    fn heading_shimmers_over_time(palette: Palette) {
        let area = Rect::new(0, 0, 120, 40);
        let composition = compose(&[Step::Art(Art::Heading)], &[], area);
        let heading = composition.effects[0].area;
        let colors_at = |millis| {
            let buf = frame(&composition, at(0, millis), &palette, area);
            text_colors(&buf, heading, heading.y)
        };
        let landed = u64::try_from(ART_LAND.as_millis()).unwrap();
        let period = u64::try_from(SHIMMER_PERIOD.as_millis()).unwrap();
        assert_ne!(colors_at(landed), colors_at(landed + period / 3));
        assert_eq!(colors_at(landed), colors_at(landed + period));
    }

    /// A later segment shows the shimmer of an earlier segment still, as it shows every effect of
    /// an earlier segment finished.
    #[rstest]
    fn shimmer_of_an_earlier_segment_stays_still(palette: Palette) {
        let area = Rect::new(0, 0, 120, 40);
        let steps = [Step::Art(Art::Heading), Step::WaitForKey, Step::Line(prose!("after"))];
        let composition = compose(&steps, &[], area);
        let heading = composition.effects[0].area;
        let colors_at = |millis| {
            let buf = frame(&composition, at(1, millis), &palette, area);
            text_colors(&buf, heading, heading.y)
        };
        let period = u64::try_from(SHIMMER_PERIOD.as_millis()).unwrap();
        assert_eq!(colors_at(0), colors_at(period / 3));
    }

    #[rstest]
    fn leaving_heading_keeps_its_gradient(palette: Palette) {
        let area = Rect::new(0, 0, 120, 40);
        let old = compose(&[Step::Art(Art::Heading)], &[], area);
        let heading = old.effects[0].area;
        let current = Composition::default();
        let mut buf = Buffer::empty(area);
        draw_stage(&palette, area, &mut buf);
        draw_composition(&old, &Playhead::COMPLETE, &palette, &mut buf);
        let mut shown = view(&current, at(0, 0));
        shown.leaving = Some(LeaveProgress {
            composition: &old,
            game: None,
            transition: Transition::Dissolve,
            elapsed: Duration::ZERO,
            left_at: Playhead::COMPLETE,
            prompt: None,
        });
        apply_effects(&shown, &palette, area, &mut buf);
        let colors = text_colors(&buf, heading, heading.y);
        assert_ne!(colors.first(), colors.last(), "{colors:?}");
    }

    /// The heading keeps shimmering on the clock of its screen as the screen sweeps out.
    #[rstest]
    fn heading_shimmers_while_leaving(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let old = compose(&[Step::Art(Art::Heading), Step::Line(prose!("2026"))], &[], area);
        let heading = old
            .effects
            .iter()
            .find(|effect| effect.kind == EffectKind::Shimmer)
            .expect("the heading shimmers")
            .area;
        // The right end of the heading, which the sweep reaches last.
        let right_end = Rect {
            x: heading.right() - 12,
            width: 12,
            ..heading
        };
        let colors =
            |buf: &Buffer, rect: Rect| rect.positions().map(|p| buf[p].fg).collect::<Vec<_>>();
        let left_at = at(0, 5_000);
        // The screen as it would look if it had kept playing, `elapsed` after `left_at`.
        let kept_playing = |elapsed: Duration| {
            let playhead = Playhead {
                segment: left_at.segment,
                elapsed: left_at.elapsed + elapsed,
            };
            frame(&old, playhead, &palette, area)
        };
        let leaving = |elapsed: Duration| {
            let current = Composition::default();
            let mut buf = Buffer::empty(area);
            draw_stage(&palette, area, &mut buf);
            draw_composition(&old, &Playhead::COMPLETE, &palette, &mut buf);
            let mut shown = view(&current, at(0, 0));
            shown.leaving = Some(LeaveProgress {
                composition: &old,
                game: None,
                transition: Transition::Sweep,
                elapsed,
                left_at,
                prompt: None,
            });
            apply_effects(&shown, &palette, area, &mut buf);
            buf
        };

        // The first frame of the leave continues from the last frame before it.
        assert_eq!(
            colors(&leaving(Duration::ZERO), heading),
            colors(&kept_playing(Duration::ZERO), heading)
        );
        // Where the sweep hasn't reached yet, the shimmer keeps its phase and keeps moving.
        let (early, later) = (Duration::from_millis(100), Duration::from_millis(300));
        for elapsed in [early, later] {
            let expected = colors(&kept_playing(elapsed), right_end);
            assert_eq!(colors(&leaving(elapsed), right_end), expected, "{elapsed:?}");
        }
        assert_ne!(colors(&leaving(early), right_end), colors(&leaving(later), right_end));
    }

    #[rstest]
    fn shimmer_travels_and_loops(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let heading = Rect::new(10, 2, 40, 1);
        let row_at = |elapsed: Duration| {
            let mut buf = Buffer::empty(area);
            for x in heading.x..heading.right() {
                buf[(x, heading.y)].set_char('W').set_fg(palette.emphasis);
            }
            let mut effect = shimmer(heading, palette.heading);
            effect.process(looped(elapsed, SHIMMER_PERIOD), &mut buf, area);
            heading.positions().map(|p| buf[p].fg).collect::<Vec<Color>>()
        };
        let a = row_at(Duration::from_millis(400));
        assert_ne!(a, row_at(Duration::from_millis(1400)));
        assert_ne!(a.first(), a.last());
        assert_eq!(a, row_at(Duration::from_millis(400) + SHIMMER_PERIOD));
        let indexed = a.iter().all(|color| matches!(color, Color::Indexed(_)));
        assert_eq!(indexed, depth == ColorDepth::Ansi256, "{a:?}");
    }

    /// A color as the viewer tells it apart from its neighbors: its index on 256 colors, and the
    /// 10° band of hue that it falls in on truecolor.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Shade {
        Indexed(u8),
        Hue(u16),
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a hue is from 0° to 360°"
    )]
    fn shade(color: Color) -> Shade {
        match color {
            Color::Indexed(index) => Shade::Indexed(index),
            Color::Rgb(..) => Shade::Hue((color_to_hsl(&color).0 / 10.0) as u16),
            other => panic!("{other:?} isn't a color of the shimmer"),
        }
    }

    /// The colors of a row as wide as the heading, `elapsed` into its shimmer.
    struct Frame {
        elapsed: Duration,
        colors: Vec<Color>,
    }

    impl Frame {
        fn shades(&self) -> Vec<Shade> {
            self.colors.iter().map(|&color| shade(color)).collect()
        }
    }

    /// The row as the shimmer colors it at `depth`, `elapsed` after the shimmer started.
    fn shimmered(depth: ColorDepth, elapsed: Duration) -> Frame {
        let row = Rect::new(0, 0, HEADING.width, 1);
        let mut buf = Buffer::empty(row);
        for position in row.positions() {
            buf[position].set_char('█');
        }
        let mut effect = shimmer(row, Palette::new(depth).heading);
        effect.process(looped(elapsed, SHIMMER_PERIOD), &mut buf, row);
        Frame {
            elapsed,
            colors: row.positions().map(|position| buf[position].fg).collect(),
        }
    }

    /// The frames of the row as the shimmer colors it at `depth`, [`FRAME_FAST`] apart, from the
    /// start of the shimmer through `periods` periods of it and into the next period.
    fn frames(depth: ColorDepth, periods: u32) -> Vec<Frame> {
        let span = SHIMMER_PERIOD * periods;
        let count = span.as_nanos().div_ceil(FRAME_FAST.as_nanos());
        (0..=u32::try_from(count).unwrap())
            .map(|frame| shimmered(depth, FRAME_FAST * frame))
            .collect()
    }

    /// Checks that every color moves right by a cell or stays from `before` to `after`: every
    /// cell keeps its color or takes the color of the cell on its left. A new color enters the
    /// first cell only once the first cell's color has moved on to the second cell.
    fn assert_colors_move_right(before: &Frame, after: &Frame) {
        let (old, new) = (before.shades(), after.shades());
        let frames = format!("{:?} → {:?}\n{old:?}\n{new:?}", before.elapsed, after.elapsed);
        for x in 1..new.len() {
            assert!(new[x] == old[x] || new[x] == old[x - 1], "column {x}, {frames}");
        }
        assert!(new[0] == old[0] || old[0] == old[1], "column 0, {frames}");
    }

    /// Every color of the heading moves right by a cell or stays from one frame to the next, so no
    /// color appears and then retreats.
    #[rstest]
    fn heading_colors_never_retreat(
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        for pair in frames(depth, 1).windows(2) {
            assert_colors_move_right(&pair[0], &pair[1]);
        }
    }

    /// On 256 colors, every cell of the heading changes color at a steady pace: the frames
    /// between two changes of a cell vary by at most one.
    #[rstest]
    fn heading_changes_colors_at_a_steady_pace() {
        let frames = frames(ColorDepth::Ansi256, 2);
        let mut gaps = Vec::new();
        for x in 0..usize::from(HEADING.width) {
            let changes = frames.windows(2).enumerate();
            let changes: Vec<usize> = changes
                .filter(|(_, pair)| pair[0].colors[x] != pair[1].colors[x])
                .map(|(frame, _)| frame)
                .collect();
            gaps.extend(changes.windows(2).map(|pair| pair[1] - pair[0]));
        }
        let (fewest, most) = (gaps.iter().min().unwrap(), gaps.iter().max().unwrap());
        assert!(most - fewest <= 1, "from {fewest} to {most} frames between changes");
    }

    /// Whether `cell` shows nothing but the stage: a blank on the stage, or a glyph in the stage's
    /// color.
    fn shows_only_the_stage(cell: &Cell, stage: Color) -> bool {
        let blank = cell.symbol() == " " && !cell.modifier.contains(Modifier::REVERSED);
        cell.bg == stage && (blank || cell.fg == stage)
    }

    /// The logotype draws backgrounds of its own: solid cells, antialiasing tints and a shadow.
    /// Both leaves take every one of its cells to the stage.
    #[rstest]
    fn logotype_leaves_nothing_behind(
        area: Rect,
        #[values(Transition::Sweep, Transition::Dissolve)] transition: Transition,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let old = compose(&[Step::Art(Art::Logo(LogoForm::Text))], &[], area);
        let logotype = old.logotype.expect("the screen shows the logotype").rect;
        let current = Composition::default();
        let mut buf = Buffer::empty(area);
        draw_stage(&palette, area, &mut buf);
        draw_composition(&old, &Playhead::COMPLETE, &palette, &mut buf);
        let colored = logotype.positions().filter(|&p| buf[p].bg != palette.stage).count();
        assert!(colored > 0, "the logotype has backgrounds of its own");

        let mut shown = view(&current, at(0, 0));
        shown.leaving = Some(LeaveProgress {
            composition: &old,
            game: None,
            transition,
            elapsed: transition.exit(),
            left_at: Playhead::COMPLETE,
            prompt: None,
        });
        apply_effects(&shown, &palette, area, &mut buf);
        for position in logotype.positions() {
            let cell = &buf[position];
            assert!(shows_only_the_stage(cell, palette.stage), "{position:?} {cell:?}");
        }
    }

    /// A cell whose text is the same color as its background is invisible on a terminal whose
    /// background is translucent only if the cell shows a space.
    fn is_hidden_text(cell: &Cell) -> bool {
        cell.fg == cell.bg && cell.symbol() != " "
    }

    /// Partway through a scene's sweep, every cell that the sweep has fully taken to the stage
    /// shows a space, and the cells that the sweep hasn't reached keep their text.
    #[rstest]
    fn swept_cells_are_blanked(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let stage = depth.quantize(palette.stage);
        let before = leaving_flood(&palette, area, Transition::Sweep, Duration::ZERO);
        let text: Vec<Position> =
            area.positions().filter(|&position| before[position].symbol() != " ").collect();
        assert!(!text.is_empty());

        let mut crossed = false;
        for millis in (0..=SCENE_LEAVE.as_millis()).step_by(5) {
            let elapsed = Duration::from_millis(u64::try_from(millis).unwrap());
            let buf = leaving_flood(&palette, area, Transition::Sweep, elapsed);
            for position in area.positions() {
                let cell = &buf[position];
                if (cell.fg, cell.bg) == (stage, stage) {
                    assert_eq!(cell.symbol(), " ", "{position:?} at {elapsed:?}");
                }
                assert!(!is_hidden_text(cell), "{position:?} at {elapsed:?}: {cell:?}");
            }
            let blanked = text.iter().any(|&position| buf[position].symbol() == " ");
            let kept =
                text.iter().any(|&position| buf[position].symbol() == before[position].symbol());
            crossed |= blanked && kept;
        }
        assert!(crossed, "a frame of the sweep shows both swept and unswept text");
    }

    /// The text colors, with the backgrounds that they appear on.
    fn text_on_backgrounds(palette: &Palette) -> Vec<(Color, Color)> {
        let on_stage = [
            palette.text,
            palette.muted,
            palette.emphasis,
            palette.value,
            palette.code,
            palette.dim_code,
        ];
        let Floods {
            prompt_engineer,
            symbiosis,
            artisan,
            agentmogged,
            training_data,
            human_llm,
            out_of_time,
            sleep,
            manners,
            age,
        } = palette.floods;
        let floods = [
            prompt_engineer,
            symbiosis,
            artisan,
            agentmogged,
            training_data,
            human_llm,
            out_of_time,
            sleep,
            manners,
            age,
        ];
        on_stage
            .into_iter()
            .map(|fg| (fg, palette.stage))
            .chain(floods.into_iter().map(|flood| (flood.foreground, flood.background)))
            .collect()
    }

    /// At 256 colors, a sweep blanks the text that has its background's color, in every frame, for
    /// every color of text that a screen shows. The narrow case is a soft edge that takes a
    /// cell's text and background to the same palette color before the sweep has fully reached
    /// the cell.
    #[rstest]
    fn swept_cells_are_blanked_in_every_frame(
        #[values(60, 120)] width: u16,
        #[values(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15)] pair: usize,
    ) {
        let area = Rect::new(0, 0, width, 1);
        let palette = Palette::new(ColorDepth::Ansi256);
        let (fg, bg) = text_on_backgrounds(&palette)[pair];
        let mut screen = Buffer::empty(area);
        for position in area.positions() {
            screen[position].set_char('#').set_fg(fg).set_bg(bg);
        }
        for micros in (0..=SCENE_LEAVE.as_micros()).step_by(200) {
            let elapsed = Duration::from_micros(u64::try_from(micros).unwrap());
            let mut buf = screen.clone();
            scene_leave(area, &palette).process(elapsed, &mut buf, area);
            for position in area.positions() {
                assert!(!is_hidden_text(&buf[position]), "{position:?} at {elapsed:?}");
            }
        }
    }

    /// An engulf blanks the text that has the color of the flood behind it.
    #[rstest]
    fn engulfed_text_is_blanked(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let stats = stats_screen(&palette, area);
        let flood = depth.quantize_flood(floods(&palette));
        for millis in (0..=FLOOD.as_millis()).step_by(50) {
            let mut buf = stats.clone();
            let elapsed = Duration::from_millis(u64::try_from(millis).unwrap());
            engulf(area, flood, depth).process(elapsed, &mut buf, area);
            for position in area.positions() {
                assert!(!is_hidden_text(&buf[position]), "{position:?} at {elapsed:?}");
            }
        }
    }

    /// A prompt that has just started to fade in blanks the text that has the stage's color.
    #[rstest]
    fn unfaded_text_is_blanked(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let composition = compose(&[Step::Line(prose!("hi"))], &[], area);
        for millis in [0, 20, 60] {
            let mut buf = Buffer::empty(area);
            draw_stage(&palette, area, &mut buf);
            draw_prompt(&faded_in(0), area, &palette, &mut buf);
            let mut shown = view(&composition, at(0, 0));
            let mut prompt = faded_in(0);
            prompt.shown = Duration::from_millis(millis);
            shown.prompt = Some(prompt);
            apply_effects(&shown, &palette, area, &mut buf);
            for position in area.positions() {
                assert!(!is_hidden_text(&buf[position]), "{position:?} at {millis} ms");
            }
        }
    }

    /// The slow finale dissolves the text of the last screen gradually and takes the background to
    /// the stage, leaving blank cells at every color depth.
    #[rstest]
    fn finale_dissolves_the_screen_slowly(
        area: Rect,
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let text = |elapsed| {
            let buf = leaving_flood(&palette, area, Transition::Finale, elapsed);
            let shown = buf.content.iter().filter(|cell| cell.symbol() != " ").count();
            for cell in &buf.content {
                assert!(cell.fg != cell.bg || cell.symbol() == " ", "{cell:?}");
            }
            (shown, buf)
        };
        let (all, _) = text(Duration::ZERO);
        let (partly, _) = text(FINALE_LEAVE / 2);
        let (none, gone) = text(FINALE_LEAVE);
        assert!(all > 0 && partly > 0 && partly < all, "{all} {partly}");
        assert_eq!(none, 0);
        assert!(gone.content.iter().all(|cell| cell.bg == palette.depth.quantize(palette.stage)));
        assert!(FINALE_LEAVE > LEAVE * 2, "the finale is slower than a dissolve");
    }
}
