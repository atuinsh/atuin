// A build script cannot use atuin_common::env.
#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};

/// The plugins that Atuin installs into agents, under `res/harnesstools`.
const PLUGINS: [&str; 6] = [
    "amp/atuin.ts",
    "hermes/__init__.py",
    "hermes/plugin.yaml",
    "opencode/atuin.ts",
    "opencode/atuin.v2.ts",
    "pi/atuin.ts",
];

/// The line that opens a block of a plugin that only the prompt hook needs, after the comment
/// syntax of the plugin's language.
const BLOCK_BEGIN: &str = "atuin:prompt-hook:begin";
/// The line that closes a block that [`BLOCK_BEGIN`] opened.
const BLOCK_END: &str = "atuin:prompt-hook:end";

/// What happens to the prompt hook's blocks in a plugin.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Blocks {
    Keep,
    Drop,
}

fn main() {
    write_plugins();
    refuse_avx512_on_nightly();
}

/// Writes each plugin to `OUT_DIR/harnesstools` with the prompt hook's blocks only if the
/// `prompt-hook` feature is on, so a build without the feature installs plugins that never ask
/// `atuin` for prompt context.
fn write_plugins() {
    let blocks = if std::env::var_os("CARGO_FEATURE_PROMPT_HOOK").is_some() {
        Blocks::Keep
    } else {
        Blocks::Drop
    };
    let sources = Path::new("res/harnesstools");
    let mut outputs = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    outputs.push("harnesstools");
    for plugin in PLUGINS {
        let source = sources.join(plugin);
        let output = outputs.join(plugin);
        println!("cargo:rerun-if-changed={}", source.display());
        let text = std::fs::read_to_string(&source)
            .unwrap_or_else(|err| panic!("couldn't read {}: {err}", source.display()));
        std::fs::create_dir_all(output.parent().expect("a plugin is in a directory"))
            .unwrap_or_else(|err| panic!("couldn't create {}: {err}", output.display()));
        std::fs::write(&output, prompt_hook_blocks(&text, blocks, plugin))
            .unwrap_or_else(|err| panic!("couldn't write {}: {err}", output.display()));
    }
}

/// Copies `text` without the lines that mark the prompt hook's blocks, and without the blocks
/// themselves if `blocks` is [`Blocks::Drop`].
fn prompt_hook_blocks(text: &str, blocks: Blocks, plugin: &str) -> String {
    let mut copy = String::with_capacity(text.len());
    let mut in_block = false;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end();
        if content.ends_with(BLOCK_BEGIN) {
            assert!(!in_block, "{plugin}: a prompt hook block opens inside another");
            in_block = true;
        } else if content.ends_with(BLOCK_END) {
            assert!(in_block, "{plugin}: a prompt hook block closes without opening");
            in_block = false;
        } else if !in_block || blocks == Blocks::Keep {
            copy.push_str(line);
        }
    }
    assert!(!in_block, "{plugin}: a prompt hook block doesn't close");
    copy
}

/// Refuses a build in which curve25519-dalek 4 (through rusty_paserk) would compile its AVX-512
/// backend, which RUSTSEC-2026-0620 says can compute wrong results.
///
/// curve25519-dalek picks that backend whenever it picks simd on an x86_64 nightly. This mirrors
/// its build.rs choice, so the advisory's ignore in deny.toml stays true.
fn refuse_avx512_on_nightly() {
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
