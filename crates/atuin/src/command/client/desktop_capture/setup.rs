//! Login-file and accessibility-setting setup for desktop capture on Linux.

use atuin_common::error::WithSources;

use super::hiding;
use super::session::{self, Autostart, LoginFiles, MARKER, SessionError, Variable};
use super::toolkit::{self, Restored, Toolkit};
use crate::i18n::fl;

/// What [`Logins::start`] or [`Logins::stop`] did, in phrases for the list of `atuin setup`.
#[derive(Debug, Default)]
pub struct LoginReport {
    pub done: Vec<String>,
    /// What failed.
    pub failures: Vec<String>,
    /// What keeps capture from working in some sessions.
    pub notes: Vec<String>,
}

/// Whether [`LoginReport::add_to`] passes on the report's notes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notes {
    Always,
    /// Only when the report did something, so that a run that changes nothing stays quiet.
    WhenDone,
}

impl LoginReport {
    /// Adds the report's phrases to the lists of `atuin setup`.
    ///
    /// Failures go to `failed`, and notes also go there when `notes` allows.
    pub fn add_to(self, done: &mut Vec<String>, failed: &mut Vec<String>, notes: Notes) {
        failed.extend(self.failures);
        if notes == Notes::Always || !self.done.is_empty() {
            failed.extend(self.notes);
        }
        done.extend(self.done);
    }

    /// Applies `files`, which `change` planned, and adds what happened. Returns the files, when
    /// the plan succeeded.
    fn add_logins(
        &mut self,
        change: LoginChange,
        files: Result<LoginFiles, SessionError>,
    ) -> Option<LoginFiles> {
        let files = match files {
            Ok(files) => files,
            Err(err) => {
                self.failures.push(change.failed(&err));
                return None;
            }
        };
        let applied = files.apply();
        let failures = files.unreadable().iter().chain(&applied.failures);
        self.failures.extend(failures.map(|err| change.failed(err)));
        if applied.changed > 0 {
            self.done.push(change.done(applied.changed));
        }
        Some(files)
    }
}

/// What `atuin setup` does to the files that start capture at login.
#[derive(Debug, Clone, Copy)]
enum LoginChange {
    Start,
    Stop,
}

impl LoginChange {
    /// The phrase that says that the change went through for `count` files.
    fn done(self, count: usize) -> String {
        match self {
            Self::Start => fl!("desktop-capture-logins-started", count = count),
            Self::Stop => fl!("desktop-capture-logins-stopped", count = count),
        }
    }

    /// The phrase that says that the change failed with `err`.
    fn failed(self, err: &SessionError) -> String {
        let error = WithSources(err).to_string();
        match self {
            Self::Start => fl!("desktop-capture-logins-start-failed", error = error),
            Self::Stop => fl!("desktop-capture-logins-stop-failed", error = error),
        }
    }
}

/// The files and settings that make each session start capture at login, on a platform whose
/// sessions need them.
///
/// The methods take `self` because only [`Self::for_platform`] makes a `Logins`, so a caller
/// can reach them only on such a platform.
#[derive(Debug)]
pub struct Logins {
    _platform: (),
}

#[expect(clippy::unused_self, reason = "a `Logins` shows that the platform needs the files")]
impl Logins {
    /// The logins of this platform.
    ///
    /// Returns `None` on a platform whose sessions start capture without setup's login files.
    pub fn for_platform() -> Option<Self> {
        cfg!(target_os = "linux").then_some(Self { _platform: () })
    }

    /// Writes the files that make each session start capture at login, and turns the
    /// `toolkit-accessibility` setting on, without asking.
    ///
    /// `autostart` says what happens to an autostart entry that the desktop turned off.
    ///
    /// The report says that setup's files override a hiding variable only when the files
    /// changed in this run, so that a run that changes nothing stays quiet.
    pub async fn start(&self, autostart: Autostart) -> LoginReport {
        start_at_logins(autostart).await
    }

    /// Removes what setup wrote to start capture at login, and puts back the value of the
    /// `toolkit-accessibility` setting from before setup changed it.
    pub async fn stop(&self) -> LoginReport {
        stop_at_logins().await
    }

    /// Brings the file that sets the variables of graphical sessions up to date at the start of
    /// a session.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read or written.
    pub fn refresh(&self) -> Result<(), SessionError> {
        session::refresh_environment_file()
    }

    /// The variables that capture needs in each session.
    pub fn session_variables(&self) -> impl Iterator<Item = Variable> {
        session::variables()
    }
}

async fn start_at_logins(autostart: Autostart) -> LoginReport {
    let mut report = LoginReport::default();
    let files = report.add_logins(LoginChange::Start, LoginFiles::planned(autostart).await);
    let files_changed = !report.done.is_empty();
    let found = hiding::find();
    let setup_files = if session::writes_environment_file() {
        hiding::SetupFiles::WithEnvironmentFile
    } else {
        hiding::SetupFiles::WithoutEnvironmentFile
    };
    for hiding in &found {
        if !hiding.is_overridden(&found, setup_files) {
            report.notes.push(hiding.describe());
        } else if files_changed {
            report.done.push(hiding.describe_overridden());
        }
    }
    if let Some(files) = files {
        if let Some(line) = files.unknown_shell {
            report.notes.push(fl!(
                "desktop-capture-logins-unknown-shell",
                marker = MARKER,
                line = line
            ));
        }
        if let Some(path) = files.guessed_zprofile {
            let path = path.display().to_string();
            report.notes.push(fl!("desktop-capture-logins-zdotdir-unknown", path = path));
        }
        for path in files.blocks_after_exec {
            let path = path.display().to_string();
            report.notes.push(fl!(
                "desktop-capture-logins-block-after-exec",
                path = path,
                marker = MARKER
            ));
        }
        if let Some(path) = files.foreign_autostart_entry {
            let path = path.display().to_string();
            report.notes.push(fl!("desktop-capture-logins-foreign-autostart", path = path));
        }
        if let Some(config_home) = files.config_home {
            let paths = std::fmt::from_fn(|f| {
                for (index, path) in config_home.files.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{}", path.display())?;
                }
                Ok(())
            });
            report.notes.push(fl!(
                "desktop-capture-logins-config-home",
                path = config_home.dir.display().to_string(),
                files = paths.to_string()
            ));
        }
    }
    match toolkit::read().await {
        Toolkit::Off => match toolkit::turn_on().await {
            Ok(()) => report.done.push(fl!("desktop-capture-toolkit-turned-on")),
            Err(err) => report.failures.push(WithSources(&err).to_string()),
        },
        Toolkit::Unsaved => report.notes.push(fl!("desktop-capture-toolkit-left-alone")),
        Toolkit::Absent | Toolkit::On => {}
    }
    report
}

async fn stop_at_logins() -> LoginReport {
    let mut report = LoginReport::default();
    report.add_logins(LoginChange::Stop, LoginFiles::removal().await);
    match toolkit::restore().await {
        Ok(Restored::Off) => report.done.push(fl!("desktop-capture-toolkit-turned-off")),
        Ok(Restored::Nothing) => {}
        Err(err) => report.failures.push(WithSources(&err).to_string()),
    }
    report
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// A run of setup that keeps capture on writes the login files into a home that lacks them, and
    /// a second run doesn't report anything.
    ///
    /// For example, the home's config may have come from another machine.
    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn keeping_capture_on_writes_the_login_files_once() {
        let home = tempfile::tempdir().unwrap();
        let env = atuin_common::env::MockEnv::install();
        env.set("HOME", home.path());
        // The memory backend keeps the test away from the user's own toolkit-accessibility.
        env.set("GSETTINGS_BACKEND", "memory");
        std::fs::write(home.path().join(".profile"), "export EDITOR=vi\n").unwrap();

        let first = start_at_logins(Autostart::KeepDesktopsChoice).await;
        let second = start_at_logins(Autostart::KeepDesktopsChoice).await;

        assert!(first.failures.is_empty(), "{:?}", first.failures);
        assert!(!first.done.is_empty(), "{:?}", first.done);
        let profile = std::fs::read_to_string(home.path().join(".profile")).unwrap();
        assert!(profile.contains(MARKER), "{profile}");
        let entry = home.path().join(".config/autostart/atuin-desktop-capture.desktop");
        assert!(entry.exists());
        let (mut done, mut failed) = (Vec::new(), Vec::new());
        second.add_to(&mut done, &mut failed, Notes::WhenDone);
        assert_eq!((done, failed), (Vec::<String>::new(), Vec::<String>::new()));
    }

    fn report() -> LoginReport {
        LoginReport {
            done: Vec::new(),
            failures: vec!["couldn't update the login files".to_owned()],
            notes: vec!["this session sets NO_AT_BRIDGE=1".to_owned()],
        }
    }

    /// A failure always reaches the list, even when capture stays as it was. A note reaches the
    /// list only when the run changes something, or when `notes` is `Always`.
    #[rstest]
    #[case::stays(Notes::WhenDone, false, &["couldn't update the login files"])]
    #[case::stays_and_changes(
        Notes::WhenDone,
        true,
        &["couldn't update the login files", "this session sets NO_AT_BRIDGE=1"]
    )]
    #[case::flips(
        Notes::Always,
        false,
        &["couldn't update the login files", "this session sets NO_AT_BRIDGE=1"]
    )]
    fn failures_always_reach_the_list(
        #[case] notes: Notes,
        #[case] did_something: bool,
        #[case] expected: &[&str],
    ) {
        let mut report = report();
        if did_something {
            report.done.push("brought 1 file up to date".to_owned());
        }
        let mut done = Vec::new();
        let mut failed = Vec::new();

        report.add_to(&mut done, &mut failed, notes);

        assert_eq!(failed, expected);
        assert_eq!(done.len(), usize::from(did_something));
    }
}
