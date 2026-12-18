//! Running a [`LegacyMigration`] in the background, for a process that serves while it migrates.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use atuin_common::encryption::paseto_v4;
use eyre::Result;
use futures::FutureExt as _;
use tokio::sync::watch;

use super::{
    KeySource, LegacyMigration, LegacyMigrationProgress, LegacyMigrationSnapshot,
    LegacyMigrationStats,
};
use crate::history::store::HistoryMigrationStats;
use crate::record::sqlite_store::SqliteStore;
use crate::settings::Settings;

/// How a [`LegacyMigrationTask`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MigrationOutcome {
    /// Every step ran. `stats` says what each step migrated.
    Migrated(LegacyMigrationStats),
    /// A step failed, and the failure was logged. Legacy data may still be pending.
    Failed,
}

impl MigrationOutcome {
    /// Returns how the history step of the migration ended.
    ///
    /// A failed migration reports a failed history step, because the migration may have failed
    /// in that step.
    #[must_use]
    pub const fn history(&self) -> HistoryMigrationOutcome {
        match self {
            Self::Migrated(stats) => HistoryMigrationOutcome::Migrated(stats.history),
            Self::Failed => HistoryMigrationOutcome::Failed,
        }
    }
}

/// How the history step of a [`LegacyMigrationTask`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryMigrationOutcome {
    /// The history step ran. `stats` says what it migrated.
    Migrated(HistoryMigrationStats),
    /// The migration failed before the history step returned, and the failure was logged. The
    /// history step may have migrated part of history before the failure.
    Failed,
}

/// A legacy migration that runs in the background.
///
/// Clones watch the same migration.
#[derive(Clone, Debug)]
pub struct LegacyMigrationTask {
    progress: LegacyMigrationProgress,
    /// The channel closes before [`Stage::Ended`] if the runtime drops the migration.
    stage: watch::Receiver<Stage>,
}

/// How far a [`LegacyMigrationTask`] has got.
#[derive(Debug)]
enum Stage {
    /// The steps up to the history step are running.
    BeforeHistory,
    /// The history step returned, and the later steps are running.
    HistoryMigrated(HistoryMigrationStats),
    /// The migration ended.
    Ended {
        history: HistoryMigrationOutcome,
        outcome: MigrationOutcome,
    },
}

impl LegacyMigrationTask {
    /// Spawns the migration on the current runtime, or returns a finished task if nothing is
    /// pending.
    ///
    /// The migration decrypts legacy records with `key`. Fails if the check for pending legacy
    /// data fails.
    pub async fn spawn(
        store: SqliteStore,
        settings: Arc<Settings>,
        key: paseto_v4::Key,
    ) -> Result<Self> {
        let pending = LegacyMigration::builder()
            .store(&store)
            .settings(&settings)
            .key(KeySource::Loaded(&key))
            .build()
            .has_pending_work()
            .await?;
        if !pending {
            let nothing = MigrationOutcome::Migrated(LegacyMigrationStats::default());
            return Ok(Self::ended_with(nothing));
        }

        let progress = LegacyMigrationProgress::default();
        let (stage_tx, stage) = watch::channel(Stage::BeforeHistory);
        let counted = progress.clone();
        tokio::spawn(async move {
            let migration = LegacyMigration::builder()
                .store(&store)
                .settings(&settings)
                .key(KeySource::Loaded(&key))
                .progress(&counted)
                .build();
            let history_migrated = |stats| {
                stage_tx.send_replace(Stage::HistoryMigrated(stats));
            };
            let outcome = Self::outcome_of(migration.run_reporting(history_migrated)).await;
            stage_tx.send_modify(|stage| {
                let history = match stage {
                    Stage::HistoryMigrated(stats) => HistoryMigrationOutcome::Migrated(*stats),
                    Stage::BeforeHistory | Stage::Ended { .. } => outcome.history(),
                };
                *stage = Stage::Ended { history, outcome };
            });
        });

        Ok(Self { progress, stage })
    }

    /// Runs the migration on the current task and returns how it ended.
    ///
    /// The migration decrypts legacy records with `key`. A failure or a panic is logged, as in a
    /// spawned task.
    pub async fn run_once(
        store: &SqliteStore,
        settings: &Settings,
        key: &paseto_v4::Key,
    ) -> MigrationOutcome {
        let migration = LegacyMigration::builder()
            .store(store)
            .settings(settings)
            .key(KeySource::Loaded(key))
            .build();
        Self::outcome_of(migration.run()).await
    }

    /// Awaits the migration `run`, and logs a failure or a panic.
    async fn outcome_of(
        run: impl Future<Output = Result<LegacyMigrationStats>>,
    ) -> MigrationOutcome {
        match AssertUnwindSafe(run).catch_unwind().await {
            Ok(Ok(stats)) => MigrationOutcome::Migrated(stats),
            Ok(Err(err)) => {
                tracing::warn!(
                    ?err,
                    "failed to migrate the data of an earlier Atuin version, so that data stays \
                     pending"
                );
                MigrationOutcome::Failed
            }
            Err(_) => {
                tracing::error!(
                    "the migration of the data of an earlier Atuin version panicked, so that data \
                     stays pending"
                );
                MigrationOutcome::Failed
            }
        }
    }

    /// Returns a task that has already ended with `outcome`.
    #[must_use]
    pub fn ended_with(outcome: MigrationOutcome) -> Self {
        let history = outcome.history();
        let (_, stage) = watch::channel(Stage::Ended { history, outcome });
        Self {
            progress: LegacyMigrationProgress::default(),
            stage,
        }
    }

    /// Returns whether the migration is still running.
    #[must_use]
    pub fn is_running(&self) -> bool {
        !matches!(*self.stage.borrow(), Stage::Ended { .. }) && self.stage.has_changed().is_ok()
    }

    /// Returns how many legacy records the migration has migrated so far.
    #[must_use]
    pub fn progress(&self) -> LegacyMigrationSnapshot {
        self.progress.snapshot()
    }

    /// Waits for the history step to return, or for the migration to end before that step
    /// returns. A task that panics reports [`HistoryMigrationOutcome::Failed`].
    pub async fn history_migrated(&self) -> HistoryMigrationOutcome {
        let mut stage = self.stage.clone();
        let reached = stage.wait_for(|stage| !matches!(stage, Stage::BeforeHistory)).await;
        match reached.as_deref() {
            Ok(Stage::HistoryMigrated(stats)) => HistoryMigrationOutcome::Migrated(*stats),
            Ok(Stage::Ended { history, .. }) => *history,
            Ok(Stage::BeforeHistory) | Err(_) => HistoryMigrationOutcome::Failed,
        }
    }

    /// Waits for the outcome. A task that panics reports [`MigrationOutcome::Failed`].
    pub async fn finished(&self) -> MigrationOutcome {
        let mut stage = self.stage.clone();
        let ended = stage.wait_for(|stage| matches!(stage, Stage::Ended { .. })).await;
        match ended.as_deref() {
            Ok(Stage::Ended { outcome, .. }) => outcome.clone(),
            Ok(Stage::BeforeHistory | Stage::HistoryMigrated(_)) | Err(_) => {
                MigrationOutcome::Failed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::{LegacyMigrationStats, LegacyMigrationTask, MigrationOutcome};

    /// A run that fails ends as failed, as [`LegacyMigrationTask::run_once`] reports it.
    #[rstest]
    #[tokio::test]
    async fn a_failing_run_ends_as_failed() {
        let run = async { Err::<LegacyMigrationStats, _>(eyre::eyre!("injected failure")) };

        assert_eq!(LegacyMigrationTask::outcome_of(run).await, MigrationOutcome::Failed);
    }

    /// A run that panics ends as failed, so that the panic doesn't unwind into the caller of
    /// [`LegacyMigrationTask::run_once`].
    #[rstest]
    #[tokio::test]
    async fn a_panicking_run_ends_as_failed() {
        let run = async { panic!("injected panic") };

        assert_eq!(LegacyMigrationTask::outcome_of(run).await, MigrationOutcome::Failed);
    }
}
