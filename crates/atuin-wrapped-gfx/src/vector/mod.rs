//! Outlines as plain `f32` paths: font glyphs and SVG paths, flattened for the SDF builder.

pub(crate) mod font;
pub(crate) mod svg;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Seg {
    MoveTo([f32; 2]),
    LineTo([f32; 2]),
    QuadTo([f32; 2], [f32; 2]),
    CubicTo([f32; 2], [f32; 2], [f32; 2]),
    Close,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Path {
    pub segs: Vec<Seg>,
}

/// Row-major 2x3: `[a, b, c, d, e, f]` maps (x, y) to (a x + c y + e, b x + d y + f), as SVG.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Affine(pub [f32; 6]);

#[allow(clippy::many_single_char_names, reason = "SVG's names for the matrix")]
impl Affine {
    pub(crate) const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    /// `self` first, then `next`.
    #[must_use]
    pub(crate) const fn then(self, next: Self) -> Self {
        let [a, b, c, d, e, f] = self.0;
        let [a2, b2, c2, d2, e2, f2] = next.0;
        Self([
            a2 * a + c2 * b,
            b2 * a + d2 * b,
            a2 * c + c2 * d,
            b2 * c + d2 * d,
            a2 * e + c2 * f + e2,
            b2 * e + d2 * f + f2,
        ])
    }

    pub(crate) const fn apply(self, p: [f32; 2]) -> [f32; 2] {
        let [a, b, c, d, e, f] = self.0;
        [a * p[0] + c * p[1] + e, b * p[0] + d * p[1] + f]
    }
}

/// Lines a quadratic flattens into.
const QUAD_LINES: u8 = 6;
/// Lines a cubic flattens into.
const CUBIC_LINES: u8 = 8;

impl Affine {
    pub(crate) const fn translate(x: f32, y: f32) -> Self {
        Self([1.0, 0.0, 0.0, 1.0, x, y])
    }

    pub(crate) const fn scale(sx: f32, sy: f32) -> Self {
        Self([sx, 0.0, 0.0, sy, 0.0, 0.0])
    }
}

impl Path {
    /// Line segments, closed per contour: quadratics into 6 lines, cubics into 8.
    pub(crate) fn flatten(&self, transform: Affine) -> Vec<[[f32; 2]; 2]> {
        let mut flat = Flattened::default();
        for seg in &self.segs {
            match *seg {
                Seg::MoveTo(p) => flat.move_to(transform.apply(p)),
                Seg::LineTo(p) => flat.line_to(transform.apply(p)),
                Seg::QuadTo(c, p) => flat.quad_to(transform.apply(c), transform.apply(p)),
                Seg::CubicTo(c0, c1, p) => {
                    flat.cubic_to(transform.apply(c0), transform.apply(c1), transform.apply(p));
                }
                Seg::Close => flat.close(),
            }
        }
        flat.close();
        flat.lines
    }
}

/// Lines of a path so far; `start` and `pen` are `None` outside a contour.
#[derive(Default)]
struct Flattened {
    lines: Vec<[[f32; 2]; 2]>,
    start: Option<[f32; 2]>,
    pen: Option<[f32; 2]>,
}

#[allow(
    clippy::float_cmp,
    clippy::many_single_char_names,
    reason = "only an exactly zero-length line is dropped; the Bézier weights' usual names"
)]
impl Flattened {
    fn move_to(&mut self, p: [f32; 2]) {
        self.close();
        self.start = Some(p);
        self.pen = Some(p);
    }

    fn line_to(&mut self, p: [f32; 2]) {
        let Some(from) = self.pen else {
            self.move_to(p);
            return;
        };
        if from != p {
            self.lines.push([from, p]);
        }
        self.pen = Some(p);
    }

    fn quad_to(&mut self, c: [f32; 2], p: [f32; 2]) {
        let from = self.pen.unwrap_or(c);
        for i in 1..=QUAD_LINES {
            let t = f32::from(i) / f32::from(QUAD_LINES);
            let u = 1.0 - t;
            let (a, b, d) = (u * u, 2.0 * u * t, t * t);
            self.line_to([a * from[0] + b * c[0] + d * p[0], a * from[1] + b * c[1] + d * p[1]]);
        }
    }

    fn cubic_to(&mut self, c0: [f32; 2], c1: [f32; 2], p: [f32; 2]) {
        let from = self.pen.unwrap_or(c0);
        for i in 1..=CUBIC_LINES {
            let t = f32::from(i) / f32::from(CUBIC_LINES);
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            self.line_to([
                a * from[0] + b * c0[0] + c * c1[0] + d * p[0],
                a * from[1] + b * c0[1] + c * c1[1] + d * p[1],
            ]);
        }
    }

    /// Closes the open contour back to its start, if any.
    fn close(&mut self) {
        if let (Some(start), Some(pen)) = (self.start, self.pen)
            && start != pen
        {
            self.lines.push([pen, start]);
        }
        self.pen = self.start;
    }
}
