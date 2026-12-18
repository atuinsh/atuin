//! Migration of the data that earlier Atuin versions stored encrypted or in separate databases.
//!
//! Earlier versions stored every record encrypted in `records.db`, and kept decoded copies in
//! `history.db`, `kv.db`, `scripts.db` and the threads databases. The first open of `store.db`
//! copies the encrypted records of `records.db` into it. [`LegacyMigration`] then decodes those
//! records, and imports what `history.db` and the threads databases hold that the records lack.
//! Once `store.db` holds the data of an old database, the migration moves that database into a
//! `legacy/` folder beside it. Later runs then never read the old database again. Atuin keeps every
//! old database, so that the user can go back to an earlier version.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use atuin_common::encryption::paseto_v4;
use atuin_domain::record::HostId;
use eyre::{Context as _, Result};
use typed_builder::TypedBuilder;

#[cfg(feature = "ai")]
use crate::ai_session::{
    AiSessionDatabase, AiSessionStore, LegacyMigrationStats as AiSessionMigrationStats,
    pending_legacy_sidecar_paths,
};
use crate::history::store::{
    HistoryMigrationStats, HistoryStore, LegacyHistoryState, pending_legacy_history_db_path,
};
use crate::record::sqlite_store::{SmallTagsMigrationStats, SqliteStore};
use crate::settings::Settings;

mod retire;
mod task;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(feature = "ai")]
pub(crate) use self::retire::retire_database;
pub use self::task::{HistoryMigrationOutcome, LegacyMigrationTask, MigrationOutcome};

/// Where [`LegacyMigration`] gets the encryption key that decrypts legacy records.
#[derive(Clone, Copy)]
pub enum KeySource<'k> {
    /// Use this key.
    Loaded(&'k paseto_v4::Key),
    /// Load the key from [`Settings::key_path`] when legacy encrypted records need it.
    KeyFile,
}

/// How many legacy records a [`LegacyMigration`] has migrated, at one point in time.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LegacyMigrationSnapshot {
    /// The legacy records that the migration decoded or marked skipped so far.
    pub processed: u64,
    /// The legacy records that were pending when the migration started.
    pub total: u64,
}

/// The progress of a running [`LegacyMigration`], which other tasks can read.
///
/// Clones share the counts.
#[derive(Debug, Clone, Default)]
pub struct LegacyMigrationProgress {
    processed: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
}

impl LegacyMigrationProgress {
    /// Starts the count over, with `total` legacy records to migrate.
    fn start(&self, total: u64) {
        self.processed.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    /// Counts `count` more legacy records as migrated.
    pub(crate) fn advance(&self, count: u64) {
        self.processed.fetch_add(count, Ordering::Relaxed);
    }

    /// Returns the counts now.
    #[must_use]
    pub fn snapshot(&self) -> LegacyMigrationSnapshot {
        LegacyMigrationSnapshot {
            processed: self.processed.load(Ordering::Relaxed),
            total: self.total.load(Ordering::Relaxed),
        }
    }
}

/// Counts of the legacy data that one [`LegacyMigration::run`] migrated, for each tag.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LegacyMigrationStats {
    pub small_tags: SmallTagsMigrationStats,
    pub history: HistoryMigrationStats,
    #[cfg(feature = "ai")]
    pub ai_sessions: AiSessionMigrationStats,
    /// Legacy rows with tags that this build doesn't recognize, which were marked skipped.
    pub unsupported_tags: u64,
}

/// One-time migration of legacy data into `store.db`.
///
/// [`Self::run`] works in this order, and stops at the first step that fails:
///
/// 1. Key-value, script and dotfiles records.
/// 2. History records and packfile manifests. Then import the rows of `history.db` that never
///    synced, once.
/// 3. Thread records and the checkpoints of the legacy threads databases, if the `ai` feature is
///    on. The databases are imported once. This step also builds the thread search indexes if they
///    don't cover every stored thread. If a compaction is pending, the step packs every stored
///    message before it compacts the store. For example, importing messages leaves a compaction
///    pending.
/// 4. Records with tags that this build doesn't recognize. These records are marked skipped.
/// 5. Move each old database whose data `store.db` holds into a `legacy/` folder beside it. A
///    failed move logs a warning, and a later run tries the move again.
///
/// Each step returns early without loading the key or the host id when its data is already
/// migrated. Steps that migrate any records vacuum the store afterwards.
#[derive(TypedBuilder)]
pub struct LegacyMigration<'a> {
    store: &'a SqliteStore,
    settings: &'a Settings,
    key: KeySource<'a>,
    /// Counts the legacy records that the run migrates.
    #[builder(default, setter(strip_option))]
    progress: Option<&'a LegacyMigrationProgress>,
    #[builder(default, setter(skip))]
    loaded_key: OnceLock<paseto_v4::Key>,
    #[builder(default, setter(skip))]
    host_id: OnceLock<HostId>,
}

impl LegacyMigration<'_> {
    /// Migrates all pending legacy data and returns what was migrated.
    ///
    /// A clean store returns [`LegacyMigrationStats::default`] without loading the key or the host
    /// id. Legacy encrypted records need the key. They fail the run if [`KeySource::KeyFile`] is set
    /// and the key file is missing or invalid.
    ///
    /// A read-only store stays unchanged, so that commands that only read still run with a
    /// read-only home directory. On a read-only store, the run returns
    /// [`LegacyMigrationStats::default`], and logs a warning if legacy data is pending.
    pub async fn run(self) -> Result<LegacyMigrationStats> {
        self.run_reporting(|_| {}).await
    }

    /// Runs the migration as [`Self::run`] does, and calls `history_migrated` with what the
    /// history step migrated once that step returns.
    async fn run_reporting(
        self,
        history_migrated: impl FnOnce(HistoryMigrationStats),
    ) -> Result<LegacyMigrationStats> {
        if self.store.is_read_only() {
            if self.has_pending_work().await? {
                tracing::warn!(
                    "skipping legacy data migration because the record store is read-only"
                );
            }
            return Ok(LegacyMigrationStats::default());
        }

        if let Some(progress) = self.progress {
            progress.start(self.store.legacy_payload_count().await?);
        }
        let small_tags = self.migrate_small_tags().await?;
        let history = self.migrate_history().await?;
        history_migrated(history);
        let stats = LegacyMigrationStats {
            small_tags,
            history,
            #[cfg(feature = "ai")]
            ai_sessions: self.migrate_ai_sessions().await?,
            unsupported_tags: self.migrate_unsupported_tags().await?,
        };
        retire::retire_imported_databases(self.store, self.settings).await;

        Ok(stats)
    }

    /// Returns whether any step of [`Self::run`] has legacy data to migrate.
    async fn has_pending_work(&self) -> Result<bool> {
        Ok(self.store.has_any_legacy_payloads().await?
            || pending_legacy_history_db_path(self.settings, self.store).await?.is_some()
            || self.has_pending_thread_work().await?)
    }

    /// Returns whether the thread step has work that the legacy payloads don't show: legacy
    /// threads databases to import, or thread search indexes to build.
    #[cfg(feature = "ai")]
    async fn has_pending_thread_work(&self) -> Result<bool> {
        Ok(!pending_legacy_sidecar_paths(self.settings, self.store).await?.is_empty()
            || AiSessionDatabase::from_store_read_only(self.store).needs_migration().await?)
    }

    #[cfg(not(feature = "ai"))]
    #[expect(clippy::unused_async, reason = "builds with the `ai` feature await a query")]
    async fn has_pending_thread_work(&self) -> Result<bool> {
        Ok(false)
    }

    fn key(&self) -> Result<&paseto_v4::Key> {
        match self.key {
            KeySource::Loaded(key) => Ok(key),
            KeySource::KeyFile => {
                if let Some(key) = self.loaded_key.get() {
                    return Ok(key);
                }
                let key = paseto_v4::Key::try_load_from_path(&self.settings.key_path)
                    .context("could not load encryption key")?;
                Ok(self.loaded_key.get_or_init(|| key))
            }
        }
    }

    async fn host_id(&self) -> Result<HostId> {
        if let Some(host_id) = self.host_id.get() {
            return Ok(*host_id);
        }
        let host_id = self.settings.host_id().await?;
        Ok(*self.host_id.get_or_init(|| host_id))
    }

    async fn migrate_small_tags(&self) -> Result<SmallTagsMigrationStats> {
        let stats = if self.store.has_legacy_encrypted_small_tags().await? {
            self.store.migrate_legacy_small_tags(self.key()?, self.progress).await?
        } else {
            SmallTagsMigrationStats::default()
        };
        if stats.migrated > 0 || stats.skipped > 0 {
            tracing::info!(
                migrated = stats.migrated,
                skipped = stats.skipped,
                "migrated legacy key-value, script, and dotfiles records"
            );
        }

        Ok(stats)
    }

    async fn migrate_history(&self) -> Result<HistoryMigrationStats> {
        let state = HistoryStore::legacy_state(self.store).await?;
        let legacy_path = pending_legacy_history_db_path(self.settings, self.store).await?;
        let key = match state {
            LegacyHistoryState::Clean if legacy_path.is_none() => {
                return Ok(HistoryMigrationStats::default());
            }
            LegacyHistoryState::EncryptedHistory => Some(self.key()?),
            LegacyHistoryState::Clean | LegacyHistoryState::PackfilesOnly => None,
        };

        let history_store = HistoryStore::new(self.store.clone(), self.host_id().await?);
        let stats = history_store.migrate_legacy_history(key, legacy_path, self.progress).await?;
        if stats != HistoryMigrationStats::default() {
            tracing::info!(
                migrated_records = stats.migrated_records,
                skipped_records = stats.skipped_records,
                imported_legacy_rows = stats.imported_legacy_rows,
                "migrated legacy history records"
            );
        }

        Ok(stats)
    }

    #[cfg(feature = "ai")]
    async fn migrate_ai_sessions(&self) -> Result<AiSessionMigrationStats> {
        let legacy_sidecars = pending_legacy_sidecar_paths(self.settings, self.store).await?;
        let needs_migration =
            AiSessionDatabase::from_store_read_only(self.store).needs_migration().await?;
        if legacy_sidecars.is_empty() && !needs_migration {
            return Ok(AiSessionMigrationStats::default());
        }

        let records = AiSessionStore::builder()
            .store(self.store.clone())
            .db(AiSessionDatabase::from_store(self.store)?)
            .host_id(self.host_id().await?)
            .build();
        let stats =
            records.migrate_legacy_records(self.key()?, &legacy_sidecars, self.progress).await?;
        tracing::info!(
            migrated = stats.migrated,
            skipped = stats.skipped,
            log_only = stats.log_only,
            checkpoints_copied = stats.checkpoints_copied,
            "migrated legacy ai-session records"
        );

        Ok(stats)
    }

    async fn migrate_unsupported_tags(&self) -> Result<u64> {
        if !self.store.has_legacy_unsupported_tags().await? {
            return Ok(0);
        }

        let migrated =
            self.store.migrate_legacy_unsupported_tags(Some(self.key()?), self.progress).await?;
        if migrated > 0 {
            tracing::info!(migrated, "migrated legacy records with unrecognized tags");
        }

        Ok(migrated)
    }
}

#[cfg(test)]
mod tests;
