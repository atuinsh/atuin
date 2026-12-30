//! The per-renderer uniform and instance buffers, allocated at the caps once: each instance
//! buffer holds the current layer's marks, then the leaving layer's.

use super::pipelines::Layouts;
use crate::spec::{FrameSpec, Glyph, MAX_GLYPHS, MAX_PIECES, MAX_SHAPES, Piece, Shape};

/// What a frame draws after the caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Drawn {
    pub shapes: u32,
    pub glyphs: u32,
    pub pieces: u32,
    /// A layer asked for more than a cap.
    pub truncated: bool,
}

pub(super) struct Buffers {
    globals: wgpu::Buffer,
    pub shapes: wgpu::Buffer,
    pub glyphs: wgpu::Buffer,
    pub pieces: wgpu::Buffer,
    /// Group 0: the globals.
    pub group: wgpu::BindGroup,
    /// Both layers' instances, reused across frames.
    staged_shapes: Vec<Shape>,
    staged_glyphs: Vec<Glyph>,
    staged_pieces: Vec<Piece>,
}

impl Buffers {
    pub(super) fn new(device: &wgpu::Device, layouts: &Layouts) -> Self {
        let globals = buffer(device, "globals", size_of::<crate::spec::Globals>(), true);
        let shapes = buffer(device, "shapes", size_of::<Shape>() * MAX_SHAPES * 2, false);
        let glyphs = buffer(device, "glyphs", size_of::<Glyph>() * MAX_GLYPHS * 2, false);
        let pieces = buffer(device, "pieces", size_of::<Piece>() * MAX_PIECES * 2, false);
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals"),
            layout: &layouts.globals,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals.as_entire_binding(),
            }],
        });
        Self {
            globals,
            shapes,
            glyphs,
            pieces,
            group,
            staged_shapes: Vec::new(),
            staged_glyphs: Vec::new(),
            staged_pieces: Vec::new(),
        }
    }

    /// Writes `spec`, each layer cut to the caps: the look already caps, so this is a backstop.
    pub(super) fn write(&mut self, queue: &wgpu::Queue, spec: &FrameSpec) -> Drawn {
        let layers = [Some(&spec.current), spec.leaving.as_ref()];
        let shapes = staged(&mut self.staged_shapes, layers.map(|l| l.map(|l| &l.shapes[..])));
        let glyphs = staged(&mut self.staged_glyphs, layers.map(|l| l.map(|l| &l.glyphs[..])));
        let pieces = staged(&mut self.staged_pieces, layers.map(|l| l.map(|l| &l.pieces[..])));
        let mut globals = spec.globals;
        globals.counts = [shapes.current, glyphs.current, pieces.current, 0];
        queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&globals));
        if !self.staged_shapes.is_empty() {
            queue.write_buffer(&self.shapes, 0, bytemuck::cast_slice(&self.staged_shapes));
        }
        if !self.staged_glyphs.is_empty() {
            queue.write_buffer(&self.glyphs, 0, bytemuck::cast_slice(&self.staged_glyphs));
        }
        if !self.staged_pieces.is_empty() {
            queue.write_buffer(&self.pieces, 0, bytemuck::cast_slice(&self.staged_pieces));
        }
        Drawn {
            shapes: count(self.staged_shapes.len()),
            glyphs: count(self.staged_glyphs.len()),
            pieces: count(self.staged_pieces.len()),
            truncated: shapes.truncated || glyphs.truncated || pieces.truncated,
        }
    }
}

/// How one kind of instance was staged.
struct Staged {
    /// The current layer's, which come first.
    current: u32,
    truncated: bool,
}

/// `layers` into `into`, each cut to `T`'s cap.
fn staged<T: Copy + Capped>(into: &mut Vec<T>, layers: [Option<&[T]>; 2]) -> Staged {
    into.clear();
    let mut truncated = false;
    let mut current = 0;
    for (index, layer) in layers.into_iter().enumerate() {
        let items = layer.unwrap_or_default();
        let kept = items.get(..T::CAP).unwrap_or(items);
        truncated |= kept.len() < items.len();
        into.extend_from_slice(kept);
        if index == 0 {
            current = count(kept.len());
        }
    }
    Staged { current, truncated }
}

trait Capped {
    const CAP: usize;
}

impl Capped for Shape {
    const CAP: usize = MAX_SHAPES;
}

impl Capped for Glyph {
    const CAP: usize = MAX_GLYPHS;
}

impl Capped for Piece {
    const CAP: usize = MAX_PIECES;
}

fn buffer(device: &wgpu::Device, label: &str, bytes: usize, uniform: bool) -> wgpu::Buffer {
    let usage = if uniform {
        wgpu::BufferUsages::UNIFORM
    } else {
        wgpu::BufferUsages::VERTEX
    };
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: bytes as u64,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// A length cut to a cap, which fits a `u32`.
fn count(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}
