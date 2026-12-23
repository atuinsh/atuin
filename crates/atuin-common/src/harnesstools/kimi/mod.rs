//! Integrations and utilities for interacting with Kimi Code (`kimi`).
//!
//! Every surface of Kimi Code that runs on this machine (the terminal UI, `kimi -p`, the desktop
//! app and `kimi web`) keeps its sessions under one home, `$KIMI_CODE_HOME` (else
//! `~/.kimi-code`): `sessions/<workspace>/<session>/agents/<agent>/wire.jsonl`, one append-only
//! event log per agent of the session (see [`session`]).

use std::io;
use std::path::PathBuf;

use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, HookChanges, HookSet, InstallHookError};
use crate::dirs::home_dir;
use crate::env::var_nonempty;
use crate::path::PathBufExt as _;

mod fork;
mod native;
mod restore;
pub mod session;

/// Kimi Code's home directory: `$KIMI_CODE_HOME`, else `~/.kimi-code`.
pub(crate) fn home() -> PathBuf {
    var_nonempty("KIMI_CODE_HOME").map_or_else(|| home_dir().joined(".kimi-code"), PathBuf::from)
}

/// Where Kimi Code keeps its sessions: `<home>/sessions`.
pub(crate) fn session_root() -> PathBuf {
    home().joined("sessions")
}

/// Where Kimi Code keeps the lock of each open session: `<home>/locks/sessions`.
pub(crate) fn lock_dir() -> PathBuf {
    home().joined("locks").joined("sessions")
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Kimi;

impl Harness for Kimi {
    fn name(&self) -> &'static str {
        "kimi"
    }

    fn display_name(&self) -> &'static str {
        "Kimi Code"
    }

    fn program(&self) -> &'static str {
        "kimi"
    }

    fn home_vars(&self) -> &'static [&'static str] {
        &["KIMI_CODE_HOME"]
    }

    fn alias_names(&self) -> &'static [&'static str] {
        &["kimi-code"]
    }

    fn offered_hooks(&self) -> HookSet {
        HookSet::NONE
    }

    async fn change_hooks(&self, _: HookChanges) -> Result<HookSet, InstallHookError> {
        Ok(HookSet::NONE)
    }

    async fn hooks(&self) -> Result<HookSet, InstallHookError> {
        Ok(HookSet::NONE)
    }

    /// Run `kimi -S <id>` from the session’s workspace.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        // A subagent is captured as a session of its own (`<session>/<agent>`), but Kimi Code only
        // resumes the session that spawned it.
        if target.id.contains('/') {
            return Err(ResumeError::NotResumable(
                "a Kimi Code subagent cannot be resumed on its own; resume its parent session",
            ));
        }
        let args = ["-S".to_owned(), target.id.clone()];
        Ok(resume::plan(target, CwdRequirement::Required, self.program(), args))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        let (root, id) = (session_root(), id.to_owned());
        resume::blocking(move || session::locate(&root, &id)).await
    }

    async fn rehydrate(&self, session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        if session.messages.len() > 100_000 {
            return Err(RehydrateError::Other("too many Kimi messages to restore".into()));
        }
        let (home, session) = (home(), session.clone());
        let env_model = var_nonempty("KIMI_MODEL_NAME")
            .is_some_and(|name| !name.to_string_lossy().trim().is_empty());
        Ok(tokio::task::spawn_blocking(move || restore::write(&home, &session, env_model))
            .await
            .map_err(io::Error::other)??)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::harnesstools::AnyHarness;

    #[rstest]
    #[case("kimi")]
    #[case("kimi-code")]
    fn lookup_resolves_name_and_alias(#[case] name: &str) {
        assert_eq!(AnyHarness::from_name(name).unwrap().name(), "kimi");
    }

    #[rstest]
    fn resume_plan_requires_the_session_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let id = "session_c5d1cf19-eaa5-4705-ba59-cb2de2efc1eb";
        let target = ResumeTarget::new(id).with_cwd(dir.path());
        let plan = Kimi.resume_plan(&target).unwrap().prepare().unwrap();
        assert_eq!(plan.program, "kimi");
        assert_eq!(plan.args, ["-S", id]);
        assert_eq!(plan.cwd.as_deref(), Some(dir.path()));
        assert_eq!(plan.cwd_requirement, CwdRequirement::Required);
    }

    #[rstest]
    fn a_subagent_is_not_resumed_on_its_own() {
        let target = ResumeTarget::new("session_1/agent-3").with_cwd("/work");
        assert!(matches!(Kimi.resume_plan(&target), Err(ResumeError::NotResumable(_))));
    }

    #[rstest]
    #[tokio::test]
    async fn hooks_are_not_offered() {
        assert_eq!(
            Kimi.change_hooks(HookChanges::exactly(HookSet::ALL)).await.unwrap(),
            HookSet::NONE
        );
        assert_eq!(Kimi.hooks().await.unwrap(), HookSet::NONE);
    }
}

#[cfg(test)]
mod restore_tests;
