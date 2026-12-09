//! Taylor's palette in linear light, and how each role of her prose is styled (design 07 §7.2).

use atuin_wrapped_film::wire::{Flood, Palette, Rgb, Role};

use crate::pixels;
use crate::sixel::PaletteDecl;
use crate::spec::Lin;
use crate::vector::font::Weight;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LookPalette {
    pub stage: Lin,
    pub text: Lin,
    pub muted: Lin,
    pub emphasis: Lin,
    pub value: Lin,
    pub code: Lin,
    /// Code in the background: a ticker's.
    pub dim_code: Lin,
    pub brand: Lin,
    pub frame: Lin,
    pub error: Lin,
    pub warning: Lin,
    /// The shimmer's ends.
    pub heading: [Lin; 2],
    stage_rgb: Rgb,
}

impl LookPalette {
    pub(crate) fn new(palette: &Palette) -> Self {
        Self {
            stage: Lin::from_srgb(palette.stage),
            text: Lin::from_srgb(palette.text),
            muted: Lin::from_srgb(palette.muted),
            emphasis: Lin::from_srgb(palette.emphasis),
            value: Lin::from_srgb(palette.value),
            code: Lin::from_srgb(palette.code),
            dim_code: Lin::from_srgb(palette.dim_code),
            brand: Lin::from_srgb(palette.brand),
            frame: Lin::from_srgb(palette.frame),
            error: Lin::from_srgb(palette.error),
            warning: Lin::from_srgb(palette.warning),
            heading: palette.heading.map(Lin::from_srgb),
            stage_rgb: palette.stage,
        }
    }

    /// The colours of a prompt on the stage leading to `flood`, and under its shine.
    pub(crate) fn teaser(&self, flood: Flood) -> (Lin, Lin) {
        let (text, shine) = super::teaser::teaser(flood.background, self.stage_rgb);
        (Lin::from_srgb(text), Lin::from_srgb(shine))
    }

    pub(crate) const fn role(&self, role: Role) -> Lin {
        match role {
            Role::Plain | Role::Quoted | Role::Other => self.text,
            Role::Emphasis => self.emphasis,
            Role::Value => self.value,
            Role::Code => self.code,
            Role::Muted => self.muted,
            Role::Brand => self.brand,
        }
    }

    pub(crate) const fn weight(role: Role) -> Weight {
        match role {
            Role::Emphasis | Role::Value | Role::Brand => Weight::Bold,
            Role::Plain | Role::Code | Role::Muted | Role::Quoted | Role::Other => Weight::Regular,
        }
    }

    /// Sixel declarations for a scene: role colours, its floods' colours and their prompts',
    /// white, black.
    pub(crate) fn declared(&self, palette: &Palette, floods: &[Flood]) -> PaletteDecl {
        let roles = [
            palette.stage,
            palette.text,
            palette.muted,
            palette.emphasis,
            palette.value,
            palette.code,
            palette.dim_code,
            palette.brand,
            palette.frame,
            palette.error,
            palette.warning,
        ];
        let floods = floods.iter().flat_map(|flood| {
            let (text, shine) = super::teaser::teaser(flood.background, self.stage_rgb);
            [flood.background, flood.foreground, text, shine]
        });
        let ends = [Rgb([0xff; 3]), Rgb([0; 3])];
        let keys = roles
            .into_iter()
            .chain(floods)
            .chain(ends)
            .map(|Rgb([r, g, b])| pixels::Rgb(r, g, b))
            .collect();
        PaletteDecl {
            keys,
            ramps: Vec::new(),
        }
    }
}
