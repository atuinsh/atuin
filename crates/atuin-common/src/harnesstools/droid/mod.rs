//! Integrations and utilities for interacting with Factory's Droid CLI (`droid`).
//!
//! Droid keeps its sessions under `~/.factory/sessions`. Atuin reads their transcripts (see
//! [`session`]). Atuin can't yet write a session out for Droid to resume.

use std::path::PathBuf;

use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, InstallHookError};
use crate::dirs::home_dir;
use crate::path::PathBufExt as _;

pub mod session;

/// Droid's data directory: `~/.factory`.
pub(crate) fn factory_dir() -> PathBuf {
    home_dir().joined(".factory")
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Droid;

impl Harness for Droid {
    fn name(&self) -> &'static str {
        "droid"
    }

    fn alias_names(&self) -> &'static [&'static str] {
        &["factory-droid", "factory"]
    }

    fn display_name(&self) -> &'static str {
        "Factory Droid"
    }

    fn program(&self) -> &'static str {
        "droid"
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

    /// `droid --resume <id>`. Droid finds a session from any directory, and works in the
    /// directory it is started from.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        let args = ["--resume".to_owned(), target.id.clone()];
        Ok(resume::plan(target, CwdRequirement::Preferred, self.program(), args))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        let (root, id) = (session::default_root(), id.to_owned());
        resume::blocking(move || session::locate(&root, &id)).await
    }

    async fn rehydrate(&self, _session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        Err(RehydrateError::Unsupported("Factory Droid"))
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::harnesstools::AnyHarness;

    #[rstest]
    #[case("droid")]
    #[case("factory-droid")]
    #[case("factory")]
    fn lookup_resolves_name_and_aliases(#[case] name: &str) {
        assert_eq!(AnyHarness::from_name(name).unwrap().name(), "droid");
    }

    #[rstest]
    fn resume_plan_prefers_session_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let target = ResumeTarget::new("d7cfc9c7-fc02-4605-832f-9afb1280ec9b").with_cwd(dir.path());
        let plan = Droid.resume_plan(&target).unwrap().prepare().unwrap();
        assert_eq!(plan.program, "droid");
        assert_eq!(plan.args, ["--resume", "d7cfc9c7-fc02-4605-832f-9afb1280ec9b"]);
        assert_eq!(plan.cwd.as_deref(), Some(dir.path()));
    }
}
