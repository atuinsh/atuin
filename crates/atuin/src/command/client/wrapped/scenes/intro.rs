//! The intro: the Atuin logo, the heading and the year.

use crate::command::client::wrapped::player::prose::prose;
use crate::command::client::wrapped::player::script::{Art, Ending, LogoForm, Scene, Step};
use crate::command::client::wrapped::player::timing::{BEAT_LONG, BEAT_SHORT};

/// The opening screen of the film for `year`, which shows the logo in `logo`'s form.
pub fn intro(year: i16, logo: LogoForm) -> Scene {
    Scene {
        name: "intro",
        steps: vec![
            Step::Art(Art::Logo(logo)),
            Step::Blank,
            Step::Pause(BEAT_SHORT),
            Step::Art(Art::Heading),
            Step::Pause(BEAT_LONG),
            Step::Heading(prose!("{y}", y = year)),
            Step::Blank,
            Step::Line(prose!("||Your year in the terminal")),
        ],
        ending: Ending::WaitForKey,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::buffer::Buffer;
    use ratatui::layout::{Position, Rect, Size};
    use ratatui::style::Modifier;
    use rstest::rstest;

    use super::intro;
    use crate::command::client::wrapped::content::heading_art::{BlockArt, HEADING};
    use crate::command::client::wrapped::content::logotype::LOGOTYPE;
    use crate::command::client::wrapped::player::compose::{
        Blocker, Composition, EffectKind, Playhead, compose,
    };
    use crate::command::client::wrapped::player::draw::{
        SHOW_CURSOR, draw_composition, prompt_line,
    };
    use crate::command::client::wrapped::player::logo::Logo;
    use crate::command::client::wrapped::player::palette::{ColorDepth, Palette};
    use crate::command::client::wrapped::player::prose::Role;
    use crate::command::client::wrapped::player::script::LogoForm;
    use crate::command::client::wrapped::player::timing::{
        ART_LAND, ART_MARGIN, BEAT_LONG, BEAT_SHORT,
    };

    const TAGLINE: &str = "Your year in the terminal";

    fn composed(area: Rect, logo: LogoForm) -> Composition {
        compose(&intro(2026, logo).steps, &[], area)
    }

    /// The rows of the screen with every cell shown, without trailing blanks.
    fn rows(composition: &Composition, area: Rect) -> Vec<String> {
        let mut buf = Buffer::empty(area);
        for cell in &composition.cells {
            buf[(cell.x, cell.y)].set_symbol(&cell.symbol);
        }
        (area.top()..area.bottom())
            .map(|y| {
                let row: String =
                    (area.left()..area.right()).map(|x| buf[(x, y)].symbol()).collect();
                row.trim_end().to_owned()
            })
            .collect()
    }

    /// The row that holds `text`.
    fn row_of(rows: &[String], text: &str) -> usize {
        rows.iter()
            .position(|row| row.contains(text))
            .unwrap_or_else(|| panic!("{text:?}: {rows:#?}"))
    }

    /// The row where `art` starts, after checking that all of its rows follow one another.
    fn art_top(rows: &[String], art: &BlockArt) -> usize {
        let top = row_of(rows, art.rows[0].trim());
        for (offset, line) in art.rows.iter().enumerate() {
            assert!(rows[top + offset].contains(line.trim()), "{rows:#?}");
        }
        top
    }

    /// The cells that show the typing cursor at `elapsed` into the intro.
    fn cursor_at(composition: &Composition, elapsed: Duration, area: Rect) -> Vec<Position> {
        let mut buf = Buffer::empty(area);
        let palette = Palette::new(ColorDepth::TrueColor);
        let at = Playhead {
            segment: 0,
            elapsed,
        };
        draw_composition(composition, &at, &palette, &mut buf);
        area.positions().filter(|&p| buf[p].modifier.contains(Modifier::REVERSED)).collect()
    }

    /// The cursor stays away from the logo and WRAPPED: on the first frame, as WRAPPED lands and
    /// during the long beat after it. The cursor returns once the year starts typing.
    #[rstest]
    fn cursor_is_never_beside_art(
        #[values(Rect::new(0, 0, 80, 24), Rect::new(0, 0, 50, 24))] area: Rect,
        #[values(LogoForm::IMAGE, LogoForm::Text)] logo: LogoForm,
    ) {
        if !SHOW_CURSOR {
            return;
        }
        let composition = composed(area, logo);
        let year = composition.cells.iter().find(|cell| cell.symbol == "2").expect("the year");
        assert!(year.at > BEAT_SHORT + ART_LAND + BEAT_LONG, "{:?}", year.at);

        let before_the_year = u64::try_from(year.at.as_millis()).unwrap();
        for millis in (0..before_the_year).step_by(10) {
            let elapsed = Duration::from_millis(millis);
            assert_eq!(cursor_at(&composition, elapsed, area), [], "{elapsed:?}");
        }
        let typing = [Position::new(year.x + 1, year.y)];
        assert_eq!(cursor_at(&composition, year.at, area), typing);
    }

    #[rstest]
    fn intro_composes_at_80x24(#[values(LogoForm::IMAGE, LogoForm::Text)] logo: LogoForm) {
        let area = Rect::new(0, 0, 80, 24);
        let composition = composed(area, logo);
        let rows = rows(&composition, area);
        // The row after the logo.
        let below_logo = match logo {
            LogoForm::Image(_) => {
                let rect = composition.logo.expect("the intro shows the logo image").rect;
                assert!(rect.width > 0 && rect.height > 0, "{rect:?}");
                assert_eq!(rect.intersection(area), rect);
                usize::from(rect.bottom())
            }
            LogoForm::Text => {
                let rect = composition.logotype.expect("the intro shows the logotype").rect;
                assert_eq!(rect.intersection(area), rect);
                assert_eq!((rect.width, rect.height), (LOGOTYPE.width, 6));
                usize::from(rect.bottom())
            }
        };
        let heading = art_top(&rows, &HEADING);
        let year = row_of(&rows, "2 0 2 6");
        let tagline = row_of(&rows, TAGLINE);

        assert!(below_logo < heading, "{below_logo} {heading}");
        assert_eq!(year, heading + HEADING.rows.len());
        assert!(year < tagline, "{year} {tagline}");
        // Nothing sits on the prompt's line or under the logo.
        let prompt = prompt_line(area);
        for cell in &composition.cells {
            let position = Position::new(cell.x, cell.y);
            assert!(!prompt.contains(position), "{cell:?}");
            if let Some(logo) = composition.logo {
                assert!(!logo.rect.contains(position), "{cell:?}");
            }
            if let Some(logotype) = composition.logotype {
                assert!(!logotype.rect.contains(position), "{cell:?}");
            }
        }
        assert!(tagline < usize::from(prompt.y), "{rows:#?}");
        assert_eq!(composition.segments.len(), 1);
        assert_eq!(composition.segments[0].blocker, Blocker::End);
    }

    #[rstest]
    fn intro_without_images_has_text_logotype_and_no_turtle() {
        let area = Rect::new(0, 0, 80, 24);
        let composition = composed(area, LogoForm::Text);
        let rows = rows(&composition, area);
        assert_eq!(composition.logo, None);
        let logotype = composition.logotype.expect("the intro shows the logotype");
        assert_eq!(logotype.art, &LOGOTYPE);
        assert_eq!(logotype.rect.x, (area.width - LOGOTYPE.width) / 2);
        // The logotype is the first thing on the screen, and nothing else sits above WRAPPED.
        let heading = art_top(&rows, &HEADING);
        assert!(rows[..heading].iter().all(String::is_empty), "{rows:#?}");
        assert!(usize::from(logotype.rect.bottom()) < heading);
    }

    #[rstest]
    fn intro_waits_long_before_tagline() {
        let area = Rect::new(0, 0, 80, 24);
        let composition = composed(area, LogoForm::Text);
        let rows = rows(&composition, area);
        let row_cells = |text| {
            let y = u16::try_from(row_of(&rows, text)).unwrap();
            composition.cells.iter().filter(move |cell| cell.y == y).map(|cell| cell.at)
        };
        let year_typed = row_cells("2 0 2 6").max().expect("the year has cells");
        let tagline_starts = row_cells(TAGLINE).min().expect("the tagline has cells");
        let pause = tagline_starts.saturating_sub(year_typed);
        assert!(pause >= BEAT_LONG, "{pause:?}");
    }

    /// The logo is complete from the start, and WRAPPED lands a short beat later. WRAPPED is the
    /// only thing that lands.
    #[rstest]
    fn wrapped_still_lands_after_the_logo(
        #[values(LogoForm::IMAGE, LogoForm::Text)] logo: LogoForm,
    ) {
        let area = Rect::new(0, 0, 80, 24);
        let composition = composed(area, logo);
        let rows = rows(&composition, area);
        let heading = u16::try_from(art_top(&rows, &HEADING)).unwrap();
        let landings: Vec<_> = composition
            .effects
            .iter()
            .filter(|effect| matches!(effect.kind, EffectKind::Land(_)))
            .collect();
        let [land] = landings.as_slice() else {
            panic!("{:?}", composition.effects);
        };
        assert_eq!(land.kind, EffectKind::Land(ART_LAND));
        assert_eq!(land.area.y, heading);
        assert_eq!((land.segment, land.at), (0, BEAT_SHORT));
    }

    /// WRAPPED lands, and then the intro waits a long beat before it types the year.
    #[rstest]
    fn intro_waits_long_before_year(#[values(LogoForm::IMAGE, LogoForm::Text)] logo: LogoForm) {
        let area = Rect::new(0, 0, 80, 24);
        let composition = composed(area, logo);
        let rows = rows(&composition, area);
        let row_cells = |y: usize| {
            let y = u16::try_from(y).unwrap();
            composition.cells.iter().filter(move |cell| cell.y == y).map(|cell| cell.at)
        };
        let wrapped = row_cells(art_top(&rows, &HEADING)).max().expect("WRAPPED has cells");
        let year = row_cells(row_of(&rows, "2 0 2 6")).min().expect("the year has cells");
        let pause = year.saturating_sub(wrapped);
        assert!(pause >= ART_LAND + BEAT_LONG, "{pause:?}");
    }

    /// The cells that `logo` covers when it draws the logo image of `composition` on `area`.
    fn drawn_logo(composition: &Composition, area: Rect, logo: &mut Logo) -> Rect {
        let rect = composition.logo.expect("the intro shows the logo image").rect;
        let mut buf = Buffer::empty(area);
        logo.render(rect, &mut buf);
        let cells =
            area.positions().filter(|&position| buf[position].symbol().contains('\u{10EEEE}'));
        let cells = cells.map(|position| Rect::from((position, Size::new(1, 1))));
        cells.reduce(Rect::union).expect("the logo image has cells")
    }

    /// The cells that WRAPPED covers, in block letters or in spaced letters.
    fn drawn_heading(composition: &Composition) -> Rect {
        let land =
            composition.effects.iter().find(|effect| effect.kind == EffectKind::Land(ART_LAND));
        land.expect("WRAPPED lands").area
    }

    #[rstest]
    fn logo_image_is_never_wider_than_the_heading(
        #[values(
            Size::new(80, 24),
            Size::new(120, 40),
            Size::new(200, 60),
            Size::new(400, 100),
            Size::new(61, 24)
        )]
        size: Size,
    ) {
        let area = Rect::from((Position::ORIGIN, size));
        let mut logo = Logo::kitty(7);
        let composition = composed(area, LogoForm::Image(logo.shape()));
        let image = drawn_logo(&composition, area, &mut logo);
        let heading = drawn_heading(&composition);
        assert!(image.width <= heading.width, "{image:?} {heading:?}");
    }

    /// WRAPPED stays as close to the bottom of the image on a huge screen as on the smallest one.
    #[rstest]
    fn logo_rows_match_the_capped_image() {
        let gap = |size: Size| {
            let area = Rect::from((Position::ORIGIN, size));
            let mut logo = Logo::kitty(7);
            let composition = composed(area, LogoForm::Image(logo.shape()));
            let image = drawn_logo(&composition, area, &mut logo);
            drawn_heading(&composition).y - image.bottom()
        };
        assert_eq!(gap(Size::new(400, 100)), gap(Size::new(80, 24)));
    }

    /// Whether the rows show `art` in block characters.
    fn shows_art(rows: &[String], art: &BlockArt) -> bool {
        rows.iter().any(|row| row.contains(art.rows[0].trim()))
    }

    #[rstest]
    #[case::too_narrow_for_the_art(61, 24, false)]
    #[case::art_with_its_margins(62, 24, true)]
    #[case::roomy(120, 40, true)]
    fn heading_art_needs_room(#[case] width: u16, #[case] height: u16, #[case] art: bool) {
        let area = Rect::new(0, 0, width, height);
        let composition = composed(area, LogoForm::IMAGE);
        let rows = rows(&composition, area);
        assert_eq!(shows_art(&rows, &HEADING), art, "{rows:#?}");
        if art {
            art_top(&rows, &HEADING);
        } else {
            row_of(&rows, "W R A P P E D");
        }
        let logo = composition.logo.expect("the intro shows the logo image").rect;
        assert_eq!(logo.intersection(area), logo);
        let tagline = row_of(&rows, TAGLINE);
        assert!(tagline < usize::from(prompt_line(area).y), "{rows:#?}");
    }

    #[rstest]
    #[case::too_narrow_for_the_art(LOGOTYPE.width + 2 * ART_MARGIN - 1, false)]
    #[case::art_with_its_margins(LOGOTYPE.width + 2 * ART_MARGIN, true)]
    fn logotype_needs_room(#[case] width: u16, #[case] art: bool) {
        let area = Rect::new(0, 0, width, 24);
        let composition = composed(area, LogoForm::Text);
        let rows = rows(&composition, area);
        assert_eq!(composition.logotype.is_some(), art, "{rows:#?}");
        if !art {
            // A bold "Atuin" in the wordmark's blue.
            let top = row_of(&rows, "Atuin");
            let cells = composition.cells.iter().filter(|cell| usize::from(cell.y) == top);
            assert!(cells.map(|cell| cell.role).all(|role| role == Role::Brand));
        }
    }

    /// The logo image grows with the screen until it is as wide as the heading, and keeps the
    /// intro on the screen.
    #[rstest]
    #[case::smallest(24, 5)]
    #[case::taller(30, 6)]
    #[case::roomy(40, 8)]
    #[case::as_wide_as_the_heading(60, 8)]
    fn logo_image_grows_with_the_screen(#[case] height: u16, #[case] rows: u16) {
        let area = Rect::new(0, 0, 120, height);
        let composition = composed(area, LogoForm::IMAGE);
        let logo = composition.logo.expect("the intro shows the logo image").rect;
        assert_eq!(logo.height, rows);
        let lines = self::rows(&composition, area);
        assert!(row_of(&lines, TAGLINE) < usize::from(prompt_line(area).y), "{lines:#?}");
    }
}
