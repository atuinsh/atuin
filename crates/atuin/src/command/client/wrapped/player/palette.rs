//! The colors of the film, kept together so that check-ins can tune them.

use atuin_common::color::{oklab, xterm256};
use parking_lot::{Mutex, const_mutex};
use ratatui::style::{Color, Modifier, Style};
use tachyonfx::{ColorSpace, color_from_hsl, color_to_hsl};

use super::prose::Role;
use super::script::Flood;
use super::tmux::Tmux;

/// How many colors the terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorDepth {
    TrueColor,
    Ansi256,
}

impl ColorDepth {
    /// Picks the depth from the value of `COLORTERM` and the tmux that the film is running in,
    /// if any.
    #[must_use]
    pub fn detect(colorterm: Option<&str>, tmux: &Tmux) -> Self {
        let terminal_has_true_color = colorterm.is_some_and(|value| {
            value.eq_ignore_ascii_case("truecolor") || value.eq_ignore_ascii_case("24bit")
        });
        if terminal_has_true_color && tmux.keeps_true_color() {
            Self::TrueColor
        } else {
            Self::Ansi256
        }
    }

    /// `color`, or the nearest xterm-256 color if the terminal can't show RGB colors and `color`
    /// is one.
    #[must_use]
    pub fn quantize(self, color: Color) -> Color {
        match (self, color) {
            (Self::Ansi256, Color::Rgb(r, g, b)) => Color::Indexed(xterm256::nearest([r, g, b])),
            _ => color,
        }
    }

    /// `flood` with both of its colors quantized.
    #[must_use]
    pub fn quantize_flood(self, flood: Flood) -> Flood {
        Flood {
            background: self.quantize(flood.background),
            foreground: self.quantize(flood.foreground),
        }
    }

    /// The color for `rgb`, which is the nearest xterm-256 color when the terminal can't show
    /// all of them.
    fn color(self, [r, g, b]: [u8; 3]) -> Color {
        match self {
            Self::TrueColor => Color::Rgb(r, g, b),
            Self::Ansi256 => Color::Indexed(xterm256::nearest([r, g, b])),
        }
    }
}

/// The color scheme of the film.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub depth: ColorDepth,
    pub stage: Color,
    pub text: Color,
    pub muted: Color,
    pub emphasis: Color,
    pub value: Color,
    pub code: Color,
    /// The code color dimmed toward the stage, for code that stays in the background.
    pub dim_code: Color,
    pub frame: Color,
    pub error: Color,
    /// The color between `value` and `error` as the time in the typing game runs out.
    pub warning: Color,
    pub floods: Floods,
    /// The colors that the intro heading runs through, from left to right.
    pub heading: Gradient,
    /// The blue of the Atuin wordmark.
    pub brand: Color,
}

/// The colors that a gradient runs through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gradient {
    /// The hues between two RGB colors, for terminals that show RGB colors.
    Blend {
        start: Color,
        end: Color,
    },
    /// Hand-picked xterm-256 colors from the start of the gradient to its end, for terminals that
    /// show 256 colors.
    Stops {
        colors: &'static [u8],
    },
}

impl Gradient {
    /// The color of the gradient at `along`, from 0 at its start to 1 at its end.
    ///
    /// On 256 colors, the color is the stop nearest to `along`. In the shimmer's mirrored
    /// gradient, each end stop meets its mirror image, so every stop covers the same width, and
    /// each cell changes color at a steady pace.
    #[must_use]
    pub fn at(self, along: f32) -> Color {
        match self {
            Self::Blend { start, end } => {
                let (start, end) = (color_to_hsl(&start), color_to_hsl(&end));
                let blend = |from: f32, to: f32| (to - from).mul_add(along, from);
                let hue = blend(start.0, end.0).rem_euclid(360.0);
                color_from_hsl(hue, blend(start.1, end.1), blend(start.2, end.2))
            }
            Self::Stops { colors } => {
                let stops = colors.len().saturating_sub(1);
                let last = f32::from(u8::try_from(stops).unwrap_or(u8::MAX));
                let position = along * last;
                let distance = |stop: u8| (f32::from(stop) - position).abs();
                let nearest = (0..=u8::MAX)
                    .zip(colors)
                    .min_by(|(a, _), (b, _)| distance(*a).total_cmp(&distance(*b)));
                nearest.map_or(Color::Reset, |(_, &index)| Color::Indexed(index))
            }
        }
    }
}

/// The full-screen color washes, one per kind of reveal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Floods {
    pub prompt_engineer: Flood,
    pub symbiosis: Flood,
    pub artisan: Flood,
    pub agentmogged: Flood,
    pub training_data: Flood,
    pub human_llm: Flood,
    /// The wash of running out of time in the typing game.
    pub out_of_time: Flood,
    pub sleep: Flood,
    pub manners: Flood,
    pub age: Flood,
}

impl Floods {
    /// The floods in full color, for the scripts of the scenes. The player maps a flood to the
    /// terminal's color depth as it draws the flood.
    #[must_use]
    pub fn full_color() -> Self {
        Palette::new(ColorDepth::TrueColor).floods
    }
}

/// The colors as `[red, green, blue]`.
mod rgb {
    /// A near-black with a hint of purple.
    pub const STAGE: [u8; 3] = [0x0f, 0x0c, 0x18];
    /// An off-white.
    pub const TEXT: [u8; 3] = [0xec, 0xe8, 0xf4];
    pub const MUTED: [u8; 3] = [0x8a, 0x84, 0xa0];
    /// Hot pink.
    pub const EMPHASIS: [u8; 3] = [0xff, 0x6e, 0xc7];
    /// Mint, for the big numbers.
    pub const VALUE: [u8; 3] = [0x5e, 0xf2, 0xc5];
    /// Sky blue.
    pub const CODE: [u8; 3] = [0x8a, 0xb4, 0xff];
    /// `CODE`, a third of the way to `STAGE`.
    pub const DIM_CODE: [u8; 3] = [0x61, 0x7c, 0xb2];
    pub const FRAME: [u8; 3] = [0xb4, 0x8c, 0xff];
    pub const ERROR: [u8; 3] = [0xff, 0x5c, 0x7a];
    /// Amber.
    pub const WARNING: [u8; 3] = [0xff, 0xc2, 0x33];

    /// Electric violet, for the agents' machine.
    pub const PROMPT_ENGINEER_BACKGROUND: [u8; 3] = [0x6c, 0x3c, 0xff];
    pub const PROMPT_ENGINEER_FOREGROUND: [u8; 3] = [0xff, 0xff, 0xff];
    /// Teal, halfway between the user's warmth and the agents' cool.
    pub const SYMBIOSIS_BACKGROUND: [u8; 3] = [0x00, 0xc2, 0xb8];
    pub const SYMBIOSIS_FOREGROUND: [u8; 3] = [0x00, 0x24, 0x20];
    /// Workshop orange, for commands made by hand.
    pub const ARTISAN_BACKGROUND: [u8; 3] = [0xff, 0x7a, 0x1f];
    pub const ARTISAN_FOREGROUND: [u8; 3] = [0x2a, 0x10, 0x00];
    /// Crimson, for being outdone.
    pub const AGENTMOGGED_BACKGROUND: [u8; 3] = [0xd7, 0x19, 0x3f];
    pub const AGENTMOGGED_FOREGROUND: [u8; 3] = [0xff, 0xff, 0xff];
    /// Passing-test green.
    pub const TRAINING_DATA_BACKGROUND: [u8; 3] = [0x22, 0xc5, 0x5e];
    pub const TRAINING_DATA_FOREGROUND: [u8; 3] = [0x03, 0x27, 0x0f];
    /// Magenta, for a human who passes as a model.
    pub const HUMAN_LLM_BACKGROUND: [u8; 3] = [0xa9, 0x2a, 0xd1];
    pub const HUMAN_LLM_FOREGROUND: [u8; 3] = [0xff, 0xff, 0xff];
    /// Alarm red.
    pub const OUT_OF_TIME_BACKGROUND: [u8; 3] = [0xe0, 0x23, 0x4a];
    pub const OUT_OF_TIME_FOREGROUND: [u8; 3] = [0xff, 0xff, 0xff];
    pub const SLEEP_BACKGROUND: [u8; 3] = [0x1f, 0x2a, 0x8a];
    pub const SLEEP_FOREGROUND: [u8; 3] = [0xd6, 0xdd, 0xff];
    pub const MANNERS_BACKGROUND: [u8; 3] = [0xff, 0x8f, 0xb8];
    pub const MANNERS_FOREGROUND: [u8; 3] = [0x2a, 0x0a, 0x1a];
    pub const AGE_BACKGROUND: [u8; 3] = [0xff, 0xc2, 0x33];
    pub const AGE_FOREGROUND: [u8; 3] = [0x1d, 0x13, 0x00];

    /// The heading runs from the emphasis pink through purple and blue to the value mint.
    pub const HEADING_START: [u8; 3] = EMPHASIS;
    pub const HEADING_END: [u8; 3] = VALUE;

    /// The blue of the Atuin wordmark, as the official logo files have it.
    pub const BRAND: [u8; 3] = [0x02, 0x88, 0xd1];
}

/// The xterm-256 colors that the heading runs through on terminals that show 256 colors, from
/// pink through purple and blue to mint, like the RGB heading, 15° of hue apart.
///
/// The shimmer mirrors the colors, so that they run from pink to mint and back to pink, and
/// scrolls them right across the heading.
pub const HEADING_256: [u8; 12] = [205, 206, 207, 171, 135, 99, 63, 69, 75, 81, 87, 86];

impl Palette {
    #[must_use]
    pub fn new(depth: ColorDepth) -> Self {
        let flood = |background, foreground| Flood {
            background: depth.color(background),
            foreground: depth.color(foreground),
        };
        Self {
            depth,
            stage: depth.color(rgb::STAGE),
            text: depth.color(rgb::TEXT),
            muted: depth.color(rgb::MUTED),
            emphasis: depth.color(rgb::EMPHASIS),
            value: depth.color(rgb::VALUE),
            code: depth.color(rgb::CODE),
            dim_code: depth.color(rgb::DIM_CODE),
            frame: depth.color(rgb::FRAME),
            error: depth.color(rgb::ERROR),
            warning: depth.color(rgb::WARNING),
            floods: Floods {
                prompt_engineer: flood(
                    rgb::PROMPT_ENGINEER_BACKGROUND,
                    rgb::PROMPT_ENGINEER_FOREGROUND,
                ),
                symbiosis: flood(rgb::SYMBIOSIS_BACKGROUND, rgb::SYMBIOSIS_FOREGROUND),
                artisan: flood(rgb::ARTISAN_BACKGROUND, rgb::ARTISAN_FOREGROUND),
                agentmogged: flood(rgb::AGENTMOGGED_BACKGROUND, rgb::AGENTMOGGED_FOREGROUND),
                training_data: flood(rgb::TRAINING_DATA_BACKGROUND, rgb::TRAINING_DATA_FOREGROUND),
                human_llm: flood(rgb::HUMAN_LLM_BACKGROUND, rgb::HUMAN_LLM_FOREGROUND),
                out_of_time: flood(rgb::OUT_OF_TIME_BACKGROUND, rgb::OUT_OF_TIME_FOREGROUND),
                sleep: flood(rgb::SLEEP_BACKGROUND, rgb::SLEEP_FOREGROUND),
                manners: flood(rgb::MANNERS_BACKGROUND, rgb::MANNERS_FOREGROUND),
                age: flood(rgb::AGE_BACKGROUND, rgb::AGE_FOREGROUND),
            },
            heading: match depth {
                ColorDepth::TrueColor => Gradient::Blend {
                    start: ColorDepth::TrueColor.color(rgb::HEADING_START),
                    end: ColorDepth::TrueColor.color(rgb::HEADING_END),
                },
                ColorDepth::Ansi256 => Gradient::Stops {
                    colors: &HEADING_256,
                },
            },
            brand: depth.color(rgb::BRAND),
        }
    }

    /// The style of an empty cell of the stage.
    #[must_use]
    pub fn stage_style(&self) -> Style {
        Style::new().fg(self.text).bg(self.stage)
    }

    /// The foreground style of text with `role`. The background is left to the stage.
    #[must_use]
    pub fn role(&self, role: Role) -> Style {
        let style = Style::new();
        match role {
            Role::Plain => style.fg(self.text),
            Role::Emphasis => style.fg(self.emphasis).add_modifier(Modifier::BOLD),
            Role::Value => style.fg(self.value).add_modifier(Modifier::BOLD),
            Role::Code => style.fg(self.code),
            Role::Muted => style.fg(self.muted),
            Role::Brand => style.fg(self.brand).add_modifier(Modifier::BOLD),
            Role::Quoted => style.fg(self.text).add_modifier(Modifier::ITALIC),
            Role::Accent(color) => style.fg(self.depth.quantize(color)),
        }
    }

    /// The colors of a prompt on the stage that leads to `flood`, a flood in full color.
    ///
    /// The prompt takes the flood's background, lightened as little as it takes to read on the
    /// stage at the palette's depth. The shine lightens the prompt's color.
    #[must_use]
    pub fn teaser(&self, flood: Flood) -> Teaser {
        // The prompt asks for its colors on every frame, and the colors of a dark flood take a
        // search, so each flood's colors are found once at each depth.
        static FOUND: Mutex<Vec<FoundTeaser>> = const_mutex(Vec::new());
        let key = TeaserKey {
            depth: self.depth,
            stage: self.stage,
            background: flood.background,
        };
        let mut found = FOUND.lock();
        if let Some(entry) = found.iter().find(|entry| entry.key == key) {
            return entry.teaser;
        }
        let text = self.readable_on_stage(flood.background);
        let shine = ColorSpace::Rgb.lerp(&text, &Color::Rgb(255, 255, 255), TEASER_SHINE_LIFT);
        let teaser = Teaser {
            text: self.depth.quantize(text),
            shine: self.depth.quantize(shine),
        };
        found.push(FoundTeaser { key, teaser });
        teaser
    }

    /// `color`, lightened as little as it takes to have a contrast of [`TEASER_CONTRAST`] with the
    /// stage once quantized.
    fn readable_on_stage(&self, color: Color) -> Color {
        let (Color::Rgb(r, g, b), Some(stage)) = (color, srgb(self.stage)) else {
            return color;
        };
        let reads = |[r, g, b]: [u8; 3]| {
            srgb(self.depth.quantize(Color::Rgb(r, g, b)))
                .is_some_and(|shown| oklab::contrast(shown, stage) >= TEASER_CONTRAST)
        };
        let [r, g, b] = oklab::lighten_until([r, g, b], reads);
        Color::Rgb(r, g, b)
    }
}

/// The least contrast ratio between the stage and a prompt that leads to a flood.
const TEASER_CONTRAST: f64 = 3.0;

/// How far the shine of a prompt that leads to a flood takes the prompt's color toward white,
/// from 0 for not at all to 1 for white. Even the lightest floods take a visibly lighter band.
const TEASER_SHINE_LIFT: f32 = 0.5;

/// The colors of a prompt that were found for a flood, and what they were found for.
struct FoundTeaser {
    key: TeaserKey,
    teaser: Teaser,
}

/// What the colors of a prompt that leads to a flood depend on.
#[derive(PartialEq, Eq)]
struct TeaserKey {
    depth: ColorDepth,
    stage: Color,
    background: Color,
}

/// The colors of a prompt on the stage that leads to a flood.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Teaser {
    pub text: Color,
    /// The color of the text under the band of the shine.
    pub shine: Color,
}

/// The Oklab lightness of `color`, from 0 for black to 1 for white, if `color` is an RGB color or
/// one of the xterm-256 colors that the film chooses from.
#[cfg(test)]
pub fn lightness(color: Color) -> Option<f64> {
    srgb(color).map(|rgb| oklab::Oklab::from_srgb(rgb).lightness())
}

/// The red, green and blue of `color`, if `color` is an RGB color or one of the xterm-256 colors
/// that the film chooses from.
fn srgb(color: Color) -> Option<[u8; 3]> {
    match color {
        Color::Rgb(r, g, b) => Some([r, g, b]),
        Color::Indexed(index) => xterm256::rgb(index),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use atuin_common::color::oklab::{Oklab, contrast};
    use proptest::prelude::*;
    use ratatui::style::{Color, Modifier};
    use rstest::rstest;

    use super::{ColorDepth, Floods, Palette, lightness, srgb};
    use crate::command::client::wrapped::player::prose::Role;
    use crate::command::client::wrapped::player::script::Flood;
    use crate::command::client::wrapped::player::tmux::Tmux;

    /// Inside tmux, whose client has the comma-separated `features`.
    fn inside(features: &str) -> Tmux {
        Tmux::Inside {
            client_features: Some(features.to_owned()),
        }
    }

    #[rstest]
    #[case::truecolor(Some("truecolor"), Tmux::Outside, ColorDepth::TrueColor)]
    #[case::bit24(Some("24bit"), Tmux::Outside, ColorDepth::TrueColor)]
    #[case::shouting(Some("TrueColor"), Tmux::Outside, ColorDepth::TrueColor)]
    #[case::other(Some("yes"), Tmux::Outside, ColorDepth::Ansi256)]
    #[case::empty(Some(""), Tmux::Outside, ColorDepth::Ansi256)]
    #[case::unset(None, Tmux::Outside, ColorDepth::Ansi256)]
    #[case::tmux_client_with_rgb(Some("truecolor"), inside("256,RGB,title"), ColorDepth::TrueColor)]
    #[case::tmux_client_with_only_rgb(Some("24bit"), inside("RGB"), ColorDepth::TrueColor)]
    #[case::tmux_on_urxvt(
        Some("truecolor"),
        inside("256,bpaste,ccolour,cstyle,focus,ignorefkeys,mouse,title"),
        ColorDepth::Ansi256
    )]
    #[case::tmux_without_a_client(Some("truecolor"), inside(""), ColorDepth::Ansi256)]
    #[case::tmux_failed_to_answer(
        Some("truecolor"),
        Tmux::Inside { client_features: None },
        ColorDepth::Ansi256
    )]
    #[case::tmux_rgb_without_colorterm(None, inside("256,RGB"), ColorDepth::Ansi256)]
    #[case::tmux_rgb_with_other_colorterm(Some("yes"), inside("RGB"), ColorDepth::Ansi256)]
    fn color_depth_cases(
        #[case] colorterm: Option<&str>,
        #[case] tmux: Tmux,
        #[case] expected: ColorDepth,
    ) {
        assert_eq!(ColorDepth::detect(colorterm, &tmux), expected);
    }

    #[rstest]
    fn ansi256_maps_to_indexed() {
        let palette = Palette::new(ColorDepth::Ansi256);
        let colors = [
            palette.stage,
            palette.text,
            palette.muted,
            palette.emphasis,
            palette.value,
            palette.code,
            palette.frame,
            palette.error,
            palette.warning,
            palette.floods.prompt_engineer.background,
            palette.floods.age.foreground,
        ];
        for color in colors {
            assert!(matches!(color, Color::Indexed(16..=255)), "{color:?}");
        }
    }

    #[rstest]
    #[case::truecolor(ColorDepth::TrueColor, Color::Rgb(255, 0, 0))]
    #[case::ansi256(ColorDepth::Ansi256, Color::Indexed(196))]
    fn quantize_rgb(#[case] depth: ColorDepth, #[case] expected: Color) {
        assert_eq!(depth.quantize(Color::Rgb(255, 0, 0)), expected);
        assert_eq!(depth.quantize(Color::Reset), Color::Reset);
    }

    /// Every one of `floods`.
    fn every_flood(floods: Floods) -> [Flood; 10] {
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
        } = floods;
        [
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
        ]
    }

    /// The red, green and blue of a color of the palette.
    fn rgb(color: Color) -> [u8; 3] {
        srgb(color).unwrap_or_else(|| panic!("{color:?} isn't a palette color"))
    }

    /// The text on every flood stays readable, in full color and in 256 colors.
    #[rstest]
    fn floods_are_readable(
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        for flood in every_flood(Palette::new(depth).floods) {
            let ratio = contrast(rgb(flood.background), rgb(flood.foreground));
            assert!(ratio >= 4.5, "{flood:?} has a contrast of {ratio:.2}");
        }
    }

    /// The shine over the prompt that leads to a flood is lighter than the prompt, in full color
    /// and in 256 colors.
    #[rstest]
    fn teasers_shine_lighter(
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        for flood in every_flood(Floods::full_color()) {
            let teaser = palette.teaser(flood);
            let text = lightness(teaser.text).unwrap();
            let shine = lightness(teaser.shine).unwrap();
            assert!(shine >= text + 0.04, "{flood:?}: {teaser:?} lightens {text:.3} to {shine:.3}");
        }
    }

    /// The prompt that leads to a flood has a contrast of at least 3:1 with the stage, in full
    /// color and in 256 colors.
    #[rstest]
    fn teasers_meet_the_contrast_floor(
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        for flood in every_flood(Floods::full_color()) {
            let teaser = palette.teaser(flood);
            let ratio = contrast(rgb(teaser.text), rgb(palette.stage));
            assert!(ratio >= 3.0, "{flood:?}: {teaser:?} has a contrast of {ratio:.2}");
        }
    }

    /// The prompt that leads to a flood that reads on the stage takes the flood's color. The
    /// prompt that leads to a darker flood takes a lighter color with the flood's hue, and with
    /// as much of the flood's chroma as sRGB can show at that lightness.
    #[rstest]
    fn teaser_keeps_the_flood_hue() {
        let palette = Palette::new(ColorDepth::TrueColor);
        for flood in every_flood(Floods::full_color()) {
            let teaser = palette.teaser(flood);
            if contrast(rgb(flood.background), rgb(palette.stage)) >= 3.0 {
                assert_eq!(teaser.text, flood.background, "{flood:?}");
                continue;
            }
            let color = Oklab::from_srgb(rgb(flood.background));
            let lifted = Oklab::from_srgb(rgb(teaser.text));
            assert!(lifted.lightness() > color.lightness(), "{flood:?}: {teaser:?}");
            let turn = (lifted.hue() - color.hue() + 180.0).rem_euclid(360.0) - 180.0;
            assert!(turn.abs() <= 2.0, "{flood:?}: {teaser:?} turns the hue by {turn:.1}°");
            let on_the_gamut =
                rgb(teaser.text).iter().any(|&channel| channel == 0 || channel == 255);
            assert!(
                on_the_gamut || lifted.chroma() >= color.chroma() - 0.01,
                "{flood:?}: {teaser:?} drops the chroma from {:.3} to {:.3}",
                color.chroma(),
                lifted.chroma(),
            );
        }
    }

    #[rstest]
    fn truecolor_keeps_rgb() {
        let palette = Palette::new(ColorDepth::TrueColor);
        assert_eq!(palette.stage, Color::Rgb(0x0f, 0x0c, 0x18));
        // The blue of the official logo files.
        assert_eq!(palette.brand, Color::Rgb(0x02, 0x88, 0xd1));
    }

    #[rstest]
    #[case(Role::Emphasis)]
    #[case(Role::Value)]
    #[case(Role::Brand)]
    fn big_roles_are_bold(#[case] role: Role) {
        let style = Palette::new(ColorDepth::TrueColor).role(role);
        assert!(style.add_modifier.contains(Modifier::BOLD));
    }

    #[rstest]
    fn quoted_words_are_italic_in_the_text_color(
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let style = palette.role(Role::Quoted);
        assert_eq!(style.fg, Some(palette.text));
        assert!(style.add_modifier.contains(Modifier::ITALIC));
    }

    #[rstest]
    #[case::true_color(ColorDepth::TrueColor, Color::Rgb(0xff, 0x8f, 0xb8))]
    #[case::ansi_256(ColorDepth::Ansi256, Color::Indexed(211))]
    fn accent_is_brought_to_the_color_depth(#[case] depth: ColorDepth, #[case] expected: Color) {
        let accent = Role::Accent(Color::Rgb(0xff, 0x8f, 0xb8));
        assert_eq!(Palette::new(depth).role(accent).fg, Some(expected));
    }

    #[rstest]
    fn roles_have_distinct_colors() {
        let palette = Palette::new(ColorDepth::TrueColor);
        let roles =
            [Role::Plain, Role::Emphasis, Role::Value, Role::Code, Role::Muted, Role::Brand];
        for (i, a) in roles.iter().enumerate() {
            for b in &roles[i + 1..] {
                assert_ne!(palette.role(*a).fg, palette.role(*b).fg, "{a:?} {b:?}");
            }
        }
    }

    /// The typing game's time bar turns from green through amber to red, so the three colors stay
    /// apart at every depth.
    #[rstest]
    fn time_bar_colors_are_distinct(
        #[values(ColorDepth::TrueColor, ColorDepth::Ansi256)] depth: ColorDepth,
    ) {
        let palette = Palette::new(depth);
        let colors = [palette.value, palette.warning, palette.error];
        for (i, a) in colors.iter().enumerate() {
            for b in &colors[i + 1..] {
                assert_ne!(a, b, "{depth:?}");
            }
        }
    }

    #[rstest]
    #[case::wordmark_blue([0x02, 0x88, 0xd1], 32)]
    #[case::turtle_green([0x38, 0xc8, 0x5a], 41)]
    #[case::stage([0x0f, 0x0c, 0x18], 233)]
    fn quantize_brand_colors(#[case] rgb: [u8; 3], #[case] index: u8) {
        let [r, g, b] = rgb;
        assert_eq!(ColorDepth::Ansi256.quantize(Color::Rgb(r, g, b)), Color::Indexed(index));
    }

    proptest! {
        /// The terminal's theme defines the first 16 colors, which can look like anything.
        #[test]
        fn quantize_never_returns_theme_colors(r: u8, g: u8, b: u8) {
            let quantized = ColorDepth::Ansi256.quantize(Color::Rgb(r, g, b));
            prop_assert!(matches!(quantized, Color::Indexed(16..=255)), "{quantized:?}");
        }
    }
}
