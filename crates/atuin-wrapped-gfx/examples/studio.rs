//! The film tools for people and CI: `demo`, `record`, `stills` and `probe`.
//!
//! `cargo run --release -p atuin-wrapped-gfx --example studio -- --help`

fn main() -> std::process::ExitCode {
    atuin_wrapped_gfx::studio()
}
