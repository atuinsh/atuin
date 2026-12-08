//! Start-up: the device and pipelines beside the atlas, then its and the collage photos' upload
//! and the self-test (design 04 §4.2).

use std::sync::Arc;
use std::thread;
use std::time::Instant;

use super::open::{self, OpenDevice};
use super::pipelines::{ATLAS_FORMAT, PHOTO_FORMAT, Pipelines};
use super::{Gpu, GpuError, GpuInfo, GpuOptions, MAX_TEXTURE_DIMENSION, Shared, selftest};
use crate::atlas::{Atlas, AtlasError};
use crate::look::collage::assets::{PHOTO_SIDE, Photos};
use crate::num::usize_from;

/// Opens the device and compiles the pipelines while `atlas` runs on its own thread, then
/// uploads the atlas and runs the self-test, checking `options.deadline` after each step.
pub(super) fn start(
    options: GpuOptions,
    atlas: impl FnOnce() -> Result<Atlas, AtlasError> + Send,
) -> Result<Gpu, GpuError> {
    let started = Instant::now();
    let (device, atlas) = thread::scope(|scope| {
        let atlas = thread::Builder::new().name("awg-atlas".to_owned()).spawn_scoped(scope, atlas);
        let device = open_and_compile(&options, started);
        let atlas = match atlas {
            Ok(worker) => {
                worker.join().map_err(|_| GpuError::Failed("the atlas thread panicked".to_owned()))
            }
            Err(err) => Err(GpuError::Failed(format!("the atlas thread: {err}"))),
        };
        (device, atlas)
    });
    let (device, info, pipelines) = device?;
    let atlas = atlas??;
    within_deadline(&options, started)?;
    let gpu = Gpu {
        shared: share(device, pipelines, &atlas)?,
        atlas: atlas.layout,
        info,
    };
    within_deadline(&options, started)?;
    selftest::run(&mut gpu.renderer(), selftest::want())?;
    within_deadline(&options, started)?;
    Ok(gpu)
}

fn open_and_compile(
    options: &GpuOptions,
    started: Instant,
) -> Result<(OpenDevice, GpuInfo, Pipelines), GpuError> {
    let (device, info) = open::open(options)?;
    within_deadline(options, started)?;
    let pipelines = Pipelines::new(&device.device)?;
    within_deadline(options, started)?;
    Ok((device, info, pipelines))
}

fn within_deadline(options: &GpuOptions, started: Instant) -> Result<(), GpuError> {
    if Instant::now() > options.deadline {
        return Err(GpuError::Slow {
            elapsed: started.elapsed(),
        });
    }
    Ok(())
}

/// Uploads the atlas and makes what every renderer shares.
fn share(device: OpenDevice, pipelines: Pipelines, atlas: &Atlas) -> Result<Shared, GpuError> {
    let (width, height) = (atlas.layout.width, atlas.layout.height);
    if !(1..=MAX_TEXTURE_DIMENSION).contains(&width)
        || !(1..=MAX_TEXTURE_DIMENSION).contains(&height)
    {
        return Err(GpuError::Failed(format!(
            "a {width}x{height} atlas does not fit a {MAX_TEXTURE_DIMENSION} px texture"
        )));
    }
    let texels = usize_from(width) * usize_from(height);
    if atlas.texels.len() != texels {
        return Err(GpuError::Failed(format!(
            "the atlas has {} texels for {width}x{height}",
            atlas.texels.len()
        )));
    }
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let texture = device.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("atlas"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: ATLAS_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    device.queue.write_texture(
        texture.as_image_copy(),
        &atlas.texels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width),
            rows_per_image: None,
        },
        size,
    );
    let sampler = device.device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("linear clamp"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        ..wgpu::SamplerDescriptor::default()
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let photos = photo_array(&device, &atlas.photos)?;
    let atlas_group = device.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("atlas"),
        layout: &pipelines.layouts.atlas,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&photos),
            },
        ],
    });
    Ok(Shared {
        device,
        pipelines: Arc::new(pipelines),
        atlas_group,
    })
}

/// The collage's photos as one array layer each; one blank layer when there are none, since
/// the binding needs a texture.
fn photo_array(device: &OpenDevice, photos: &Photos) -> Result<wgpu::TextureView, GpuError> {
    let layer = usize_from(PHOTO_SIDE) * usize_from(PHOTO_SIDE);
    if photos.texels.len() != layer * usize_from(photos.layers) {
        return Err(GpuError::Failed(format!(
            "the collage has {} photo texels for {} layers",
            photos.texels.len(),
            photos.layers
        )));
    }
    let blank;
    let (layers, texels) = if photos.layers == 0 {
        blank = vec![0_u8; layer];
        (1, &blank[..])
    } else {
        (photos.layers, &photos.texels[..])
    };
    let size = wgpu::Extent3d {
        width: PHOTO_SIDE,
        height: PHOTO_SIDE,
        depth_or_array_layers: layers,
    };
    let texture = device.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("collage photos"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: PHOTO_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2Array),
    });
    device.queue.write_texture(
        texture.as_image_copy(),
        texels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(PHOTO_SIDE),
            rows_per_image: Some(PHOTO_SIDE),
        },
        size,
    );
    Ok(texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..wgpu::TextureViewDescriptor::default()
    }))
}
