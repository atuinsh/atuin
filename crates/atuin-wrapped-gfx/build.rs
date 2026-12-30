//! Writes into `OUT_DIR`, deflated: the bundled faces' glyphs for `src/vector/font.rs`, and
//! every SVG under `assets` and WGSL under `src/gpu/shaders` at its own path with `.deflate`
//! added, for `deflated!`.
//!
//! A face's records are its units per em (`u16`), then per covered char: the char (`u32`), its
//! advance (`u16`), its verb count (`u16`) and verbs (`M`, `L`, `Q`, `Z`), then the verbs'
//! points as `i16` x and y deltas from the glyph's last point, starting at the origin. Points
//! are in half font units: TrueType points are whole units and an implied on-curve point is the
//! midpoint of two, so every value the font draws is exact. All little-endian.
#![warn(clippy::pedantic, clippy::nursery)]

#[path = "src/vector/coverage.rs"]
#[allow(clippy::redundant_pub_crate, reason = "the crate's own `pub(crate)`, as lib.rs allows")]
mod coverage;

use std::error::Error;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::DeflateEncoder;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider as _};

type BuildResult<T = ()> = Result<T, Box<dyn Error>>;

fn main() -> BuildResult {
    println!("cargo:rerun-if-changed=src/vector/coverage.rs");
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rerun-if-changed=src/gpu/shaders");
    #[allow(clippy::disallowed_methods, reason = "a build script cannot use atuin_common::env")]
    let out = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("cargo sets OUT_DIR")?);
    for weight in ["Regular", "Bold"] {
        let ttf = format!("assets/fonts/AtuinDemoMono-{weight}.subset.ttf");
        let records = bake(&fs::read(&ttf)?).map_err(|err| format!("{ttf}: {err}"))?;
        deflate(&records, &out.join(format!("glyphs/{}.deflate", weight.to_lowercase())))?;
    }
    deflate_all(Path::new("assets"), "svg", &out)?;
    deflate_all(Path::new("src/gpu/shaders"), "wgsl", &out)
}

/// Deflates every `*.{extension}` under `dir` to its own path under `out`, plus `.deflate`.
fn deflate_all(dir: &Path, extension: &str, out: &Path) -> BuildResult {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            deflate_all(&path, extension, out)?;
        } else if path.extension().is_some_and(|ext| ext == extension) {
            let mut to = out.join(&path).into_os_string();
            to.push(".deflate");
            deflate(&fs::read(&path)?, Path::new(&to))?;
        }
    }
    Ok(())
}

/// The face's records: see the module doc.
fn bake(ttf: &[u8]) -> BuildResult<Vec<u8>> {
    let face = FontRef::new(ttf)?;
    let units_per_em = face.metrics(Size::unscaled(), LocationRef::default()).units_per_em;
    let mut records = units_per_em.to_le_bytes().to_vec();
    let charmap = face.charmap();
    for c in coverage::COVERAGE.into_iter().flatten() {
        let Some(id) = charmap.map(c) else {
            continue;
        };
        let record = glyph(&face, id).map_err(|err| format!("{c:?}: {err}"))?;
        records.extend(u32::from(c).to_le_bytes());
        records.extend(record);
    }
    Ok(records)
}

/// Glyph `id`'s record after its char: its advance, verbs and points.
fn glyph(face: &FontRef<'_>, id: GlyphId) -> BuildResult<Vec<u8>> {
    let mut outline = Outline::default();
    // In font units, unhinted: the atlas scales the outline itself.
    let at = DrawSettings::unhinted(Size::unscaled(), LocationRef::default());
    face.outline_glyphs().get(id).ok_or("no outline")?.draw(at, &mut outline)?;
    if outline.verbs.contains(&b'C') {
        return Err("a cubic, which the records do not hold".into());
    }
    let metrics = face.glyph_metrics(Size::unscaled(), LocationRef::default());
    let advance = metrics.advance_width(id).ok_or("no advance")?;
    let mut record = u16::try_from(whole(advance)?)?.to_le_bytes().to_vec();
    record.extend(u16::try_from(outline.verbs.len())?.to_le_bytes());
    record.extend(&outline.verbs);
    let mut last = [0; 2];
    for point in outline.points {
        for (axis, value) in point.into_iter().enumerate() {
            let half = whole(2.0 * value)?;
            // The reader sums the deltas in i16.
            i16::try_from(half)?;
            record.extend(i16::try_from(half - last[axis])?.to_le_bytes());
            last[axis] = half;
        }
    }
    Ok(record)
}

/// `value` as an integer, if it is one.
#[allow(clippy::cast_possible_truncation, reason = "checked whole and in range before the cast")]
fn whole(value: f32) -> BuildResult<i32> {
    if value.fract() != 0.0 || value.abs() > 65_536.0 {
        return Err(format!("{value} is not a small whole number").into());
    }
    Ok(value as i32)
}

fn deflate(bytes: &[u8], to: &Path) -> BuildResult {
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(bytes)?;
    fs::write(to, encoder.finish()?)?;
    Ok(())
}

/// A glyph's outline as skrifa draws it: a verb each call, and the call's points.
#[derive(Default)]
struct Outline {
    verbs: Vec<u8>,
    points: Vec<[f32; 2]>,
}

impl OutlinePen for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.verbs.push(b'M');
        self.points.push([x, y]);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.verbs.push(b'L');
        self.points.push([x, y]);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.verbs.push(b'Q');
        self.points.extend([[x1, y1], [x, y]]);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.verbs.push(b'C');
        self.points.extend([[x1, y1], [x2, y2], [x, y]]);
    }

    fn close(&mut self) {
        self.verbs.push(b'Z');
    }
}
