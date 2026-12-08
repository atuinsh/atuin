//! Placing a screen's steps one below another, and timing them.

use std::ops::ControlFlow;
use std::slice;
use std::time::Duration;

use ratatui::layout::Rect;

use super::clock::Clock;
use super::columns::{Lists, Placed};
use super::composition::{
    Appearance, Blocker, Composition, EffectKind, RevealPrompt, Segment, TimedCell, TimedEffect,
    TimedFrame, TimedLogo, TimedPaintedArt, TypingRun,
};
use super::layout::{
    Align, BOX_BORDER, Band, QUOTE_BAR, QUOTE_INDENT, TextStyle, art_fits, box_inner,
    logo_image_size, quote_inner,
};
use super::measure::tallest;
use super::text::{Glyph, Text, one_line_width};
use crate::command::client::wrapped::content::heading_art::{BlockArt, HEADING};
use crate::command::client::wrapped::content::logotype::LOGOTYPE;
use crate::command::client::wrapped::player::prose::{Prose, Role};
use crate::command::client::wrapped::player::script::{
    Art, Choice, ChoiceOption, Columns, Cue, Engulf, Flood, ImageShape, LogoForm, Quotation, Step,
    Ticker, Wrap,
};
use crate::command::client::wrapped::player::ticker::{TimedTicker, ticker_lines, ticker_size};
use crate::command::client::wrapped::player::timing::{
    ART_LAND, BEAT_SHORT, FLOOD, FRAME_DRAW, LAND, OPTION_GAP, OPTION_PADDING,
};

/// The rows that the reveal prompt takes up: a blank row, and the prompt's own row.
const REVEAL_PROMPT_ROWS: u16 = 2;

/// Places steps one below another and times them, and then centers them on the screen.
///
/// Until [`Composer::finish`] centers the steps, rows count from the top of the steps.
pub struct Composer {
    area: Rect,
    column: Band,
    /// The row that the next step starts on.
    row: u16,
    /// The rows that the screen keeps below the placed steps for the steps that aren't placed.
    /// Those are the options that the viewer didn't pick, and everything after an unanswered
    /// choice.
    reserved: u16,
    segment: usize,
    /// Whether anything has been placed in the current segment.
    placed_in_segment: bool,
    clock: Clock,
    composition: Composition,
}

impl Composer {
    /// Makes a composer for a screen that covers `area`, whose typing jitter comes from `seed`.
    pub fn new(area: Rect, seed: u64) -> Self {
        Self {
            area,
            column: Band::column(area),
            row: 0,
            reserved: 0,
            segment: 0,
            placed_in_segment: false,
            clock: Clock::new(seed),
            composition: Composition::default(),
        }
    }

    /// Places the steps, and breaks if an unanswered choice ends the screen.
    pub fn steps(
        &mut self,
        steps: &[Step],
        answers: &mut slice::Iter<'_, usize>,
    ) -> ControlFlow<()> {
        for (index, step) in steps.iter().enumerate() {
            if self.step(step, answers).is_break() {
                // The steps after an unanswered choice appear once the choice is answered.
                self.reserve(tallest(&steps[index + 1..], self.area));
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    }

    /// Places the prompt that names what `engulf` reveals, one blank row below everything on the
    /// screen.
    ///
    /// If a choice is waiting for an answer, the screen reserves the prompt's rows below the
    /// choice's answers instead, because the prompt shows only once the screen has ended.
    pub fn reveal_prompt(&mut self, engulf: Engulf, flow: ControlFlow<()>) {
        if flow.is_break() {
            self.reserve(REVEAL_PROMPT_ROWS);
            return;
        }
        let text = engulf.reveals.prompt();
        let width = one_line_width(text).min(self.column.width);
        let row = self.row.saturating_add(REVEAL_PROMPT_ROWS - 1);
        self.composition.reveal_prompt = Some(RevealPrompt {
            text,
            rect: Rect::new(self.column.align(width, Align::Center), row, width, 1),
            flood: engulf.flood,
        });
        self.row = self.row.saturating_add(REVEAL_PROMPT_ROWS);
    }

    /// Ends the last segment, centers the steps vertically on the screen, and returns the
    /// composition.
    pub fn finish(mut self, flow: ControlFlow<()>) -> Composition {
        if flow.is_continue() {
            self.end_screen();
        }
        let height = self.row.saturating_add(self.reserved);
        let top = self.area.y.saturating_add(self.area.height.saturating_sub(height) / 2);
        self.move_down(top);
        self.composition
    }

    fn step(&mut self, step: &Step, answers: &mut slice::Iter<'_, usize>) -> ControlFlow<()> {
        let placed = self.composition.cells.len();
        let flow = self.place_step(step, answers);
        // Art is shown, regardless of how a step places it, so that the typing cursor never
        // stands beside art.
        if let Step::Art(_) = step {
            for cell in &mut self.composition.cells[placed..] {
                cell.appearance = Appearance::Shown;
            }
        }
        flow
    }

    fn place_step(&mut self, step: &Step, answers: &mut slice::Iter<'_, usize>) -> ControlFlow<()> {
        match step {
            Step::Line(prose) => self.text(prose, TextStyle::Body),
            Step::Heading(prose) => self.text(&prose.to_uppercase(), TextStyle::Heading),
            Step::Subtitle(prose) => self.text(prose, TextStyle::Subtitle),
            Step::Boxed { prose, wrap } => self.boxed(prose, *wrap),
            Step::Blank => self.row = self.row.saturating_add(1),
            Step::Pause(pause) => self.clock.wait(*pause),
            Step::Reveal { lead, prose, flood } => self.reveal(lead.as_ref(), prose, *flood),
            Step::Columns(columns) => self.columns(columns),
            Step::Quote(quotation) => self.quote(quotation),
            Step::NewScreen => {}
            Step::Engulf(engulf) => self.engulfed(engulf.flood),
            Step::WaitForKey => self.end_segment(Blocker::Key),
            Step::Choice(choice) => return self.choice(choice, answers),
            Step::Art(Art::Heading) => self.heading(),
            Step::Art(Art::Logo(LogoForm::Image(shape))) => self.logo_image(*shape),
            Step::Art(Art::Logo(LogoForm::Text)) => self.logotype(),
            Step::Game(_) => self.end_segment(Blocker::Game),
            Step::Ticker(ticker) => self.ticker(ticker),
        }
        ControlFlow::Continue(())
    }

    fn text(&mut self, prose: &Prose, style: TextStyle) {
        let mut text = Text::from_prose(prose);
        self.clock.type_out(&mut text);
        self.place_lines(&text, self.column, Align::Center, style);
    }

    /// Frames the text, whose lines start at the left of the box.
    fn boxed(&mut self, prose: &Prose, wrap: Wrap) {
        let mut text = Text::from_prose(prose);
        let inner = box_inner(self.column.width);
        let text_width =
            text.wrapped_lines(wrap, inner, 0).map(|line| line.width).max().unwrap_or(0);
        let width = text_width.saturating_add(2 * BOX_BORDER);
        let height = text.wrapped_rows(wrap, inner, 0).saturating_add(2);
        let frame = Rect::new(self.column.align(width, Align::Center), self.row, width, height);
        self.push_frame(frame);
        self.clock.wait(FRAME_DRAW);
        self.clock.type_out(&mut text);
        let band = Band {
            x: frame.x.saturating_add(BOX_BORDER),
            width: inner,
        };
        self.row = self.row.saturating_add(1);
        self.place_wrapped_lines(&text, wrap, band, Align::Start, TextStyle::Body);
        self.row = self.row.saturating_add(1);
    }

    /// Types the quotation's words with a bar beside each of their rows, and then the attribution
    /// under the words. The bar, the words and the attribution are centered together.
    fn quote(&mut self, quotation: &Quotation) {
        let mut words = Text::from_prose(&quotation.words);
        let mut attribution = Text::from_prose(&quotation.attribution);
        self.clock.type_out(&mut words);
        self.clock.type_out(&mut attribution);
        let inner = quote_inner(self.column.width);
        let spacing = TextStyle::Quote.spacing();
        let widest = words
            .lines(inner, spacing)
            .chain(attribution.lines(inner, TextStyle::Body.spacing()))
            .map(|line| line.width)
            .max()
            .unwrap_or(0);
        let bar_x = self.column.align(widest.saturating_add(QUOTE_INDENT), Align::Center);
        let band = Band {
            x: bar_x.saturating_add(QUOTE_INDENT),
            width: inner,
        };
        let top = self.row;
        let mut rows: u16 = 0;
        for line in words.lines(inner, spacing) {
            let y = top.saturating_add(rows);
            if let Some(first) = line.glyphs.first() {
                self.place_bar(bar_x, y, Role::Accent(quotation.accent), first.at);
            }
            self.place_glyphs(line.glyphs, band.x, y, TextStyle::Quote);
            rows = rows.saturating_add(1);
        }
        // Words without any lines still take up their row.
        self.row = top.saturating_add(rows.max(1));
        self.place_lines(&attribution, band, Align::Start, TextStyle::Body);
    }

    /// Places the bar beside a row of a quotation, which appears at once at `at`.
    fn place_bar(&mut self, x: u16, y: u16, role: Role, at: Duration) {
        if x < self.area.x || x >= self.area.right() {
            return;
        }
        self.composition.cells.push(TimedCell {
            x,
            y,
            symbol: QUOTE_BAR.to_owned(),
            role,
            appearance: Appearance::Shown,
            segment: self.segment,
            at,
        });
        self.placed_in_segment = true;
    }

    /// Types the lead, if there is one, and then shows the prose at once on the lead's line and
    /// lands it.
    fn reveal(&mut self, lead: Option<&Prose>, prose: &Prose, flood: Option<Flood>) {
        let mut text = lead.map(Text::from_prose).unwrap_or_default();
        self.clock.type_out(&mut text);
        let mut shown = Text::from_prose(prose);
        let at = self.clock.show(&mut shown);
        text.append(shown);
        if let Some(flood) = flood {
            self.push_effect(EffectKind::Flood(flood), self.area, at);
        }
        let top = self.row;
        self.place_lines(&text, self.column, Align::Center, TextStyle::Body);
        self.land_shown(&text, top, at);
        // The clock waits for the effects to finish, so a segment that ends here shows them
        // finished.
        self.clock.wait(if flood.is_some() {
            LAND.max(FLOOD)
        } else {
            LAND
        });
    }

    /// Lands the glyphs of `text` that the clock showed at once, which `place_lines` placed from
    /// the row `top` down.
    ///
    /// On each line, the land starts at the first shown glyph, so the typed glyphs before the
    /// shown glyphs stay as they are.
    fn land_shown(&mut self, text: &Text<'_>, top: u16, at: Duration) {
        let spacing = TextStyle::Body.spacing();
        for (y, line) in (top..).zip(text.lines(self.column.width, spacing)) {
            let typed =
                line.glyphs.iter().take_while(|glyph| glyph.appearance == Appearance::Typed);
            let lead = typed.map(|glyph| glyph.advance(spacing)).fold(0, u16::saturating_add);
            let width = line.width.saturating_sub(lead);
            if width > 0 {
                let x = self.column.align(line.width, Align::Center).saturating_add(lead);
                self.push_effect(EffectKind::Land(LAND), Rect::new(x, y, width, 1), at);
            }
        }
    }

    /// Shows the screen on `flood` from now on, and holds the bare flood for a beat.
    fn engulfed(&mut self, flood: Flood) {
        self.push_effect(EffectKind::Flooded(flood), self.area, self.clock.now());
        self.clock.wait(BEAT_SHORT);
    }

    /// Shows the heading at once, in block letters if the screen has room for them and in spaced
    /// letters otherwise. The heading lands, and then shimmers for as long as the screen shows.
    fn heading(&mut self) {
        let at = self.clock.now();
        let rect = self.block_art(&HEADING, Role::Emphasis, TextStyle::Heading);
        self.push_effect(EffectKind::Land(ART_LAND), rect, at);
        self.push_effect(EffectKind::Shimmer, rect, at);
        self.clock.wait(ART_LAND);
    }

    /// Shows the Atuin wordmark at once and complete, in block characters if the screen has room
    /// for them and in bold letters otherwise.
    fn logotype(&mut self) {
        let size = LOGOTYPE.size();
        if !art_fits(size.width, self.area.width) {
            self.art_text(LOGOTYPE.text, Role::Brand, TextStyle::Body);
            return;
        }
        let left = self.area.x.saturating_add(self.area.width.saturating_sub(size.width) / 2);
        self.composition.logotype = Some(TimedPaintedArt {
            art: &LOGOTYPE,
            rect: Rect::new(left, self.row, size.width, size.height),
            segment: self.segment,
            at: self.clock.now(),
        });
        self.placed_in_segment = true;
        self.row = self.row.saturating_add(size.height);
    }

    /// Keeps the cells free for the logo image of `shape`, centered on the screen, which the
    /// terminal draws once the logo has appeared.
    ///
    /// A screen shows one logo image, at the last step that shows it.
    fn logo_image(&mut self, shape: ImageShape) {
        let size = logo_image_size(shape, self.area);
        let x = self.area.x.saturating_add(self.area.width.saturating_sub(size.width) / 2);
        self.composition.logo = Some(TimedLogo {
            rect: Rect::new(x, self.row, size.width, size.height),
            segment: self.segment,
            at: self.clock.now(),
        });
        self.placed_in_segment = true;
        self.row = self.row.saturating_add(size.height);
    }

    /// Shows `art` at once in `role`, centered on the screen, and returns the rect that the art
    /// covers. A screen too narrow for the block characters shows the art's text in `style`.
    fn block_art(&mut self, art: &BlockArt, role: Role, style: TextStyle) -> Rect {
        if art_fits(art.width, self.area.width) {
            let at = self.clock.now();
            return self.place_art(art, role, at);
        }
        self.art_text(art.text, role, style)
    }

    /// Shows the `text` of art at once in `role` and `style`, for a screen too narrow for the
    /// art's block characters, and returns the rect that the text covers.
    fn art_text(&mut self, text: &str, role: Role, style: TextStyle) -> Rect {
        let mut text = Text::plain(text, role);
        self.clock.show(&mut text);
        self.place_lines(&text, self.column, Align::Center, style)
    }

    /// Lays out lists side by side in their final form, and reveals their parts in the order of
    /// the cues.
    fn columns(&mut self, columns: &Columns) {
        let mut lists = Lists::new(&columns.lists, self.column, self.row);
        for cue in &columns.cues {
            match *cue {
                Cue::Pause(pause) => self.clock.wait(pause),
                Cue::Type(part) => {
                    if let Some(mut placed) = lists.take(part) {
                        self.clock.type_out(&mut placed.text);
                        self.place(&placed);
                    }
                }
                Cue::TypeRow(item) => {
                    self.type_together(lists.take_row_entries(item));
                }
                Cue::Show(part) => {
                    if let Some(mut placed) = lists.take(part) {
                        self.clock.show(&mut placed.text);
                        self.place(&placed);
                    }
                }
            }
        }
        for mut placed in lists.take_rest() {
            self.clock.show(&mut placed.text);
            self.place(&placed);
        }
        self.row = self.row.saturating_add(lists.height());
    }

    /// Types the texts side by side at an even pace, each with a cursor of its own.
    fn type_together<'t>(&mut self, row: impl Iterator<Item = Placed<'t>>) {
        let start = self.clock.now();
        let first_cell = self.composition.cells.len();
        let mut longest = 0;
        for mut placed in row {
            longest = longest.max(Clock::type_evenly(start, &mut placed.text));
            let width = placed.text.width();
            self.composition.typing_runs.push(TypingRun {
                rect: Rect::new(placed.x, placed.y, width, 1),
                segment: self.segment,
                start,
            });
            self.place(&placed);
        }
        self.clock.wait_for_typing(longest);
        // The cells stay in the order in which they appear.
        self.composition.cells[first_cell..].sort_by_key(|cell| cell.at);
    }

    /// Lays out the ticker's rows from the current row down, centered in the column, and waits
    /// for the ticker to fill up. The ticker cycles from the end of the segment.
    fn ticker(&mut self, ticker: &Ticker) {
        let size = ticker_size(ticker.entries.len(), self.column.width);
        if size.height == 0 {
            return;
        }
        let x = self.column.align(size.width, Align::Center);
        let ticker = TimedTicker {
            rect: Rect::new(x, self.row, size.width, size.height),
            lines: ticker_lines(&ticker.entries, size.width).collect(),
            segment: self.segment,
            at: self.clock.now(),
            // `end_segment` sets this once the segment's length is known.
            cycles_from: Duration::MAX,
        };
        self.clock.wait(ticker.fill_time());
        self.composition.tickers.push(ticker);
        self.placed_in_segment = true;
        self.row = self.row.saturating_add(size.height);
    }

    /// Shows the option labels on one row, ends the segment, and goes on with the steps of the
    /// option that the viewer picked, if the viewer picked one.
    fn choice(&mut self, choice: &Choice, answers: &mut slice::Iter<'_, usize>) -> ControlFlow<()> {
        debug_assert!(!choice.options.is_empty(), "a choice without options can't be answered");
        let answer = answers.next().copied().filter(|&answer| answer < choice.options.len());
        let options = self.option_row(&choice.options, answer);
        self.end_segment(Blocker::Choice {
            options,
            start: choice.start(),
        });

        let area = self.area;
        let tallest_other = (0..)
            .zip(&choice.options)
            .filter(|&(index, _)| Some(index) != answer)
            .map(|(_, option)| tallest(&option.then, area))
            .max()
            .unwrap_or(0);
        let Some(answer) = answer else {
            self.reserve(tallest_other);
            return ControlFlow::Break(());
        };

        let start_row = self.row;
        let start_reserved = self.reserved;
        let flow = self.steps(&choice.options[answer].then, answers);
        // The picked option's steps take up their rows already, so the screen reserves only the
        // rows by which another option is taller.
        let picked = self
            .row
            .saturating_sub(start_row)
            .saturating_add(self.reserved.saturating_sub(start_reserved));
        self.reserve(tallest_other.saturating_sub(picked));
        flow
    }

    /// Places the option labels side by side on the current row, and returns the rect of each
    /// option.
    ///
    /// Once there's an answer, the answer's label is emphasized and the other labels are muted.
    fn option_row(&mut self, options: &[ChoiceOption], answer: Option<usize>) -> Vec<Rect> {
        let count = u16::try_from(options.len()).unwrap_or(u16::MAX);
        let gaps = OPTION_GAP.saturating_mul(count.saturating_sub(1));
        let padding = 2 * OPTION_PADDING;
        let natural = options
            .iter()
            .map(|option| one_line_width(&option.label).saturating_add(padding))
            .fold(gaps, u16::saturating_add);
        // Labels that don't fit side by side are cut to equal shares of the column.
        let limit = if natural <= self.column.width {
            u16::MAX
        } else {
            (self.column.width.saturating_sub(gaps) / count.max(1)).saturating_sub(padding)
        };

        let mut labels: Vec<Text<'_>> = options
            .iter()
            .enumerate()
            .map(|(index, option)| {
                let role = match answer {
                    None => Role::Plain,
                    Some(answer) if answer == index => Role::Emphasis,
                    Some(_) => Role::Muted,
                };
                let mut label = Text::plain(&option.label, role);
                label.fit_on_one_line(limit);
                label
            })
            .collect();
        let total = labels
            .iter()
            .map(|label| label.width().saturating_add(padding))
            .fold(gaps, u16::saturating_add);

        let row = self.row;
        let mut x = self.column.align(total, Align::Center);
        let mut rects = Vec::with_capacity(labels.len());
        for label in &mut labels {
            self.clock.show(label);
            let label_x = x.saturating_add(OPTION_PADDING);
            self.place_glyphs(&label.glyphs, label_x, row, TextStyle::Body);
            let rect = Rect::new(x, row, label.width().saturating_add(padding), 1);
            rects.push(rect);
            x = rect.right().saturating_add(OPTION_GAP);
        }
        self.row = row.saturating_add(1);
        rects
    }

    fn reserve(&mut self, rows: u16) {
        self.reserved = self.reserved.saturating_add(rows);
    }

    fn end_segment(&mut self, blocker: Blocker) {
        let duration = self.clock.now();
        for ticker in &mut self.composition.tickers {
            if ticker.segment == self.segment {
                ticker.cycles_from = duration;
            }
        }
        self.composition.segments.push(Segment { duration, blocker });
        self.segment += 1;
        self.placed_in_segment = false;
        self.clock.restart();
    }

    /// Ends the last segment of a screen that no unanswered choice ends.
    fn end_screen(&mut self) {
        let placed = self.placed_in_segment;
        match self.composition.segments.last_mut() {
            // A `WaitForKey` with nothing after it ends the screen, because otherwise the
            // viewer would have to press a key twice to see nothing new.
            Some(last) if !placed && last.blocker == Blocker::Key => last.blocker = Blocker::End,
            _ => self.end_segment(Blocker::End),
        }
    }

    /// Moves everything down by `top` rows, and leaves out whatever then falls outside the area.
    fn move_down(&mut self, top: u16) {
        let area = self.area;
        let down = |rect: Rect| Rect {
            y: rect.y.saturating_add(top),
            ..rect
        };
        let composition = &mut self.composition;
        composition.cells.retain_mut(|cell| {
            cell.y = cell.y.saturating_add(top);
            cell.y < area.bottom()
        });
        composition.typing_runs.retain_mut(|run| {
            run.rect = down(run.rect).intersection(area);
            !run.rect.is_empty()
        });
        composition.frames.retain_mut(|frame| {
            frame.rect = down(frame.rect).intersection(area);
            !frame.rect.is_empty()
        });
        composition.effects.retain_mut(|effect| {
            // A flood covers the whole area already.
            if !matches!(effect.kind, EffectKind::Flood(_) | EffectKind::Flooded(_)) {
                effect.area = down(effect.area).intersection(area);
            }
            !effect.area.is_empty()
        });
        composition.logo = composition.logo.take().and_then(|logo| {
            let rect = down(logo.rect).intersection(area);
            (!rect.is_empty()).then_some(TimedLogo { rect, ..logo })
        });
        composition.logotype = composition.logotype.take().and_then(|art| {
            let rect = down(art.rect).intersection(area);
            (!rect.is_empty()).then_some(TimedPaintedArt { rect, ..art })
        });
        // A prompt that falls off the screen keeps its text, which the player shows on the bottom
        // row instead.
        if let Some(prompt) = &mut composition.reveal_prompt {
            prompt.rect = down(prompt.rect).intersection(area);
        }
        composition.tickers.retain_mut(|ticker| {
            ticker.rect = down(ticker.rect).intersection(area);
            !ticker.rect.is_empty()
        });
        for segment in &mut composition.segments {
            if let Blocker::Choice { options, .. } = &mut segment.blocker {
                for option in options {
                    *option = down(*option).intersection(area);
                }
            }
        }
    }

    /// Places the text's lines from the current row down, each one aligned in `band`, and
    /// returns the rect that the lines cover.
    fn place_lines(&mut self, text: &Text<'_>, band: Band, align: Align, style: TextStyle) -> Rect {
        self.place_wrapped_lines(text, Wrap::Words, band, align, style)
    }

    /// Places the lines of `text` wrapped as `wrap` says, as [`Self::place_lines`] does.
    fn place_wrapped_lines(
        &mut self,
        text: &Text<'_>,
        wrap: Wrap,
        band: Band,
        align: Align,
        style: TextStyle,
    ) -> Rect {
        let top = self.row;
        let mut rows: u16 = 0;
        let mut widest = 0;
        for line in text.wrapped_lines(wrap, band.width, style.spacing()) {
            let x = band.align(line.width, align);
            self.place_glyphs(line.glyphs, x, top.saturating_add(rows), style);
            rows = rows.saturating_add(1);
            widest = widest.max(line.width);
        }
        // Text without any lines still takes up its row.
        let rows = rows.max(1);
        self.row = top.saturating_add(rows);
        Rect::new(band.align(widest, align), top, widest, rows)
    }

    /// Places the rows of `art` in `role`, centered on the screen from the current row down, and
    /// returns the rect that they cover.
    ///
    /// Every mark of the art appears at `at`, and the blanks between the marks stay empty.
    fn place_art(&mut self, art: &BlockArt, role: Role, at: Duration) -> Rect {
        let top = self.row;
        let width = art.width;
        let left = self.area.x.saturating_add(self.area.width.saturating_sub(width) / 2);
        let segment = self.segment;
        for (y, row) in (0..).map(|offset| top.saturating_add(offset)).zip(art.rows) {
            let marks =
                (0..).map(|offset| left.saturating_add(offset)).zip(row.split_inclusive(|_| true));
            for (x, symbol) in marks.filter(|&(_, symbol)| symbol != " ") {
                self.composition.cells.push(TimedCell {
                    x,
                    y,
                    symbol: symbol.to_owned(),
                    role,
                    appearance: Appearance::Shown,
                    segment,
                    at,
                });
            }
        }
        self.placed_in_segment = true;
        let height = u16::try_from(art.rows.len()).unwrap_or(u16::MAX);
        self.row = top.saturating_add(height);
        Rect::new(left, top, width, height)
    }

    /// Places text that is laid out on one line already.
    fn place(&mut self, placed: &Placed<'_>) {
        self.place_glyphs(&placed.text.glyphs, placed.x, placed.y, TextStyle::Body);
    }

    /// Places the glyphs from column `x` rightwards on row `y`.
    fn place_glyphs(&mut self, glyphs: &[Glyph<'_>], x: u16, y: u16, style: TextStyle) {
        let mut x = x;
        for glyph in glyphs {
            self.place_glyph(glyph, x, y, style.role(glyph.role));
            x = x.saturating_add(glyph.advance(style.spacing()));
        }
    }

    /// Places a glyph and the columns that it covers, if all of them are inside the area's
    /// columns.
    fn place_glyph(&mut self, glyph: &Glyph<'_>, x: u16, y: u16, role: Role) {
        let right = x.saturating_add(glyph.width);
        if glyph.width == 0 || x < self.area.x || right > self.area.right() {
            return;
        }
        let segment = self.segment;
        let cell = |x, symbol| TimedCell {
            x,
            y,
            symbol,
            role,
            appearance: glyph.appearance,
            segment,
            at: glyph.at,
        };
        self.composition.cells.push(cell(x, glyph.symbol.to_owned()));
        for covered in x.saturating_add(1)..right {
            self.composition.cells.push(cell(covered, String::new()));
        }
        self.placed_in_segment = true;
    }

    fn push_frame(&mut self, rect: Rect) {
        self.composition.frames.push(TimedFrame {
            rect,
            segment: self.segment,
            at: self.clock.now(),
        });
        self.placed_in_segment = true;
    }

    fn push_effect(&mut self, kind: EffectKind, area: Rect, at: Duration) {
        self.composition.effects.push(TimedEffect {
            kind,
            area,
            segment: self.segment,
            at,
        });
        self.placed_in_segment = true;
    }
}
