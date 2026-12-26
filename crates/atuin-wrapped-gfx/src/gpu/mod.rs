//! The renderer: wgpu on Metal or Vulkan, offscreen, one readback per frame (design 04).
//!
//! `start` opens the device and compiles the pipelines on the calling thread while the atlas
//! builds on its own, then uploads the atlas and renders the self-test. Each `Renderer` owns its
//! uniform and instance buffers (`upload`) and its size-dependent targets (`targets`); the
//! device, pipelines and atlas are shared through `Gpu`. wgpu exists on unix only: elsewhere
//! `start` declines with `NoAdapter`.

#[cfg(unix)]
mod open;
#[cfg(unix)]
mod pipelines;
#[cfg(unix)]
mod render;
#[cfg(unix)]
mod selftest;
pub(crate) mod shader;
#[cfg(unix)]
mod startup;
#[cfg(unix)]
mod targets;
#[cfg(unix)]
mod upload;

use std::sync::Arc;
use std::time::{Duration, Instant};

use atuin_wrapped_film::wire::DeclineReason;

use crate::atlas::{Atlas, AtlasError, AtlasLayout};
use crate::deflated::InflateError;
use crate::pixels::Pixels;
use crate::size::PixelSize;
use crate::spec::FrameSpec;

/// Threads that compile pipelines, one per pipeline: Metal compiles each on its calling thread.
const PIPELINE_THREADS: usize = 4;
/// The longest a frame may take from submit to mapped readback.
const READBACK_TIMEOUT: Duration = Duration::from_secs(2);
/// The texture side the device must allow, so the longest side a frame may have: the atlas is
/// 2048x4096 and 2560x1600 renders need more than the downlevel default of 2048.
pub(crate) const MAX_TEXTURE_DIMENSION: u32 = 4096;

/// What `ready.gpu` says, and the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GpuInfo {
    /// The adapter's name.
    pub name: String,
    /// `"Metal"` or `"Vulkan"`.
    pub backend: &'static str,
    pub software: bool,
}

impl GpuInfo {
    /// `"Apple M5 Pro (Metal)"`.
    pub(crate) fn label(&self) -> String {
        format!("{} ({})", self.name, self.backend)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GpuOptions {
    /// Fail `Slow` past this instant (design 04 §4.2: 1000 ms from spawn).
    pub deadline: Instant,
    /// Accept a software rasterizer (record --software, CI).
    pub allow_software: bool,
    /// `ATUIN_WRAPPED_GFX_DEBUG=gpu`: wgpu's validation layers.
    pub debug: bool,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum GpuError {
    #[error("no Metal or Vulkan adapter")]
    NoAdapter,
    #[error("{name} is a software rasterizer")]
    Software {
        name: String,
    },
    #[error("the GPU was not ready after {elapsed:?}")]
    Slow {
        elapsed: Duration,
    },
    #[error("the GPU failed: {0}")]
    Failed(String),
    #[error("the self-test read {got:?} where {want:?} was due")]
    SelfTest {
        got: [u8; 4],
        want: [u8; 4],
    },
    #[error(transparent)]
    Atlas(#[from] AtlasError),
    #[error(transparent)]
    Shader(#[from] InflateError),
}

impl GpuError {
    /// The `declined` reason (design 03 §3.7).
    pub(crate) const fn reason(&self) -> DeclineReason {
        match self {
            Self::NoAdapter => DeclineReason::NoGpu,
            Self::Software { .. } => DeclineReason::SoftwareGpu,
            Self::Slow { .. } => DeclineReason::GpuSlow,
            Self::Failed(_) | Self::SelfTest { .. } | Self::Atlas(_) | Self::Shader(_) => {
                DeclineReason::GpuFailed
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RenderError {
    #[error("the frame took more than {0:?}")]
    Timeout(Duration),
    #[error("the GPU failed: {0}")]
    Device(String),
}

/// The device, its queue, the pipelines and the atlas: shared by every renderer.
#[derive(Clone)]
pub(crate) struct Gpu {
    atlas: Arc<AtlasLayout>,
    info: GpuInfo,
    #[cfg(unix)]
    shared: Shared,
}

/// What every renderer of one device shares.
#[cfg(unix)]
#[derive(Clone)]
struct Shared {
    device: open::OpenDevice,
    pipelines: Arc<pipelines::Pipelines>,
    /// Group 1: the atlas texture, its sampler and the collage's photos.
    atlas_group: wgpu::BindGroup,
}

/// Opens the GPU, builds the atlas and the pipelines in parallel, runs the self-test.
///
/// # Errors
/// Any check of design 04 §4.2.
pub(crate) fn start(options: GpuOptions) -> Result<Gpu, GpuError> {
    start_with(options, || crate::atlas::build(atlas_threads()))
}

/// [`start`] with the atlas from `atlas`, which runs beside the device's start-up.
///
/// # Errors
/// Any check of design 04 §4.2, or what `atlas` returns.
#[cfg(unix)]
pub(crate) fn start_with(
    options: GpuOptions,
    atlas: impl FnOnce() -> Result<Atlas, AtlasError> + Send,
) -> Result<Gpu, GpuError> {
    startup::start(options, atlas)
}

/// [`start`] with the atlas from `atlas`; without wgpu there is no adapter.
///
/// # Errors
/// Always [`GpuError::NoAdapter`].
#[cfg(not(unix))]
pub(crate) fn start_with(
    _options: GpuOptions,
    _atlas: impl FnOnce() -> Result<Atlas, AtlasError> + Send,
) -> Result<Gpu, GpuError> {
    Err(GpuError::NoAdapter)
}

/// Cores left for the atlas once the pipelines have theirs, at least 1.
fn atlas_threads() -> std::num::NonZeroUsize {
    std::thread::available_parallelism()
        .ok()
        .and_then(|cores| std::num::NonZeroUsize::new(cores.get().saturating_sub(PIPELINE_THREADS)))
        .unwrap_or(std::num::NonZeroUsize::MIN)
}

impl Gpu {
    pub(crate) const fn info(&self) -> &GpuInfo {
        &self.info
    }

    pub(crate) fn atlas(&self) -> Arc<AtlasLayout> {
        Arc::clone(&self.atlas)
    }

    /// A renderer with its own targets and buffers.
    pub(crate) fn renderer(&self) -> Renderer {
        Renderer {
            #[cfg(unix)]
            frame: render::Frame::new(&self.shared),
            gpu: self.clone(),
            out: Vec::new(),
        }
    }
}

pub(crate) struct Renderer {
    gpu: Gpu,
    #[cfg(unix)]
    frame: render::Frame,
    /// The last frame, tight RGBA8, reused across frames.
    out: Vec<u8>,
}

impl Renderer {
    /// Renders `spec` at `size` and reads it back; the pixels stay valid until the next call.
    ///
    /// # Errors
    /// The GPU recorded an error, lost the device, or the readback timed out.
    pub(crate) fn render(
        &mut self,
        spec: &FrameSpec,
        size: PixelSize,
    ) -> Result<Pixels<'_>, RenderError> {
        self.draw(spec, size)?;
        Pixels::new(size, &self.out).ok_or_else(|| {
            RenderError::Device(format!(
                "read back {} bytes for a {}x{} frame",
                self.out.len(),
                size.width(),
                size.height()
            ))
        })
    }

    #[cfg(not(unix))]
    #[expect(
        clippy::unused_self,
        clippy::needless_pass_by_ref_mut,
        reason = "the unix draw's signature"
    )]
    fn draw(&mut self, _spec: &FrameSpec, _size: PixelSize) -> Result<(), RenderError> {
        Err(RenderError::Device("wgpu is unix-only".to_owned()))
    }
}
