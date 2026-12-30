//! Opening the device: the adapter, its checks and the error sink (design 04 §4.1-§4.2).

use std::sync::Arc;

use parking_lot::Mutex;

use super::{GpuError, GpuInfo, GpuOptions, MAX_TEXTURE_DIMENSION};

/// Set in code, never from `WGPU_BACKEND`, so a stray `gl` can't pick GL.
#[cfg(target_os = "macos")]
const BACKEND: (wgpu::Backends, &str) = (wgpu::Backends::METAL, "Metal");
#[cfg(not(target_os = "macos"))]
const BACKEND: (wgpu::Backends, &str) = (wgpu::Backends::VULKAN, "Vulkan");

/// Lowercased names of software rasterizers that some drivers report as a real GPU type.
const SOFTWARE_NAMES: [&str; 4] = ["llvmpipe", "lavapipe", "softpipe", "swiftshader"];

/// The first error wgpu reported outside a call: validation, out of memory, a lost device.
///
/// wgpu's default handler panics, which must never happen with the terminal in the alternate
/// screen, so both callbacks record here instead.
#[derive(Clone, Default)]
pub(super) struct ErrorSink(Arc<Mutex<Option<String>>>);

impl ErrorSink {
    fn record(&self, error: String) {
        self.0.lock().get_or_insert(error);
    }

    /// The first recorded error, if any; it stays recorded, as the device can't be trusted after.
    pub(super) fn error(&self) -> Option<String> {
        self.0.lock().clone()
    }
}

/// A device, its queue and where its errors go.
#[derive(Clone)]
pub(super) struct OpenDevice {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub sink: ErrorSink,
}

/// Opens the low-power Metal or Vulkan adapter, offscreen.
///
/// # Errors
/// `NoAdapter`; `Software` unless `options.allow_software`; `Failed` for an adapter below
/// [`MAX_TEXTURE_DIMENSION`] or a refused device.
pub(super) fn open(options: &GpuOptions) -> Result<(OpenDevice, GpuInfo), GpuError> {
    let (backends, backend) = BACKEND;
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = backends;
    descriptor.flags = if options.debug {
        wgpu::InstanceFlags::debugging()
    } else {
        wgpu::InstanceFlags::empty()
    };
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        // the integrated GPU: waking a discrete one costs power and up to seconds on hybrid laptops
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .map_err(|err| {
        tracing::warn!(%err, "no {backend} adapter");
        GpuError::NoAdapter
    })?;
    let adapter_info = adapter.get_info();
    let software = is_software(adapter_info.device_type, &adapter_info.name);
    if software && !options.allow_software {
        return Err(GpuError::Software {
            name: adapter_info.name,
        });
    }
    let max_side = adapter.limits().max_texture_dimension_2d;
    if max_side < MAX_TEXTURE_DIMENSION {
        return Err(GpuError::Failed(format!(
            "{} allows textures up to {max_side} px, below {MAX_TEXTURE_DIMENSION}",
            adapter_info.name
        )));
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("atuin-wrapped-gfx"),
        required_limits: wgpu::Limits {
            max_texture_dimension_2d: MAX_TEXTURE_DIMENSION,
            ..wgpu::Limits::downlevel_defaults()
        },
        ..Default::default()
    }))
    .map_err(|err| GpuError::Failed(format!("{} refused a device: {err}", adapter_info.name)))?;
    let sink = ErrorSink::default();
    device.on_uncaptured_error(Arc::new({
        let sink = sink.clone();
        move |err: wgpu::Error| sink.record(err.to_string())
    }));
    device.set_device_lost_callback({
        let sink = sink.clone();
        move |reason, message| sink.record(format!("the device was lost ({reason:?}): {message}"))
    });
    let info = GpuInfo {
        name: adapter_info.name,
        backend,
        software,
    };
    Ok((
        OpenDevice {
            device,
            queue,
            sink,
        },
        info,
    ))
}

/// Whether the adapter rasterizes on the CPU: its type says so, or its name is a known one
/// (wgpu-hal reports Vulkan's `PHYSICAL_DEVICE_TYPE_CPU` as `Cpu`, not every driver sets it).
fn is_software(device_type: wgpu::DeviceType, name: &str) -> bool {
    let name = name.to_lowercase();
    device_type == wgpu::DeviceType::Cpu || SOFTWARE_NAMES.iter().any(|soft| name.contains(soft))
}
