//! Background worker which periodically syncs data with the main server.

use std::num::NonZeroU32;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use atuin_client::database::Sqlite;
use atuin_client::history::live_changes::LiveHistoryChanges;
use atuin_client::legacy_migration::LegacyMigrationTask;
use atuin_client::record::sync::{
    ClientSource, SyncError as ClientSyncError, SyncOutcome, SyncSession,
};
use atuin_client::settings::{Settings, SyncMode};
use atuin_common::futures::Backoff;
use tokio::time;

use crate::daemon::DaemonHandle;
use crate::history_journal::HistoryJournal;
use crate::search::{RebuildSettings, SharedSearchIndex};

/// Cap on the exponential backoff between failed sync attempts. Once a failing sync has ramped to
/// this interval it keeps retrying at that cadence until it succeeds -- it is never abandoned, and
/// the ramp is never reset out from under an ongoing outage.
const MAX_BACKOFF: Duration = Duration::from_mins(30);

/// Factor by which the sync retry backoff grows after each failure.
const BACKOFF_FACTOR: NonZeroU32 = NonZeroU32::new(2).unwrap();

/// How often the loop re-checks settings while periodic sync is disabled (`sync_frequency = 0`).
const DISABLED_SYNC_POLL: Duration = Duration::from_secs(300);

/// How often the loop checks for a sign-in while signed out: `atuin login` doesn't tell the
/// daemon, and the first sync shouldn't wait out a whole interval.
const SIGNED_OUT_POLL: Duration = Duration::from_secs(10);

/// Owns everything the sync loop needs across ticks.
pub struct Worker {
    handle: DaemonHandle,
    /// Reloads the search index after the worker migrates pending legacy data before a sync.
    journal: Arc<HistoryJournal>,
    index: Arc<SharedSearchIndex>,
}

/// Why a single [`Worker::sync_once`] attempt did not complete a sync.
#[derive(Debug, thiserror::Error)]
pub enum SyncTickError {
    #[error("failed to check login status: {0}")]
    LoginCheck(eyre::Report),
    #[error("not logged in")]
    NotLoggedIn,
    #[error("sync failed: {0}")]
    Sync(#[from] ClientSyncError),
}

impl SyncTickError {
    /// Emit the failure at a level matching its severity.
    fn log(&self) {
        match self {
            // The worker has logged why the migration failed before it tried to sync.
            Self::Sync(ClientSyncError::LegacyDataPending) => tracing::warn!("{self}"),
            Self::Sync(_) => tracing::error!("{self}"),
            Self::LoginCheck(_) => tracing::warn!("{self}"),
            Self::NotLoggedIn => tracing::debug!("{self}"),
        }
    }
}

impl From<SyncTickError> for ControlFlow<()> {
    /// A failed sync is transient - retry it with backoff. Anything else means there is nothing
    /// to sync right now, so stop retrying and resume the normal cadence.
    fn from(err: SyncTickError) -> Self {
        match err {
            SyncTickError::Sync(ClientSyncError::Disabled)
            | SyncTickError::LoginCheck(_)
            | SyncTickError::NotLoggedIn => Self::Break(()),
            SyncTickError::Sync(_) => Self::Continue(()),
        }
    }
}

impl Worker {
    /// Creates a new background sync worker for `handle`, `journal` and `index`.
    #[must_use]
    pub const fn new(
        handle: DaemonHandle,
        journal: Arc<HistoryJournal>,
        index: Arc<SharedSearchIndex>,
    ) -> Self {
        Self {
            handle,
            journal,
            index,
        }
    }

    /// Waits for `migration` to end, then runs the sync engine forever.
    pub async fn run_after(self, migration: LegacyMigrationTask) {
        migration.finished().await;
        self.run().await;
    }

    /// Runs the sync engine in the background.
    ///
    /// This blocks the active task forever.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn run(self) {
        loop {
            let settings = self.handle.settings().await.clone();

            let Some(interval) = settings.daemon.sync_frequency else {
                tracing::debug!("periodic sync disabled (sync_frequency = 0)");
                time::sleep(DISABLED_SYNC_POLL).await;
                continue;
            };
            let interval = interval.get();

            if periodic_sync_enabled(&settings) {
                let backoff = Backoff::Exponential {
                    initial: interval,
                    max: MAX_BACKOFF,
                    factor: BACKOFF_FACTOR,
                };
                // Retry a transient failure forever, ramping to MAX_BACKOFF and holding there until
                // it succeeds. Crucially there is no episode timeout: the old `retry(.., timeout)`
                // both abandoned a still-failing sync (resetting the ramp) and could cancel a tick
                // mid-build -- the two regressions this refactor introduced.
                backoff.retry_forever(|| self.sync_tick()).await;
            } else {
                tracing::debug!("periodic sync disabled, skipping periodic sync tick");
            }

            let settings = self.handle.settings().await.clone();
            let wait = match settings.logged_in().await {
                Ok(false) => SIGNED_OUT_POLL,
                _ => settings.daemon.sync_frequency.map_or(DISABLED_SYNC_POLL, |f| f.get()),
            };
            tokio::select! {
                () = time::sleep(wait) => {}
                () = self.handle.sync_requested() => {}
            }
        }
    }

    /// Run one [`Self::sync_once`] with the latest settings, log any failure, and translate it
    /// into a retry decision.
    ///
    /// Re-reading settings before each attempt ensures that switching `sync.mode`, turning
    /// `auto_sync` off, or disabling periodic sync takes effect between retries.
    async fn sync_tick(&self) -> ControlFlow<()> {
        let settings = self.handle.settings().await.clone();
        if !periodic_sync_enabled(&settings) {
            tracing::debug!("periodic sync disabled, stopping sync retries");
            return ControlFlow::Break(());
        }
        // Box the per-tick sync future to keep the long-lived `Worker::run` future shallow.
        match Box::pin(self.sync_once(&settings)).await {
            Ok(()) => ControlFlow::Break(()),
            Err(err) => {
                err.log();
                err.into()
            }
        }
    }

    /// Attempt a single sync.
    #[tracing::instrument(level = "debug", skip_all)]
    async fn sync_once(&self, settings: &Arc<Settings>) -> Result<(), SyncTickError> {
        let logged_in = settings.logged_in().await.map_err(SyncTickError::LoginCheck)?;

        if !logged_in {
            return Err(SyncTickError::NotLoggedIn);
        }
        self.migrate_pending(settings).await;

        let caps = self.handle.caps();
        if !caps.is_fetched()
            && let Err(e) = caps.refresh().await
        {
            tracing::warn!("failed to fetch the server's capabilities: {e}");
        }

        // Perform the sync
        //
        // TODO(markovejnovic): The fact that we rebuild the SyncSession on every single iteration
        //                      of the loop feels wrong to me, but the legacy behavior was this, and
        //                      in favor of not breaking anything, I prefer to keep it this way.
        let session = SyncSession::builder()
            .store(self.handle.store().clone())
            .client_source(ClientSource::FromSettings {
                settings,
                caps: Some(self.handle.caps().clone()),
            })
            .build()
            .connect()
            .await?;
        let mut outcome = SyncOutcome::default();
        let sync_result = session.keyed(self.handle.encryption_key()).sync_into(&mut outcome).await;

        // The outcome holds the changes of every page that committed, even if the sync failed
        // later.
        repair_search_index(&self.index, self.handle.history_db(), outcome.history_changes).await;

        sync_result?;

        tracing::info!(
            uploaded = outcome.uploaded,
            downloaded = outcome.downloaded.len(),
            "sync complete"
        );

        // Store sync time
        if let Err(e) = settings.save_sync_time().await {
            tracing::error!("failed to save sync time: {e}");
        }

        Ok(())
    }

    /// Migrates the legacy data that an earlier migration left pending, if any, and reloads the
    /// search index unless the migration left history unchanged.
    ///
    /// A failed migration logs a warning. Sync then refuses to upload until a later migration
    /// succeeds.
    async fn migrate_pending(&self, settings: &Settings) {
        let store = self.handle.store();
        match store.has_any_legacy_payloads().await {
            Ok(true) => {}
            Ok(false) => return,
            Err(err) => {
                tracing::warn!(?err, "failed to check for pending legacy data");
                return;
            }
        }
        let key = self.handle.encryption_key();
        let outcome = LegacyMigrationTask::run_once(store, settings, key).await;
        self.journal.after_history_migration(outcome.history(), &settings.search).await;
    }
}

/// Whether periodic encrypted-record sync is allowed to run under `settings`.
fn periodic_sync_enabled(settings: &Settings) -> bool {
    settings.auto_sync
        && settings.sync.mode != SyncMode::Off
        && settings.daemon.sync_frequency.is_some()
}

/// Applies `changes` to `index` after sync has changed live history in `db`.
///
/// See [`SharedSearchIndex::sync_changes`] for when the whole index is rebuilt from `db` instead.
async fn repair_search_index(index: &SharedSearchIndex, db: &Sqlite, changes: LiveHistoryChanges) {
    let latest = |settings: RebuildSettings<'_>| Some(settings.latest.clone());
    index.sync_changes(db, changes, latest).await;
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::ops::ControlFlow;
    use std::sync::Arc;
    use std::time::Duration;

    use atuin_client::database::Sqlite;
    use atuin_client::history::live_changes::LiveHistoryChanges;
    use atuin_client::history::store::{HistoryRecord, HistoryStore};
    use atuin_client::history::{AuthorKind, History, HistoryId};
    use atuin_client::legacy_migration::test_support::{
        LegacyMigrationWriteBlock, push_legacy_history_record, push_legacy_unsupported_record,
        sample_history,
    };
    use atuin_client::legacy_migration::{LegacyMigrationTask, MigrationOutcome};
    use atuin_client::record::sqlite_store::SqliteStore;
    use atuin_client::record::sync::SyncError as ClientSyncError;
    use atuin_client::settings::{Settings, SyncMode, SyncProtocol};
    use atuin_client::stores::Stores;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::api::{ATUIN_CARGO_VERSION, ATUIN_HEADER_VERSION};
    use atuin_domain::record::{
        CmdOrigin, Host, HostId, Record, RecordSeriesKey, RecordStatus, RecordTag, RecordVersion,
    };
    use jiff::{SignedDuration, Timestamp};
    use rstest::{fixture, rstest};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{SyncTickError, Worker, periodic_sync_enabled, repair_search_index};
    use crate::search::{RebuiltIndex, SearchIndex, SearchIndexSettings, SharedSearchIndex};
    use crate::test_support::{fail_marking_skipped, settings_in};
    use crate::{Daemon, DaemonHandle, HistoryJournal, OutputCaptureEngine};

    struct SyncTestEnv {
        history_store: HistoryStore,
        db: Sqlite,
    }

    #[fixture]
    async fn sync_env() -> SyncTestEnv {
        let store = SqliteStore::in_memory(Duration::from_secs(5)).await.unwrap();
        let db = Sqlite::from_store(&store);
        let history_store = HistoryStore::new(store, HostId(uuid_v7()));
        SyncTestEnv { history_store, db }
    }

    fn history_at(command: &str, timestamp: Timestamp) -> History {
        History::daemon()
            .timestamp(timestamp)
            .command(command)
            .cwd("/tmp")
            .session(uuid_v7().as_simple().to_string())
            .cmd_origin(CmdOrigin::try_from("test-host:test-user").unwrap())
            .shell("bash")
            .author("test-user")
            .build()
            .into()
    }

    async fn add_index_only_sentinel(index: &SharedSearchIndex, command: &str) {
        let sentinel = history_at(command, Timestamp::now());
        let permit = index.begin_add().await;
        permit.register([&sentinel]);
        permit.add_history([&sentinel]);
    }

    /// Synced creates and deletes update the index in place without reloading it.
    ///
    /// New commands are added, invocation counts are adjusted, commands whose last run was deleted
    /// are removed, and non-indexable entries are skipped.
    #[rstest]
    #[tokio::test]
    async fn repair_search_index_updates_synced_creates_and_deletes_in_place(
        #[future(awt)] sync_env: SyncTestEnv,
    ) {
        let base = Timestamp::now() - SignedDuration::from_secs(10);
        let existing = history_at("echo existing", base);
        let multi_a = history_at("echo multi", base + SignedDuration::from_secs(1));
        let multi_b = history_at("echo multi", base + SignedDuration::from_secs(2));
        let doomed = history_at("echo doomed", base + SignedDuration::from_secs(3));

        sync_env.history_store.push_batch([&existing, &multi_a, &multi_b, &doomed]).await.unwrap();

        let index = SharedSearchIndex::unfilled(SearchIndexSettings::default());
        index.fill(&sync_env.db).await.unwrap();
        // Only the index has this entry, so a full reload would drop it.
        add_index_only_sentinel(&index, "echo sentinel").await;

        let synced_new = history_at("echo synced-new", base + SignedDuration::from_secs(4));
        let synced_existing = history_at("echo existing", base + SignedDuration::from_secs(5));
        let mut synced_agent = history_at("echo agent-only", base + SignedDuration::from_secs(6));
        synced_agent.author_kind = Some(AuthorKind::Agent);
        sync_env
            .history_store
            .push_batch([&synced_new, &synced_existing, &synced_agent])
            .await
            .unwrap();
        sync_env.history_store.delete_batch([multi_a.id, doomed.id]).await.unwrap();

        let changes = LiveHistoryChanges::Listed {
            created: vec![synced_new.id, synced_existing.id, synced_agent.id],
            changed_commands: HashSet::from(["echo multi".to_owned(), "echo doomed".to_owned()]),
        };
        repair_search_index(&index, &sync_env.db, changes).await;

        let guard = index.read();
        assert_eq!(guard.invocations("echo synced-new"), 1);
        assert_eq!(guard.invocations("echo existing"), 2);
        assert_eq!(guard.invocations("echo multi"), 1);
        assert_eq!(guard.invocations("echo doomed"), 0);
        assert_eq!(guard.invocations("echo agent-only"), 0);
        assert_eq!(guard.invocations("echo sentinel"), 1, "index updated in place");
    }

    /// Empty changes leave the search index untouched.
    #[rstest]
    #[tokio::test]
    async fn repair_search_index_skips_empty_changes(#[future(awt)] sync_env: SyncTestEnv) {
        let index = SharedSearchIndex::from(SearchIndex::default());
        add_index_only_sentinel(&index, "echo sentinel").await;

        repair_search_index(&index, &sync_env.db, LiveHistoryChanges::default()).await;

        assert_eq!(index.read().invocations("echo sentinel"), 1);
    }

    /// Repairing synced creates and deletes during a pending rebuild supersedes the stale rebuild.
    ///
    /// Falling back to a newer rebuild ensures that synced creates stay searchable and synced
    /// deletes are not resurrected when the older rebuild finishes.
    #[rstest]
    #[tokio::test]
    async fn repair_search_index_supersedes_concurrent_pending_rebuild(
        #[future(awt)] sync_env: SyncTestEnv,
    ) {
        let base = Timestamp::now() - SignedDuration::from_secs(10);
        let kept = history_at("echo kept", base);
        let doomed = history_at("echo doomed", base + SignedDuration::from_secs(1));
        sync_env.history_store.push_batch([&kept, &doomed]).await.unwrap();

        let index = SharedSearchIndex::unfilled(SearchIndexSettings::default());
        index.fill(&sync_env.db).await.unwrap();

        // Start and load a rebuild before sync commits its create and delete.
        let stale_rebuild = index.start_test_rebuild().await;
        let stale_loaded = stale_rebuild.load(&sync_env.db).await.unwrap();
        assert_eq!(stale_loaded.invocations("echo kept"), 1);
        assert_eq!(stale_loaded.invocations("echo doomed"), 1);
        assert_eq!(stale_loaded.invocations("echo synced-new"), 0);

        let synced_new = history_at("echo synced-new", base + SignedDuration::from_secs(2));
        sync_env.history_store.push(&synced_new).await.unwrap();
        sync_env.history_store.delete(doomed.id).await.unwrap();

        let changes = LiveHistoryChanges::Listed {
            created: vec![synced_new.id],
            changed_commands: HashSet::from(["echo doomed".to_owned()]),
        };
        repair_search_index(&index, &sync_env.db, changes).await;

        // The older rebuild is superseded when it installs afterwards, so that the repaired index
        // keeps the synced changes.
        assert!(matches!(stale_rebuild.install(stale_loaded).await, RebuiltIndex::Superseded(_)));

        let guard = index.read();
        assert_eq!(guard.invocations("echo kept"), 1);
        assert_eq!(guard.invocations("echo synced-new"), 1);
        assert_eq!(guard.invocations("echo doomed"), 0);
    }

    /// A synced create whose entry isn't live is skipped. A command that changed is read again from
    /// live history, so a created run of that command is counted once.
    #[rstest]
    #[tokio::test]
    async fn repair_search_index_skips_tombstones_and_counts_created_runs_once(
        #[future(awt)] sync_env: SyncTestEnv,
    ) {
        let base = Timestamp::now() - SignedDuration::from_secs(10);
        let existing = history_at("echo existing", base);
        let mut tombstone = history_at("echo deleted", base + SignedDuration::from_secs(1));
        tombstone.deleted_at = Some(Timestamp::now());

        sync_env.history_store.push(&existing).await.unwrap();
        let index = SharedSearchIndex::unfilled(SearchIndexSettings::default());
        index.fill(&sync_env.db).await.unwrap();
        assert_eq!(index.read().invocations("echo existing"), 1);

        // A tombstone entry stays out of live history.
        sync_env.history_store.push(&tombstone).await.unwrap();
        let created = history_at("echo existing", base + SignedDuration::from_secs(2));
        sync_env.history_store.push(&created).await.unwrap();

        let changes = LiveHistoryChanges::Listed {
            created: vec![tombstone.id, created.id],
            changed_commands: HashSet::from(["echo existing".to_owned()]),
        };
        repair_search_index(&index, &sync_env.db, changes).await;

        let guard = index.read();
        assert_eq!(guard.invocations("echo existing"), 2);
        assert_eq!(guard.invocations("echo deleted"), 0);
    }

    /// A worker over a daemon whose settings sync with a mock server, as a signed-in user.
    struct WorkerEnv {
        _tmp: tempfile::TempDir,
        server: MockServer,
        settings: Arc<Settings>,
        handle: DaemonHandle,
        index: Arc<SharedSearchIndex>,
        worker: Worker,
    }

    #[fixture]
    async fn worker_env() -> WorkerEnv {
        let tmp = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let mut settings = settings_in(tmp.path());
        settings.sync_address = server.uri().parse().unwrap();
        settings.sync_protocol = SyncProtocol::Legacy;
        let settings = Arc::new(settings);
        settings.meta_store().await.unwrap().save_session(&"test-token".into()).await.unwrap();

        let store = SqliteStore::new(settings.store_path(), Duration::from_secs(5)).await.unwrap();
        let host_id = settings.host_id().await.unwrap();
        let stores = Stores::from_parts(store, host_id);
        let daemon = Daemon::builder(Arc::clone(&settings)).stores(stores).build().unwrap();
        let handle = daemon.handle();
        let index = Arc::new(SharedSearchIndex::unfilled(SearchIndexSettings::default()));
        let journal = Arc::new(HistoryJournal::new(
            handle.caps().clone(),
            handle.stores(),
            Arc::clone(&index),
            OutputCaptureEngine::nop(),
        ));
        let worker = Worker::new(handle.clone(), journal, Arc::clone(&index));

        Mock::given(method("GET"))
            .and(path("/api/v0/capabilities"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        WorkerEnv {
            _tmp: tmp,
            server,
            settings,
            handle,
            index,
            worker,
        }
    }

    impl WorkerEnv {
        /// Loads the search index from the history that is stored so far.
        async fn fill_index(&self) {
            self.index.fill(self.handle.history_db()).await.unwrap();
        }

        /// Stores a legacy encrypted history record of `command`, as an earlier version did.
        /// Returns the id of its history entry.
        async fn push_legacy_history(&self, command: &str) -> HistoryId {
            let host_id = self.handle.stores().host_id();
            let entry = sample_history(command);
            let key = self.handle.encryption_key();
            push_legacy_history_record(self.handle.store(), host_id, key, &entry).await;
            entry.id
        }

        /// Stores a legacy encrypted record with a tag that this build doesn't recognize. The
        /// migration marks such a record skipped after the migration has migrated history.
        async fn push_legacy_unsupported(&self) {
            let host_id = self.handle.stores().host_id();
            let key = self.handle.encryption_key();
            push_legacy_unsupported_record(self.handle.store(), host_id, key, "future-widget")
                .await;
        }

        /// Spawns the legacy migration that the daemon runs at startup.
        async fn spawn_migration(&self) -> LegacyMigrationTask {
            let store = self.handle.store().clone();
            let key = self.handle.encryption_key().clone();
            LegacyMigrationTask::spawn(store, Arc::clone(&self.settings), key).await.unwrap()
        }

        /// Answers the status request of a sync with `status`.
        async fn remote_status(&self, status: &RecordStatus) {
            Mock::given(method("GET"))
                .and(path("/api/v0/record"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header(ATUIN_HEADER_VERSION, ATUIN_CARGO_VERSION)
                        .set_body_json(status),
                )
                .mount(&self.server)
                .await;
        }

        /// Answers each upload with `status`.
        async fn upload_answers(&self, status: u16) {
            Mock::given(method("POST"))
                .and(path("/api/v0/record"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&self.server)
                .await;
        }

        /// Returns how many uploads the mock server received.
        async fn uploads(&self) -> usize {
            let requests = self.server.received_requests().await.unwrap();
            requests
                .iter()
                .filter(|request| {
                    request.method == wiremock::http::Method::POST
                        && request.url.path() == "/api/v0/record"
                })
                .count()
        }
    }

    /// History that the worker migrated before a sync reaches the search index, even if a later
    /// step of that migration failed.
    #[rstest]
    #[tokio::test]
    async fn history_that_a_failed_retry_migrated_is_searchable(
        #[future(awt)] worker_env: WorkerEnv,
    ) {
        let env = worker_env;
        let id = env.push_legacy_history("echo legacy-history").await;
        env.push_legacy_unsupported().await;
        env.fill_index().await;
        env.remote_status(&RecordStatus::new()).await;
        env.upload_answers(200).await;
        {
            let _block = LegacyMigrationWriteBlock::install(&env.settings.store_path());
            let migration = env.spawn_migration().await;
            assert_eq!(migration.finished().await, MigrationOutcome::Failed);
        }
        assert_eq!(env.index.read().invocations("echo legacy-history"), 0);
        fail_marking_skipped(&env.settings.store_path()).await;

        let err = env.worker.sync_once(&env.settings).await.unwrap_err();

        assert!(matches!(err, SyncTickError::Sync(ClientSyncError::LegacyDataPending)), "{err:?}");
        assert!(env.handle.history_db().load(id).await.unwrap().is_some(), "history migrated");
        assert_eq!(env.index.read().invocations("echo legacy-history"), 1);
    }

    /// A worker migrates the legacy data that the startup migration left pending before the
    /// worker syncs, so that the sync uploads the migrated data.
    #[rstest]
    #[tokio::test]
    async fn the_sync_worker_migrates_pending_data_before_it_syncs(
        #[future(awt)] worker_env: WorkerEnv,
    ) {
        let env = worker_env;
        env.push_legacy_history("echo legacy-history").await;
        env.fill_index().await;
        env.remote_status(&RecordStatus::new()).await;
        env.upload_answers(200).await;
        {
            let _block = LegacyMigrationWriteBlock::install(&env.settings.store_path());
            let migration = env.spawn_migration().await;
            assert_eq!(migration.finished().await, MigrationOutcome::Failed);
        }
        assert!(env.handle.store().has_any_legacy_payloads().await.unwrap());
        assert_eq!(env.index.read().invocations("echo legacy-history"), 0);

        env.worker.sync_once(&env.settings).await.unwrap();

        assert!(!env.handle.store().has_any_legacy_payloads().await.unwrap());
        assert_eq!(env.index.read().invocations("echo legacy-history"), 1);
        assert_eq!(env.uploads().await, 1);
    }

    /// When a sync download commits history before a subsequent upload fails, `Worker::sync_once`
    /// still repairs the search index with the downloaded command before returning the error.
    #[rstest]
    #[tokio::test]
    async fn sync_once_repairs_search_index_when_upload_fails_after_history_download(
        #[future(awt)] worker_env: WorkerEnv,
    ) {
        let env = worker_env;

        // Seed a local history entry so that sync schedules an upload after the download phase.
        let local_history = env.handle.stores().history();
        let local_entry = history_at("echo local-pending", Timestamp::now());
        local_history.push(&local_entry).await.unwrap();
        env.fill_index().await;
        assert_eq!(env.index.read().invocations("echo local-pending"), 1);
        assert_eq!(env.index.read().invocations("echo synced-before-upload-fail"), 0);

        let remote_host = HostId(uuid_v7());
        let remote_series = RecordSeriesKey::new(remote_host, RecordTag::History);
        let remote_entry = history_at("echo synced-before-upload-fail", Timestamp::now());
        let remote_record = Record::builder()
            .host(Host::new(remote_host))
            .version(RecordVersion::V2)
            .tag(RecordTag::History)
            .idx(0)
            .data(HistoryRecord::Create(remote_entry.clone()).serialize().unwrap())
            .build()
            .encrypt(env.handle.encryption_key());

        env.remote_status(&RecordStatus::from_points([(remote_series, 0)])).await;
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .and(query_param("host", remote_host.to_string()))
            .and(query_param("tag", RecordTag::History.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(vec![remote_record]))
            .mount(&env.server)
            .await;
        env.upload_answers(503).await;

        let err = env.worker.sync_once(&env.settings).await.unwrap_err();
        assert!(
            matches!(err, SyncTickError::Sync(ClientSyncError::RemoteRequestError { .. })),
            "{err:?}"
        );

        let loaded = env.handle.history_db().load(remote_entry.id).await.unwrap();
        assert_eq!(loaded, Some(remote_entry));
        assert_eq!(env.index.read().invocations("echo synced-before-upload-fail"), 1);
    }

    #[rstest]
    #[case::full_enabled(true, SyncMode::Full, true)]
    #[case::upload_enabled(true, SyncMode::Upload, true)]
    #[case::download_enabled(true, SyncMode::Download, true)]
    #[case::off_disables(true, SyncMode::Off, false)]
    #[case::auto_sync_false_disables(false, SyncMode::Full, false)]
    fn periodic_sync_enabled_respects_auto_sync_and_mode(
        #[case] auto_sync: bool,
        #[case] mode: SyncMode,
        #[case] expected: bool,
    ) {
        let mut settings = Settings::utc();
        settings.auto_sync = auto_sync;
        settings.sync.mode = mode;
        assert_eq!(periodic_sync_enabled(&settings), expected);
    }

    #[rstest]
    fn disabled_sync_error_stops_retries() {
        let flow: ControlFlow<()> = SyncTickError::Sync(ClientSyncError::Disabled).into();
        assert_eq!(flow, ControlFlow::Break(()));
    }
}
