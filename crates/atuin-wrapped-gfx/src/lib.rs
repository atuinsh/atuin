//! The shader side-car of Atuin Wrapped: plays Taylor's film from atuin over kitty graphics or
//! sixel, drawn with WGSL shaders through wgpu.
#![deny(unsafe_code)]
#![warn(clippy::pedantic, clippy::nursery)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)]
#![warn(clippy::print_stdout, clippy::print_stderr)]
#![allow(clippy::cast_precision_loss, reason = "pixel and timing math converts integers to f32")]
#![allow(clippy::suboptimal_flops, reason = "mul_add is a libm call on x86_64 without FMA")]
// TODO(markovejnovic): cfg-gate the unix-only renderer, reel, look and player so Windows needs no
// allowance; without it clippy finds 970 dead items there.
#![cfg_attr(
    not(unix),
    allow(dead_code, reason = "wgpu and playback are unix-only; Windows declines every film")
)]
#![allow(
    clippy::redundant_pub_crate,
    reason = "the crate exports only `Sidecar` and `studio`, so `pub(crate)` states each item's \
              reach"
)]

mod atlas;
mod cli;
mod deflated;
mod film;
mod gpu;
mod kitty;
mod look;
mod num;
mod outgoing;
mod pixels;
mod play;
mod png;
mod record;
mod reel;
mod seed;
mod shaded;
mod sidecar;
mod sixel;
mod size;
mod spec;
mod term;
mod vector;

pub use cli::Sidecar;

/// The film tools for people and CI, `examples/studio.rs`: `--help` lists them.
#[doc(hidden)]
#[must_use]
pub fn studio() -> std::process::ExitCode {
    cli::studio()
}
