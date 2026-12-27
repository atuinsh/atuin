//! Turning smolqlite on for the threads database on this machine.
//!
//! The state is in the data directory and not in `config.toml`, because each machine has a
//! database of its own to convert, and people share `config.toml` between machines.

use std::time::Duration;

use atuin_client::ai_session::{
    ConversionProgress, ConvertError, DbError, SmolqliteState, ThreadsFiles,
};
use atuin_client::logs::FromSettings as _;
use atuin_client::settings::Settings;
use atuin_common::logs::FileConfig;
use atuin_common::userio;
use atuin_daemon::service::ActiveService;
use eyre::Result;
use indicatif::{ProgressBar, ProgressStyle};
use tokio::sync::watch;

use crate::error::Refusal;
use crate::i18n::fl;

pub struct Smolqlite<'a> {
    settings: &'a Settings,
    files: ThreadsFiles,
}

impl<'a> Smolqlite<'a> {
    pub fn new(settings: &'a Settings) -> Self {
        Self {
            settings,
            files: ThreadsFiles::new(settings),
        }
    }

    pub async fn enable(&self) -> Result<()> {
        match self.state()? {
            SmolqliteState::On => return Ok(()),
            SmolqliteState::Damaged => return Err(Refusal(fl!("smolqlite-replacing")).into()),
            SmolqliteState::Staged => {}
            SmolqliteState::Off => self.convert().await?,
        }
        self.switch_on().await
    }

    fn state(&self) -> Result<SmolqliteState> {
        self.files.state().map_err(|err| self.unreadable(&err))
    }

    async fn convert(&self) -> Result<()> {
        userio::log::info!("smolqlite-packing");
        let stop = StopSignal::listen()?;
        let (progress, seen) = watch::channel(ConversionProgress::default());
        let bar = Bar::show(seen);
        match self.files.convert(progress, stop.received()).await {
            Ok(_) => {
                bar.finish();
                Ok(())
            }
            Err(err) => Err(self.explain(&err)),
        }
    }

    fn explain(&self, err: &ConvertError) -> eyre::Report {
        tracing::error!(?err, "packing the threads database failed");
        let told = match err {
            ConvertError::Cancelled => return Refusal(fl!("smolqlite-cancelled")).into(),
            ConvertError::AlreadyRunning => {
                return Refusal(fl!("smolqlite-already-running")).into();
            }
            ConvertError::AlreadyPacked => return Refusal(fl!("smolqlite-already-on")).into(),
            ConvertError::NoDatabase => return Refusal(fl!("smolqlite-no-database")).into(),
            ConvertError::NoSpace { needed, available } => {
                return Refusal(fl!(
                    "smolqlite-no-space",
                    needed = needed.to_string(),
                    available = available.to_string()
                ))
                .into();
            }
            ConvertError::OtherSchema { .. } => {
                return Refusal(fl!("smolqlite-other-schema")).into();
            }
            ConvertError::Source(_) => fl!("smolqlite-unreadable"),
            ConvertError::Differs { .. } | ConvertError::Copy(_) | ConvertError::Io { .. } => {
                fl!("smolqlite-failed")
            }
        };
        Refusal(self.with_log(told)).into()
    }

    /// `told`, followed by where the log of this command is, if it has one.
    fn with_log(&self, told: String) -> String {
        let Some(log) = FileConfig::from_settings(&self.settings.logs, &self.settings.logs.ai)
        else {
            return told;
        };
        let dir = log.directory().display().to_string();
        let name = log.name().to_string_lossy().into_owned();
        format!("{told}. {}", fl!("smolqlite-log", dir = dir, name = name))
    }

    fn unreadable(&self, err: &DbError) -> eyre::Report {
        tracing::error!(?err, "failed to look at the threads database");
        Refusal(self.with_log(fl!("smolqlite-state-unreadable"))).into()
    }

    async fn restart_if_running(&self) -> Result<Option<ActiveService>> {
        let Some(service) = ActiveService::find(self.settings).await? else {
            return Ok(None);
        };
        Ok(Some(service.restart().await?))
    }

    /// If the daemon can't restart, it picks up the packed database on its next start.
    async fn switch_on(&self) -> Result<()> {
        /// The daemon switches before it opens the database, so this only has to outlast a start on
        /// a busy machine.
        const TIMEOUT: Duration = Duration::from_secs(30);
        const POLL: Duration = Duration::from_millis(50);

        let service = match self.restart_if_running().await {
            Ok(Some(service)) => service,
            Ok(None) => return Ok(()),
            Err(err) => {
                userio::log::warn!("smolqlite-daemon-not-restarted", error = err.to_string());
                return Ok(());
            }
        };

        let switched = service
            .with_logs(tokio::time::timeout(TIMEOUT, async {
                loop {
                    let starting = service.history_client().status_with_threads().await;
                    if matches!(starting, Ok((_, false))) {
                        break;
                    }
                    tokio::time::sleep(POLL).await;
                }
            }))
            .await;
        if switched.is_err() {
            tracing::warn!("the daemon was still opening the threads database after {TIMEOUT:?}");
        }
        if self.state()? != SmolqliteState::On {
            return Err(Refusal(fl!("smolqlite-not-adopted")).into());
        }
        Ok(())
    }
}

/// The progress bar of a conversion. Removed from the screen on drop, unless it finished.
struct Bar {
    bar: ProgressBar,
    _update: tokio_util::task::AbortOnDropHandle<()>,
}

impl Bar {
    fn show(mut progress: watch::Receiver<ConversionProgress>) -> Self {
        const SPIN: Duration = Duration::from_millis(100);

        let bar = ProgressBar::new(ConversionProgress::WHOLE);
        bar.set_style(
            ProgressStyle::with_template(
                "{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}]",
            )
            .expect("the template is valid")
            .progress_chars("#>-"),
        );
        bar.enable_steady_tick(SPIN);
        let update = tokio::spawn({
            let bar = bar.clone();
            async move {
                loop {
                    bar.set_position(progress.borrow_and_update().done);
                    if progress.changed().await.is_err() {
                        return;
                    }
                }
            }
        });
        Self {
            bar,
            _update: tokio_util::task::AbortOnDropHandle::new(update),
        }
    }

    /// Fill the bar, and leave it on the screen.
    fn finish(self) {
        self.bar.finish();
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        if !self.bar.is_finished() {
            self.bar.finish_and_clear();
        }
    }
}

/// The signals that ask a command to stop. Listening to them gives the command the time to delete
/// its files, and a second signal ends the command at once.
struct StopSignal {
    #[cfg(unix)]
    signals: [tokio::signal::unix::Signal; 3],
}

impl StopSignal {
    /// The exit status of a command that a signal ended.
    const STATUS: i32 = 130;

    #[cfg_attr(not(unix), expect(clippy::unnecessary_wraps, reason = "only Unix can fail"))]
    fn listen() -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};

            Ok(Self {
                signals: [
                    signal(SignalKind::interrupt())?,
                    signal(SignalKind::terminate())?,
                    signal(SignalKind::hangup())?,
                ],
            })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    async fn received(mut self) {
        self.next().await;
        // Detached, because it has to outlive the conversion. Ending the command midway loses
        // nothing: the daemon deletes the files of an unfinished conversion when it starts.
        tokio::spawn(async move {
            self.next().await;
            std::process::exit(Self::STATUS);
        });
    }

    async fn next(&mut self) {
        #[cfg(unix)]
        {
            let [interrupt, terminate, hangup] = &mut self.signals;
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
                _ = hangup.recv() => {}
            }
        }
        #[cfg(not(unix))]
        if tokio::signal::ctrl_c().await.is_err() {
            // No signal will come, so the conversion runs to its end.
            std::future::pending::<()>().await;
        }
    }
}
