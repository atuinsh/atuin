//! Integrations for Autolith conversations.
//!
//! Autolith keeps each conversation in `$XDG_DATA_HOME/autolith/conversations/<id>/` as numbered
//! Common Lisp S-expression segment files. Atuin reads those files (see [`session`]) and opens a
//! conversation with `autolith open <id>`. This build only captures and resumes Autolith
//! conversations: Autolith has no Atuin hooks to install, and Atuin does not write conversations
//! back yet.

use std::path::PathBuf;

use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, HookChanges, HookSet, InstallHookError};
use crate::dirs::home_dir;
use crate::env::var_abspath;
use crate::path::PathBufExt as _;

pub mod session;

/// Autolith's data directory: `$XDG_DATA_HOME/autolith`, else `~/.local/share/autolith`.
pub(crate) fn data_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", home_dir().joined(".local").joined("share")).joined("autolith")
}

/// Autolith's config directory: `$XDG_CONFIG_HOME/autolith`, else `~/.config/autolith`.
pub(crate) fn config_dir() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", home_dir().joined(".config")).joined("autolith")
}

/// `$var` when it names an absolute path, else `fallback`.
fn xdg_dir(var: &str, fallback: PathBuf) -> PathBuf {
    var_abspath(var).map_or(fallback, PathBuf::from)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Autolith;

impl Harness for Autolith {
    fn name(&self) -> &'static str {
        "autolith"
    }

    fn display_name(&self) -> &'static str {
        "Autolith"
    }

    fn program(&self) -> &'static str {
        "autolith"
    }

    fn alias_names(&self) -> &'static [&'static str] {
        &[]
    }

    fn home_vars(&self) -> &'static [&'static str] {
        &["XDG_DATA_HOME", "XDG_CONFIG_HOME"]
    }

    /// Autolith has no hook surface in this build, so setup never offers it any hooks.
    fn offered_hooks(&self) -> HookSet {
        HookSet::NONE
    }

    /// Every hook change is a no-op because Autolith offers none.
    async fn change_hooks(&self, changes: HookChanges) -> Result<HookSet, InstallHookError> {
        let _ = changes;
        self.hooks().await
    }

    async fn hooks(&self) -> Result<HookSet, InstallHookError> {
        Ok(HookSet::NONE)
    }

    /// `autolith open <id>`. Autolith finds a channel from any directory, but the workspace
    /// decides which conversations its picker and Lisp helpers see, so the session's directory is
    /// the right one to start from.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        if !resume::is_plain_name(&target.id) {
            return Err(ResumeError::NotResumable("an Autolith channel id is a plain name"));
        }
        let args = ["open".to_owned(), target.id.clone()];
        Ok(resume::plan(target, CwdRequirement::Preferred, self.program(), args))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        let (root, id) = (session::default_root(), id.to_owned());
        resume::blocking(move || session::locate(&root, &id)).await
    }

    async fn rehydrate(&self, _session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        Err(RehydrateError::Unsupported("Autolith"))
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::env::MockEnv;
    use crate::harnesstools::AnyHarness;

    #[rstest]
    fn lookup_resolves_the_name_and_invents_no_alias() {
        let harness = AnyHarness::from_name("autolith").unwrap();
        assert_eq!(harness.name(), "autolith");
        assert_eq!(harness.display_name(), "Autolith");
        assert_eq!(harness.program(), "autolith");
        assert_eq!(harness.alias_names(), &[] as &[&str]);
        assert!(AnyHarness::from_name("autolith-cli").is_err());
    }

    #[rstest]
    fn resume_plan_opens_the_channel_from_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let target = ResumeTarget::new("e6HAmDK").with_cwd(dir.path());
        let plan = Autolith.resume_plan(&target).unwrap().prepare().unwrap();
        assert_eq!(plan.program, "autolith");
        assert_eq!(plan.args, ["open", "e6HAmDK"]);
        assert_eq!(plan.cwd_requirement, CwdRequirement::Preferred);
        assert_eq!(plan.cwd.as_deref(), Some(dir.path()));
    }

    #[rstest]
    #[case::parent("../e6HAmDK")]
    #[case::separator("a/e6HAmDK")]
    #[case::empty("")]
    fn resume_plan_refuses_an_id_that_is_not_a_plain_name(#[case] id: &str) {
        let target = ResumeTarget::new(id);
        assert!(matches!(Autolith.resume_plan(&target), Err(ResumeError::NotResumable(_))));
    }

    #[rstest]
    #[tokio::test]
    async fn rehydrate_is_unsupported_for_a_read_only_harness() {
        let session = RehydrateSession {
            id: "e6HAmDK".to_owned(),
            title: None,
            cwd: std::env::temp_dir(),
            original_cwd: None,
            git_branch: None,
            model: None,
            started_at: jiff::Timestamp::UNIX_EPOCH,
            messages: Vec::new(),
            fork_of: None,
        };
        let err = Autolith.rehydrate(&session).await.unwrap_err();
        assert!(matches!(err, RehydrateError::Unsupported("Autolith")));
    }

    #[rstest]
    #[case::default(&[("HOME", "/home/u")], "/home/u/.local/share/autolith", "/home/u/.config/autolith")]
    #[case::xdg(
        &[
            ("HOME", "/home/u"),
            ("XDG_DATA_HOME", "/data"),
            ("XDG_CONFIG_HOME", "/config"),
        ],
        "/data/autolith",
        "/config/autolith",
    )]
    fn directories_follow_the_xdg_variables(
        #[case] vars: &[(&str, &str)],
        #[case] data: &str,
        #[case] config: &str,
    ) {
        let env = MockEnv::install();
        for (name, value) in vars {
            env.set(name, value);
        }
        assert_eq!(data_dir(), PathBuf::from(data));
        assert_eq!(config_dir(), PathBuf::from(config));
    }
}
