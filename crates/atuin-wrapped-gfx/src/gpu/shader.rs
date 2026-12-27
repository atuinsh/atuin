//! The WGSL of each pass: the shared fx files in a fixed order, then the pass (design 14).

use crate::deflated::{Deflated, InflateError, deflated};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pass {
    Bg,
    Collage,
    Shapes,
    Text,
}

impl Pass {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Bg => "bg",
            Self::Collage => "collage",
            Self::Shapes => "shapes",
            Self::Text => "text",
        }
    }

    /// The fx files this pass includes, in order.
    pub(crate) const fn fx(self) -> &'static [Fx] {
        match self {
            Self::Bg => &[Fx::Common, Fx::Globals],
            Self::Collage | Self::Shapes => &[Fx::Common, Fx::Globals, Fx::Quad, Fx::Sdf],
            Self::Text => &[Fx::Common, Fx::Globals, Fx::Quad],
        }
    }

    /// The vertex and fragment entry points.
    pub(crate) const fn entries(self) -> (&'static str, &'static str) {
        match self {
            Self::Bg => ("vs_fullscreen", "fs_bg"),
            Self::Collage => ("vs_piece", "fs_piece"),
            Self::Shapes => ("vs_shape", "fs_shape"),
            Self::Text => ("vs_glyph", "fs_glyph"),
        }
    }

    const fn own(self) -> Deflated {
        match self {
            Self::Bg => deflated!("src/gpu/shaders/bg.wgsl"),
            Self::Collage => deflated!("src/gpu/shaders/collage.wgsl"),
            Self::Shapes => deflated!("src/gpu/shaders/shapes.wgsl"),
            Self::Text => deflated!("src/gpu/shaders/text.wgsl"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fx {
    Common,
    Globals,
    Quad,
    Sdf,
}

impl Fx {
    pub(crate) const fn source(self) -> Deflated {
        match self {
            Self::Common => deflated!("src/gpu/shaders/fx/common.wgsl"),
            Self::Globals => deflated!("src/gpu/shaders/fx/globals.wgsl"),
            Self::Quad => deflated!("src/gpu/shaders/fx/quad.wgsl"),
            Self::Sdf => deflated!("src/gpu/shaders/fx/sdf.wgsl"),
        }
    }
}

/// The assembled WGSL of `pass`.
///
/// # Errors
/// A part does not inflate.
pub(crate) fn source(pass: Pass) -> Result<String, InflateError> {
    let parts = pass.fx().iter().map(|fx| fx.source()).chain([pass.own()]);
    let parts = parts.map(Deflated::text).collect::<Result<Vec<_>, _>>()?;
    Ok(parts.join("\n"))
}
