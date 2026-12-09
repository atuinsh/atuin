//! SVG paths: the subset the logo and the turtle use, parsed into `Path`s.
//!
//! Read: `<svg viewBox>`, nested `<g transform>`, `<path d fill transform>` and
//! `<circle cx cy r fill transform>`. Transforms are lists of `translate`, `scale` and `matrix`;
//! path data is `M L H V C S Q Z`, absolute or relative; fills are `#rrggbb`, `#rgb` or
//! `rgba(r,g,b,a)` (the alpha is dropped). Other tags are skipped.

use atuin_wrapped_film::wire::Rgb;

use super::{Affine, Path, Seg};
use crate::deflated::{Deflated, deflated};

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SvgPath {
    pub path: Path,
    pub transform: Affine,
    pub fill: Option<atuin_wrapped_film::wire::Rgb>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Svg {
    /// `[min x, min y, width, height]`, as SVG's `viewBox`.
    pub view_box: [f32; 4],
    pub paths: Vec<SvgPath>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SvgError {
    #[error("{0} at byte {1} of the SVG")]
    Syntax(&'static str, usize),
}

/// A path-data error: what is wrong and its byte offset in `d`.
type DataError = (&'static str, usize);

/// # Errors
/// `text` is not SVG this parser reads.
pub(crate) fn parse(text: &str) -> Result<Svg, SvgError> {
    let mut view_box = None;
    let mut groups = vec![Affine::IDENTITY];
    let mut paths = Vec::new();
    let mut at = 0;
    while let Some(open) = text.get(at..).and_then(|rest| rest.find('<')) {
        let start = at + open + 1;
        let len = text
            .get(start..)
            .and_then(|rest| rest.find('>'))
            .ok_or(SvgError::Syntax("a tag never closes", start))?;
        let tag = Tag {
            text: text.get(start..start + len).unwrap_or_default(),
            at: start,
        };
        at = start + len + 1;
        let parent = *groups.last().ok_or(SvgError::Syntax("a `</g>` closes no group", start))?;
        match tag.name() {
            "svg" => view_box = Some(tag.view_box()?),
            "g" if !tag.self_closing() => groups.push(tag.transform()?.then(parent)),
            "/g" => {
                groups.pop();
            }
            "path" => paths.push(path(&tag, parent)?),
            "circle" => paths.push(circle(&tag, parent)?),
            _ => {}
        }
    }
    if groups.len() != 1 {
        return Err(SvgError::Syntax("a `<g>` never closes", text.len()));
    }
    let view_box = view_box.ok_or(SvgError::Syntax("no `<svg>` tag", 0))?;
    Ok(Svg { view_box, paths })
}

pub(crate) const LOGO: Deflated = deflated!("assets/logo/logo.svg");
pub(crate) const TURTLE: Deflated = deflated!("assets/turtle/standing.svg");

fn path(tag: &Tag<'_>, parent: Affine) -> Result<SvgPath, SvgError> {
    let d = tag.attr("d").ok_or(SvgError::Syntax("a path has no `d`", tag.at))?;
    let path = path_data(d)
        .map_err(|(what, offset)| SvgError::Syntax(what, tag.value_at("d") + offset))?;
    Ok(SvgPath {
        path,
        transform: tag.transform()?.then(parent),
        fill: tag.fill()?,
    })
}

/// A circle as four cubics, each a quarter turn.
fn circle(tag: &Tag<'_>, parent: Affine) -> Result<SvgPath, SvgError> {
    /// How far a quarter turn's control points sit from its ends, in radii.
    const KAPPA: f32 = 0.552_284_8;
    let number = |name: &'static str| {
        let value = tag.attr(name).ok_or(SvgError::Syntax("a circle lacks cx, cy or r", tag.at))?;
        value
            .trim()
            .parse::<f32>()
            .map_err(|_| SvgError::Syntax("not a number", tag.value_at(name)))
    };
    let (cx, cy, r) = (number("cx")?, number("cy")?, number("r")?);
    let k = KAPPA * r;
    let segs = vec![
        Seg::MoveTo([cx + r, cy]),
        Seg::CubicTo([cx + r, cy + k], [cx + k, cy + r], [cx, cy + r]),
        Seg::CubicTo([cx - k, cy + r], [cx - r, cy + k], [cx - r, cy]),
        Seg::CubicTo([cx - r, cy - k], [cx - k, cy - r], [cx, cy - r]),
        Seg::CubicTo([cx + k, cy - r], [cx + r, cy - k], [cx + r, cy]),
        Seg::Close,
    ];
    Ok(SvgPath {
        path: Path { segs },
        transform: tag.transform()?.then(parent),
        fill: tag.fill()?,
    })
}

/// A tag's text between `<` and `>`, and where it starts in the document.
struct Tag<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Tag<'a> {
    /// `path`, `g`, `/g`, `svg`, `?xml`, ...
    fn name(&self) -> &'a str {
        let skip = usize::from(self.text.starts_with('/'));
        let end = self
            .text
            .get(skip..)
            .and_then(|rest| rest.find(|c: char| c.is_ascii_whitespace() || c == '/'))
            .map_or(self.text.len(), |end| end + skip);
        self.text.get(..end).unwrap_or_default()
    }

    fn self_closing(&self) -> bool {
        self.text.ends_with('/')
    }

    /// The value of `name="..."`, preceded by whitespace.
    fn attr(&self, name: &str) -> Option<&'a str> {
        let start = self.value_offset(name)?;
        let rest = self.text.get(start..)?;
        rest.get(..rest.find('"')?)
    }

    /// Where `name`'s value starts in the document, for error offsets.
    fn value_at(&self, name: &str) -> usize {
        self.at + self.value_offset(name).unwrap_or(0)
    }

    fn value_offset(&self, name: &str) -> Option<usize> {
        let key = format!("{name}=\"");
        self.text.match_indices(&key).find_map(|(at, _)| {
            let before = self.text.get(..at)?.chars().next_back()?;
            before.is_ascii_whitespace().then_some(at + key.len())
        })
    }

    fn view_box(&self) -> Result<[f32; 4], SvgError> {
        let bad = || SvgError::Syntax("`viewBox` is not four numbers", self.value_at("viewBox"));
        let Some(value) = self.attr("viewBox") else {
            return Err(SvgError::Syntax("`<svg>` has no `viewBox`", self.at));
        };
        let numbers: Vec<f32> =
            Numbers::new(value).collect::<Result<_, _>>().map_err(|()| bad())?;
        <[f32; 4]>::try_from(numbers).map_err(|_| bad())
    }

    /// The tag's `transform`, identity if it has none.
    #[allow(clippy::many_single_char_names, reason = "SVG's names for the matrix")]
    fn transform(&self) -> Result<Affine, SvgError> {
        let bad = || {
            SvgError::Syntax(
                "transform is not a list of translate, scale and matrix",
                self.value_at("transform"),
            )
        };
        let Some(value) = self.attr("transform") else {
            return Ok(Affine::IDENTITY);
        };
        let mut combined = Affine::IDENTITY;
        let mut rest = value.trim();
        while !rest.is_empty() {
            let (call, after) = rest.split_once(')').ok_or_else(bad)?;
            let (name, args) = call.split_once('(').ok_or_else(bad)?;
            let numbers: Vec<f32> =
                Numbers::new(args).collect::<Result<_, _>>().map_err(|()| bad())?;
            let step = match (name.trim(), numbers.as_slice()) {
                ("translate", &[x]) => Affine::translate(x, 0.0),
                ("translate", &[x, y]) => Affine::translate(x, y),
                ("scale", &[s]) => Affine::scale(s, s),
                ("scale", &[sx, sy]) => Affine::scale(sx, sy),
                ("matrix", &[a, b, c, d, e, f]) => Affine([a, b, c, d, e, f]),
                _ => return Err(bad()),
            };
            // SVG applies the rightmost transform of a list first.
            combined = step.then(combined);
            rest = after.trim_start_matches(|c: char| c == ',' || c.is_ascii_whitespace());
        }
        Ok(combined)
    }

    /// `None` without a fill or with `fill="none"`.
    fn fill(&self) -> Result<Option<Rgb>, SvgError> {
        let bad = || {
            SvgError::Syntax("fill is not #rrggbb, #rgb or rgba(r,g,b,a)", self.value_at("fill"))
        };
        let Some(value) = self.attr("fill") else {
            return Ok(None);
        };
        if value == "none" {
            return Ok(None);
        }
        if let Some(hex) = value.strip_prefix('#') {
            return hex_fill(hex).map(Some).ok_or_else(bad);
        }
        let inner =
            value.strip_prefix("rgba(").and_then(|v| v.strip_suffix(')')).ok_or_else(bad)?;
        let channels: Vec<u8> = inner
            .split(',')
            .take(3)
            .map(|part| part.trim().parse::<u8>())
            .collect::<Result<_, _>>()
            .map_err(|_| bad())?;
        let rgb = <[u8; 3]>::try_from(channels).map_err(|_| bad())?;
        Ok(Some(Rgb(rgb)))
    }
}

/// `rrggbb`, or `rgb` with each digit doubled.
fn hex_fill(hex: &str) -> Option<Rgb> {
    let rgb = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some(Rgb::hex(rgb)),
        3 => {
            let digits = [rgb >> 8, (rgb >> 4) & 0xf, rgb & 0xf];
            let [r, g, b] = digits.map(|digit| digit * 0x11);
            Some(Rgb::hex((r << 16) | (g << 8) | b))
        }
        _ => None,
    }
}

fn path_data(d: &str) -> Result<Path, DataError> {
    let mut data = PathData::default();
    let mut numbers = Numbers::new(d);
    let mut command = None;
    loop {
        numbers.skip_separators();
        let Some(next) = numbers.peek() else {
            return Ok(data.path);
        };
        if next.is_ascii_alphabetic() {
            numbers.bump();
            command = Some(next);
            if next.eq_ignore_ascii_case(&'z') {
                data.close();
            }
            continue;
        }
        let at = numbers.at;
        let Some(command) = command.as_mut() else {
            return Err(("coordinates before any command", at));
        };
        let relative = command.is_ascii_lowercase();
        match command.to_ascii_uppercase() {
            'M' => {
                data.move_to(numbers.pair(at)?, relative);
                // Pairs after a moveto are linetos.
                *command = if relative {
                    'l'
                } else {
                    'L'
                };
            }
            'L' => data.line_to(numbers.pair(at)?, relative),
            'H' => {
                let x = numbers.one(at)?;
                let [px, py] = data.pen;
                data.line_to(
                    [
                        if relative {
                            px + x
                        } else {
                            x
                        },
                        py,
                    ],
                    false,
                );
            }
            'V' => {
                let y = numbers.one(at)?;
                let [px, py] = data.pen;
                data.line_to(
                    [
                        px,
                        if relative {
                            py + y
                        } else {
                            y
                        },
                    ],
                    false,
                );
            }
            'C' => {
                let (c0, c1, p) = (numbers.pair(at)?, numbers.pair(at)?, numbers.pair(at)?);
                data.cubic_to(c0, c1, p, relative);
            }
            'S' => {
                let (c1, p) = (numbers.pair(at)?, numbers.pair(at)?);
                data.smooth_cubic_to(c1, p, relative);
            }
            'Q' => {
                let (c, p) = (numbers.pair(at)?, numbers.pair(at)?);
                data.quad_to(c, p, relative);
            }
            _ => return Err(("a path command other than M L H V C S Q Z", at)),
        }
    }
}

/// Segments so far, the current point and the subpath's start.
#[derive(Default)]
struct PathData {
    path: Path,
    pen: [f32; 2],
    start: [f32; 2],
    /// The last segment's second control point if it was a cubic, which `S` mirrors.
    cubic_tail: Option<[f32; 2]>,
}

impl PathData {
    const fn resolve(&self, p: [f32; 2], relative: bool) -> [f32; 2] {
        if relative {
            [self.pen[0] + p[0], self.pen[1] + p[1]]
        } else {
            p
        }
    }

    fn move_to(&mut self, p: [f32; 2], relative: bool) {
        let p = self.resolve(p, relative);
        self.path.segs.push(Seg::MoveTo(p));
        self.pen = p;
        self.start = p;
        self.cubic_tail = None;
    }

    fn line_to(&mut self, p: [f32; 2], relative: bool) {
        let p = self.resolve(p, relative);
        self.path.segs.push(Seg::LineTo(p));
        self.pen = p;
        self.cubic_tail = None;
    }

    fn quad_to(&mut self, c: [f32; 2], p: [f32; 2], relative: bool) {
        let (c, p) = (self.resolve(c, relative), self.resolve(p, relative));
        self.path.segs.push(Seg::QuadTo(c, p));
        self.pen = p;
        self.cubic_tail = None;
    }

    fn cubic_to(&mut self, c0: [f32; 2], c1: [f32; 2], p: [f32; 2], relative: bool) {
        let c0 = self.resolve(c0, relative);
        self.cubic(c0, c1, p, relative);
    }

    /// A cubic whose first control point mirrors the last cubic's second about the pen, or is
    /// the pen after anything else.
    fn smooth_cubic_to(&mut self, c1: [f32; 2], p: [f32; 2], relative: bool) {
        let [x, y] = self.pen;
        let c0 = self.cubic_tail.map_or(self.pen, |[cx, cy]| [2.0 * x - cx, 2.0 * y - cy]);
        self.cubic(c0, c1, p, relative);
    }

    /// A cubic from the pen through `c0`, already absolute, and `c1` to `p`.
    fn cubic(&mut self, c0: [f32; 2], c1: [f32; 2], p: [f32; 2], relative: bool) {
        let (c1, p) = (self.resolve(c1, relative), self.resolve(p, relative));
        self.path.segs.push(Seg::CubicTo(c0, c1, p));
        self.pen = p;
        self.cubic_tail = Some(c1);
    }

    fn close(&mut self) {
        self.path.segs.push(Seg::Close);
        self.pen = self.start;
        self.cubic_tail = None;
    }
}

/// SVG numbers separated by commas, spaces, or a sign or second `.` that starts the next one.
struct Numbers<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Numbers<'a> {
    const fn new(text: &'a str) -> Self {
        Self { text, at: 0 }
    }

    fn byte(&self, at: usize) -> Option<u8> {
        self.text.as_bytes().get(at).copied()
    }

    fn peek(&self) -> Option<char> {
        self.byte(self.at).map(char::from)
    }

    const fn bump(&mut self) {
        self.at += 1;
    }

    fn skip_separators(&mut self) {
        while self.byte(self.at).is_some_and(|b| b == b',' || b.is_ascii_whitespace()) {
            self.at += 1;
        }
    }

    fn number(&mut self) -> Result<f32, ()> {
        self.skip_separators();
        let start = self.at;
        self.sign();
        self.digits();
        if self.byte(self.at) == Some(b'.') {
            self.at += 1;
            self.digits();
        }
        if matches!(self.byte(self.at), Some(b'e' | b'E')) {
            self.at += 1;
            self.sign();
            self.digits();
        }
        let text = self.text.get(start..self.at).unwrap_or_default();
        text.parse().map_err(|_| ())
    }

    /// One number of path data starting at `at`.
    fn one(&mut self, at: usize) -> Result<f32, DataError> {
        self.number().map_err(|()| ("not a number", at))
    }

    fn pair(&mut self, at: usize) -> Result<[f32; 2], DataError> {
        Ok([self.one(at)?, self.one(at)?])
    }

    fn sign(&mut self) {
        if matches!(self.byte(self.at), Some(b'-' | b'+')) {
            self.at += 1;
        }
    }

    fn digits(&mut self) {
        while self.byte(self.at).is_some_and(|b| b.is_ascii_digit()) {
            self.at += 1;
        }
    }
}

impl Iterator for Numbers<'_> {
    type Item = Result<f32, ()>;

    fn next(&mut self) -> Option<Self::Item> {
        self.skip_separators();
        self.peek()?;
        Some(self.number())
    }
}
