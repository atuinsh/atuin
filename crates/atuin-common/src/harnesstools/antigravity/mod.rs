//! Integrations and utilities for interacting with Google Antigravity's CLI (`agy`).
//!
//! agy keeps its conversations under `~/.gemini/antigravity-cli`. Atuin reads their transcripts
//! (see [`session`]), and writes a conversation agy resumes into its store (see [`rehydrate`]).

use std::path::PathBuf;

use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, InstallHookError};
use crate::dirs::home_dir;
use crate::path::PathBufExt as _;

pub mod rehydrate;
pub mod session;

/// agy's app data directory: `~/.gemini/antigravity-cli`.
pub(crate) fn app_dir() -> PathBuf {
    home_dir().joined(".gemini").joined("antigravity-cli")
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Antigravity;

impl Harness for Antigravity {
    fn name(&self) -> &'static str {
        "antigravity"
    }

    fn alias_names(&self) -> &'static [&'static str] {
        &["agy"]
    }

    fn display_name(&self) -> &'static str {
        "Antigravity"
    }

    fn program(&self) -> &'static str {
        "agy"
    }

    fn home_vars(&self) -> &'static [&'static str] {
        &[]
    }

    fn supports_hooks(&self) -> bool {
        false
    }

    async fn install_hooks(&self) -> Result<PathBuf, InstallHookError> {
        Err(InstallHookError::Unsupported)
    }

    async fn has_hooks(&self) -> Result<bool, InstallHookError> {
        Ok(false)
    }

    async fn uninstall_hooks(&self) -> Result<bool, InstallHookError> {
        Ok(false)
    }

    /// `agy --conversation <id>`. agy finds a conversation from any directory, and works in the
    /// directory it is started from.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        let args = ["--conversation".to_owned(), target.id.clone()];
        Ok(resume::plan(target, CwdRequirement::Preferred, self.program(), args))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        let (root, id) = (session::default_root(), id.to_owned());
        resume::blocking(move || session::locate(&root, &id)).await
    }

    /// agy's steps are a line, so a turn `/rewind` dropped stays out of what atuin writes.
    fn writes_one_branch(&self) -> bool {
        true
    }

    /// A fork names the conversation it was made from, as agy's own `/fork` does.
    fn restores_fork_links(&self) -> bool {
        true
    }

    async fn rehydrate(&self, session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        rehydrate::rehydrate(&app_dir(), session).await.map(Rehydrated::at)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::harnesstools::AnyHarness;

    #[rstest]
    #[case("antigravity")]
    #[case("agy")]
    fn lookup_resolves_name_and_alias(#[case] name: &str) {
        assert_eq!(AnyHarness::from_name(name).unwrap().name(), "antigravity");
    }

    #[rstest]
    fn resume_plan_prefers_session_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let target = ResumeTarget::new("c5efc5c4-6406-4ebd-9d32-2f4e90314063").with_cwd(dir.path());
        let plan = Antigravity.resume_plan(&target).unwrap().prepare().unwrap();
        assert_eq!(plan.program, "agy");
        assert_eq!(plan.args, ["--conversation", "c5efc5c4-6406-4ebd-9d32-2f4e90314063"]);
        assert_eq!(plan.cwd.as_deref(), Some(dir.path()));
    }
}
