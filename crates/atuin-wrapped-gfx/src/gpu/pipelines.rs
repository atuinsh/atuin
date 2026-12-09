//! The four render pipelines of the one scene pass and their bind group layouts (design 14).

use std::num::NonZeroU64;
use std::thread;

use super::GpuError;
use super::shader::{self, Pass};
use crate::spec::{Globals, Glyph, Piece, Shape};

/// The output: blending happens in linear light and the target stores sRGB bytes, as the
/// terminal shows them.
pub(super) const OUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
pub(super) const ATLAS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;
/// The collage's photos: greyscale as the JPEG stores it, sRGB-coded.
pub(super) const PHOTO_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;
/// Vertices of one instanced quad: a triangle strip from `@builtin(vertex_index)`.
pub(super) const QUAD_VERTICES: u32 = 4;
/// The one triangle of `vs_fullscreen`.
pub(super) const FULLSCREEN_VERTICES: u32 = 3;

impl Pass {
    const ALL: [Self; 4] = [Self::Bg, Self::Collage, Self::Shapes, Self::Text];

    const fn blend(self) -> Option<wgpu::BlendState> {
        match self {
            Self::Collage | Self::Shapes | Self::Text => {
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING)
            }
            Self::Bg => None,
        }
    }

    const fn topology(self) -> wgpu::PrimitiveTopology {
        match self {
            Self::Collage | Self::Shapes | Self::Text => wgpu::PrimitiveTopology::TriangleStrip,
            Self::Bg => wgpu::PrimitiveTopology::TriangleList,
        }
    }

    /// The per-instance vertex buffer's stride and attributes, if the pipeline reads one.
    const fn instances(self) -> Option<(u64, &'static [wgpu::VertexAttribute])> {
        match self {
            Self::Shapes => Some((size_of::<Shape>() as u64, &SHAPE_ATTRIBUTES)),
            Self::Text => Some((size_of::<Glyph>() as u64, &GLYPH_ATTRIBUTES)),
            Self::Collage => Some((size_of::<Piece>() as u64, &PIECE_ATTRIBUTES)),
            Self::Bg => None,
        }
    }
}

/// `Shape` as four `vec4f` attributes at locations 0..=3.
const SHAPE_ATTRIBUTES: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
    0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4
];
/// `Glyph` as five `vec4f` attributes at locations 0..=4.
const GLYPH_ATTRIBUTES: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
    0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4
];

/// `Piece` as eight `vec4f` attributes at locations 0..=7.
const PIECE_ATTRIBUTES: [wgpu::VertexAttribute; 8] = wgpu::vertex_attr_array![
    0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4,
    4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4
];

/// The bind group layouts every pass shares.
pub(super) struct Layouts {
    /// Group 0: `Globals`.
    pub globals: wgpu::BindGroupLayout,
    /// Group 1: the atlas, its sampler and the collage's photos.
    pub atlas: wgpu::BindGroupLayout,
}

pub(super) struct Pipelines {
    pub bg: wgpu::RenderPipeline,
    pub collage: wgpu::RenderPipeline,
    pub shapes: wgpu::RenderPipeline,
    pub text: wgpu::RenderPipeline,
    pub layouts: Layouts,
}

impl Pipelines {
    /// Compiles the three pipelines, each on its own thread: Metal compiles on the calling one.
    ///
    /// # Errors
    /// `Failed` when a compile thread can't start or panics; shader errors go to the device's
    /// error sink, where the self-test finds them.
    pub(super) fn new(device: &wgpu::Device) -> Result<Self, GpuError> {
        let layouts = Layouts::new(device);
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene"),
            bind_group_layouts: &[Some(&layouts.globals), Some(&layouts.atlas)],
            immediate_size: 0,
        });
        let [bg, collage, shapes, text] = compile_all(device, &layout)?;
        Ok(Self {
            bg,
            collage,
            shapes,
            text,
            layouts,
        })
    }
}

impl Layouts {
    fn new(device: &wgpu::Device) -> Self {
        let layout = |label: &str, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries,
            })
        };
        Self {
            globals: layout("globals", &[uniform::<Globals>(0)]),
            atlas: layout("atlas", &[
                texture(0, wgpu::TextureViewDimension::D2),
                sampler(1),
                texture(2, wgpu::TextureViewDimension::D2Array),
            ]),
        }
    }
}

/// A uniform of `T`, seen by both stages; the size check catches a WGSL struct that outgrew it.
const fn uniform<T>(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(size_of::<T>() as u64),
        },
        count: None,
    }
}

const fn texture(
    binding: u32,
    view_dimension: wgpu::TextureViewDimension,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension,
            multisampled: false,
        },
        count: None,
    }
}

const fn sampler(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

/// Every pipeline of `Pass::ALL`, in its order.
fn compile_all(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
) -> Result<[wgpu::RenderPipeline; 4], GpuError> {
    thread::scope(|scope| {
        let workers = Pass::ALL.map(|pass| {
            thread::Builder::new()
                .name(format!("awg-pipeline-{}", pass.label()))
                .spawn_scoped(scope, move || compile(device, layout, pass))
        });
        let mut compiled = Vec::with_capacity(workers.len());
        for worker in workers {
            let worker =
                worker.map_err(|err| GpuError::Failed(format!("a pipeline thread: {err}")))?;
            let pipeline = worker
                .join()
                .map_err(|_| GpuError::Failed("a pipeline thread panicked".to_owned()))?;
            compiled.push(pipeline?);
        }
        compiled.try_into().map_err(|_| GpuError::Failed("a pipeline was not compiled".to_owned()))
    })
}

fn compile(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    pass: Pass,
) -> Result<wgpu::RenderPipeline, GpuError> {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(pass.label()),
        source: wgpu::ShaderSource::Wgsl(shader::source(pass)?.into()),
    });
    let (vertex, fragment) = pass.entries();
    let instances = pass.instances().map(|(array_stride, attributes)| wgpu::VertexBufferLayout {
        array_stride,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes,
    });
    let buffers = if instances.is_some() {
        std::slice::from_ref(&instances)
    } else {
        &[]
    };
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(pass.label()),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some(vertex),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers,
        },
        primitive: wgpu::PrimitiveState {
            topology: pass.topology(),
            ..wgpu::PrimitiveState::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some(fragment),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: OUT_FORMAT,
                blend: pass.blend(),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    });
    Ok(pipeline)
}
