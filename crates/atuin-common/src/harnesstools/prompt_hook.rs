//! Register the hook that adds recent desktop activity to each prompt that the user submits to a
//! harness.

use std::path::PathBuf;

use enum_dispatch::enum_dispatch;

use super::amp::Amp;
use super::antigravity::Antigravity;
use super::grok::Grok;
use super::hermes::Hermes;
use super::opencode::Opencode;
use super::pi::Pi;
use super::{Harness, InstallHookError};

/// Registers the hook that adds desktop context to each prompt, for a harness that runs it from
/// its config.
///
/// The defaults are for a harness without a prompt hook. They report
/// [`InstallHookError::Unsupported`] and find nothing to take out.
#[enum_dispatch]
pub trait InstallPromptHook: Harness {
    /// Registers the prompt hook, returning the config file that holds it.
    /// [`InstallHookError::AlreadyInstalled`] means that the config held the hook already.
    #[allow(async_fn_in_trait)]
    async fn install_prompt_hook(&self) -> Result<PathBuf, InstallHookError> {
        Err(InstallHookError::Unsupported)
    }

    /// Takes the prompt hook out, keeping Atuin's other hooks. Returns `false` when the config
    /// didn't hold the prompt hook.
    #[allow(async_fn_in_trait)]
    async fn uninstall_prompt_hook(&self) -> Result<bool, InstallHookError> {
        Ok(false)
    }
}

// The implementations for Claude Code, Codex, Copilot, Kiro, and Vibe are in their own modules,
// beside the config files that they edit.
impl InstallPromptHook for Amp {}
impl InstallPromptHook for Antigravity {}
impl InstallPromptHook for Grok {}
impl InstallPromptHook for Hermes {}
impl InstallPromptHook for Opencode {}
impl InstallPromptHook for Pi {}
