//! Antigravity CLI (`agy`): reading its conversations and resuming them.
//!
//! The CLI keeps its data in `~/.gemini/antigravity-cli`: a transcript per conversation under
//! `brain/`, and a summary of every conversation in `conversation_summaries.db` (see [`session`]).
//! Read-only for now: atuin never writes an Antigravity conversation
//! ([`Harness::writes_transcripts`]), so restore, catch-up, switch, fork and continuation into
//! Antigravity are off. What the reader knows of the format was verified against Antigravity CLI
//! 1.5.20; the format is not documented. The desktop app keeps its own conversations in
//! `~/.gemini/antigravity`, which the CLI does not resume, so they are not read.

use std::path::PathBuf;

use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, InstallHookError};
use crate::dirs::home_dir;
use crate::path::PathBufExt as _;

pub mod session;
pub(crate) mod summary;

/// The CLI's data directory, `~/.gemini/antigravity-cli`. The CLI reads no variable that moves
/// it.
pub(crate) fn home() -> PathBuf {
    home_dir().joined(".gemini").joined("antigravity-cli")
}

/// The CLI's user config directory, `~/.gemini/config`, which holds its MCP servers.
pub(crate) fn config_dir() -> PathBuf {
    home_dir().joined(".gemini").joined("config")
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Agy;

impl Harness for Agy {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn alias_names(&self) -> &'static [&'static str] {
        &["antigravity"]
    }

    fn display_name(&self) -> &'static str {
        "Antigravity CLI"
    }

    fn program(&self) -> &'static str {
        "agy"
    }

    fn home_vars(&self) -> &'static [&'static str] {
        &[]
    }

    /// Never: atuin doesn't write Antigravity conversations yet.
    fn writes_transcripts(&self) -> bool {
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

    /// `agy --conversation <id>`. The CLI finds a conversation from any directory and appends to
    /// its transcript, and its tools work in the directory it is started from.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        let args = ["--conversation".to_owned(), target.id.clone()];
        Ok(resume::plan(target, CwdRequirement::Preferred, self.program(), args))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        let (home, id) = (home(), id.to_owned());
        resume::blocking(move || session::locate(&home, &id)).await
    }

    async fn rehydrate(&self, _session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        Err(RehydrateError::Unsupported("Antigravity"))
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::harnesstools::AnyHarness;

    #[rstest]
    #[case("agy")]
    #[case("antigravity")]
    fn lookup_resolves_name_and_alias(#[case] name: &str) {
        assert_eq!(AnyHarness::from_name(name).unwrap().name(), "agy");
    }

    #[rstest]
    fn resume_plan_prefers_the_conversations_directory() {
        let dir = tempfile::tempdir().unwrap();
        let target = ResumeTarget::new("8141ce0a-5f2f-4a67-8f3b-3247c78f09fb").with_cwd(dir.path());
        let plan = Agy.resume_plan(&target).unwrap().prepare().unwrap();
        assert_eq!(plan.program, "agy");
        assert_eq!(plan.args, ["--conversation", "8141ce0a-5f2f-4a67-8f3b-3247c78f09fb"]);
        assert_eq!(plan.cwd.as_deref(), Some(dir.path()));
    }

    #[rstest]
    fn never_writes_a_conversation() {
        assert!(!Agy.writes_transcripts());
    }

    #[rstest]
    #[tokio::test]
    async fn hooks_are_not_offered() {
        assert!(matches!(Agy.install_hooks().await, Err(InstallHookError::Unsupported)));
        assert!(!Agy.has_hooks().await.unwrap());
    }

    #[rstest]
    #[tokio::test]
    async fn a_conversation_is_never_rehydrated() {
        let session = RehydrateSession {
            id: "8141ce0a-5f2f-4a67-8f3b-3247c78f09fb".to_owned(),
            title: None,
            cwd: PathBuf::from("/work"),
            original_cwd: None,
            git_branch: None,
            model: None,
            started_at: jiff::Timestamp::UNIX_EPOCH,
            messages: Vec::new(),
            fork_of: None,
        };
        assert!(matches!(
            Agy.rehydrate(&session).await,
            Err(RehydrateError::Unsupported("Antigravity"))
        ));
    }
}
