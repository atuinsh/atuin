//! Kiro CLI (`kiro-cli`): reading its sessions, writing them back out, installing its hooks and
//! resuming.
//!
//! Kiro's log format is undocumented: what the reader and writer know of it was verified against
//! Kiro CLI 2.36.0 (see their module docs).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{Harness, HookChange, HookChanges, HookSet, InstallHookError};
use crate::dirs::home_dir;
use crate::env::var_nonempty;

pub mod hooks;
pub mod rehydrate;
pub mod session;

/// Kiro's home directory: `$KIRO_HOME` where Kiro itself honours it, else `~/.kiro`.
pub(crate) fn kiro_home() -> PathBuf {
    home_from(var_nonempty("KIRO_HOME").as_deref(), &home_dir())
}

/// Kiro ignores a `KIRO_HOME` that is relative, a filesystem root, or the home directory `home`
/// or one of its ancestors, and falls back to `~/.kiro`.
fn home_from(var: Option<&OsStr>, home: &Path) -> PathBuf {
    let Some(dir) = var.map(Path::new) else {
        return home.join(".kiro");
    };
    if !dir.is_absolute() || dir.parent().is_none() || home.starts_with(dir) {
        return home.join(".kiro");
    }
    dir.to_path_buf()
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Kiro;

impl Harness for Kiro {
    fn name(&self) -> &'static str {
        "kiro"
    }

    fn display_name(&self) -> &'static str {
        "Kiro"
    }

    fn program(&self) -> &'static str {
        "kiro-cli"
    }

    fn home_vars(&self) -> &'static [&'static str] {
        &["KIRO_HOME"]
    }

    fn alias_names(&self) -> &'static [&'static str] {
        &["kiro-cli"]
    }

    fn offered_hooks(&self) -> HookSet {
        HookSet::ALL
    }

    /// Kiro loads every `*.json` in `$KIRO_HOME/hooks` when a session starts (see [`hooks`]).
    async fn change_hooks(&self, changes: HookChanges) -> Result<HookSet, InstallHookError> {
        let home = kiro_home();
        match changes.history {
            HookChange::Install => {
                hooks::install(&home, crate::atuin_exe::launch_path().await?).await?;
            }
            HookChange::Remove => hooks::remove(&home).await?,
            HookChange::Keep => {}
        }
        match changes.prompt {
            HookChange::Install => {
                hooks::install_prompt_hook(&home, crate::atuin_exe::launch_path().await?).await?;
            }
            HookChange::Remove => hooks::remove_prompt_hook(&home).await?,
            HookChange::Keep => {}
        }
        self.hooks().await
    }

    async fn hooks(&self) -> Result<HookSet, InstallHookError> {
        let home = kiro_home();
        Ok(HookSet {
            history: super::own_file_exists(&hooks::path(&home)).await?,
            prompt: super::own_file_exists(&hooks::prompt_path(&home)).await?,
        })
    }

    /// `kiro-cli chat --resume-id <id>`. Kiro finds the session in whichever bucket holds it,
    /// wherever it is run from, and goes on in that session's own directory.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        // A subagent is captured as a session of its own, but Kiro only resumes the session
        // that spawned it.
        if session::is_subagent_id(&target.id) {
            return Err(ResumeError::NotResumable(
                "a Kiro subagent cannot be resumed on its own; resume its parent session",
            ));
        }
        let args = ["chat".to_owned(), "--resume-id".to_owned(), target.id.clone()];
        Ok(resume::plan(target, CwdRequirement::None, self.program(), args))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        let (root, id) = (session::default_root(), id.to_owned());
        resume::blocking(move || session::locate(&root, &id)).await
    }

    async fn rehydrate(&self, session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        rehydrate::rehydrate(session).await.map(Rehydrated::at)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn resumes_by_id_from_anywhere() {
        let target =
            ResumeTarget::new("sess_7c362b91-6e72-4c10-be1f-76a31a8d5f48").with_cwd("/work");
        let plan = Kiro.resume_plan(&target).unwrap();
        assert_eq!(plan.program, "kiro-cli");
        assert_eq!(plan.args, ["chat", "--resume-id", "sess_7c362b91-6e72-4c10-be1f-76a31a8d5f48"]);
        assert_eq!(plan.cwd_requirement, CwdRequirement::None);
    }

    #[rstest]
    fn a_subagent_is_not_resumable_on_its_own() {
        let target = ResumeTarget::new("5d13f3d7-73ae-431d-847f-04729b40503e");
        assert!(matches!(Kiro.resume_plan(&target), Err(ResumeError::NotResumable(_))));
    }

    #[rstest]
    fn is_found_by_its_names() {
        for name in ["kiro", "kiro-cli"] {
            let harness = super::super::AnyHarness::from_name(name).unwrap();
            assert_eq!(harness.name(), "kiro", "{name}");
        }
    }

    /// Kiro's own rule: `KIRO_HOME` must be absolute, below a root, and not the home directory
    /// or above it.
    #[rstest]
    #[case::unset(None, "/home/u/.kiro")]
    #[case::elsewhere(Some("/srv/kiro"), "/srv/kiro")]
    #[case::under_home(Some("/home/u/kiro-home"), "/home/u/kiro-home")]
    #[case::relative(Some("kiro"), "/home/u/.kiro")]
    #[case::root(Some("/"), "/home/u/.kiro")]
    #[case::home(Some("/home/u"), "/home/u/.kiro")]
    #[case::above_home(Some("/home"), "/home/u/.kiro")]
    fn home_follows_kiros_rule(#[case] var: Option<&str>, #[case] want: &str) {
        // A path is only absolute on Windows with a drive, so the cases get one there.
        let rooted = |path: &str| -> PathBuf {
            match path.strip_prefix('/') {
                Some(rest) if cfg!(windows) => PathBuf::from(format!("C:/{rest}")),
                _ => PathBuf::from(path),
            }
        };
        let (home, want) = (rooted("/home/u"), rooted(want));
        let var = var.map(rooted);
        assert_eq!(home_from(var.as_deref().map(Path::as_os_str), &home), want);
    }
}
