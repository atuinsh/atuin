// curve25519-dalek 4 (through rusty_paserk) compiles its AVX-512 backend, which RUSTSEC-2026-0620
// says can compute wrong results, whenever it picks simd on an x86_64 nightly. This mirrors its
// build.rs choice and refuses that build, so the advisory's ignore in deny.toml stays true.
// A build script cannot use atuin_common::env.
#![allow(clippy::disallowed_methods)]

fn main() {
    println!("cargo:rerun-if-env-changed=CARGO_CFG_CURVE25519_DALEK_BACKEND");
    println!("cargo:rerun-if-env-changed=CARGO_CFG_CURVE25519_DALEK_BITS");

    let env = |key: &str| std::env::var(key).unwrap_or_default();
    let backend = env("CARGO_CFG_CURVE25519_DALEK_BACKEND");
    let simd = env("CARGO_CFG_TARGET_ARCH") == "x86_64"
        && env("CARGO_CFG_TARGET_POINTER_WIDTH") == "64"
        && env("CARGO_CFG_CURVE25519_DALEK_BITS") != "32"
        && backend != "serial"
        && backend != "fiat";
    if !simd {
        return;
    }

    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let version =
        std::process::Command::new(rustc).arg("-vV").output().expect("failed to run rustc -vV");
    let version = String::from_utf8_lossy(&version.stdout);
    let release =
        version.lines().find_map(|line| line.strip_prefix("release: ")).unwrap_or_default();
    assert!(
        !release.contains("nightly"),
        "curve25519-dalek would build its AVX-512 backend on nightly (RUSTSEC-2026-0620). Build \
         on stable, or add --cfg curve25519_dalek_backend=\"serial\" to RUSTFLAGS."
    );
}
