//! Everything sized to one render size: the output and its readback buffer.

use super::Shared;
use super::pipelines::OUT_FORMAT;
use crate::size::PixelSize;

pub(super) struct Targets {
    pub size: PixelSize,
    pub out: wgpu::Texture,
    pub out_view: wgpu::TextureView,
    /// `MAP_READ`, `padded_bpr * height` bytes.
    pub readback: wgpu::Buffer,
    pub padded_bpr: u32,
}

impl Targets {
    pub(super) fn new(shared: &Shared, size: PixelSize) -> Self {
        let device = &shared.device.device;
        let (width, height) = (u32::from(size.width().get()), u32::from(size.height().get()));
        let out = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("out"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OUT_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let out_view = out.create_view(&wgpu::TextureViewDescriptor::default());
        let padded_bpr = padded_bytes_per_row(size.width().get());
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(padded_bpr) * u64::from(height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            size,
            out,
            out_view,
            readback,
            padded_bpr,
        }
    }
}

/// Bytes per row of a copy into a buffer: `width * 4` rounded up to wgpu's 256-byte rule.
pub(super) const fn padded_bytes_per_row(width: u16) -> u32 {
    (width as u32 * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
}
