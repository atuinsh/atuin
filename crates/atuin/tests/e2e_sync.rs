//! `atuin sync` with a daemon running, end to end: the CLI syncs, then has the daemon rebuild its
//! search index, so what the sync downloaded is in the daemon's search straight away.

#![cfg(all(unix, feature = "daemon", feature = "ai", feature = "sync"))]

mod common;

#[allow(dead_code, reason = "shared with the AI session tests")]
#[path = "common/agents.rs"]
mod agents;
#[allow(dead_code, reason = "shared with the AI session tests")]
#[path = "common/ai.rs"]
mod ai;

use ai::{Machine, SyncServer};
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::record::{SkipReason, SkippedRecord};
use atuin_client::settings::FilterMode;
use atuin_common::encryption::paseto_v4;
use atuin_common::filter::OrFilter;
use atuin_common::path::PathBufExt as _;
use atuin_common::utils::uuid_v7;
use atuin_daemon::client::{SearchClient, SearchParams};
use atuin_domain::record::{
    HostId, RecordId, RecordIdx, RecordSeriesKey, RecordTag, RecordVersion,
};
use common::{LOCAL_TIMEOUT, SESSION, marker};
use rstest::rstest;
use uuid::Uuid;

/// Runs `op` against `machine`'s local store on a dedicated runtime and drops the store before
/// returning.
fn with_store<F, Fut, T>(machine: &Machine, op: F) -> T
where
    F: FnOnce(SqliteStore) -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let path = machine.data_dir().joined("store.db");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async move {
        let store = SqliteStore::new(path, LOCAL_TIMEOUT).await.unwrap();
        op(store).await
    })
}

fn parse_host_id(machine: &Machine) -> HostId {
    HostId(Uuid::parse_str(&machine.host_id()).unwrap())
}

/// Whether `store` holds a decoded record at `idx` in `series`.
async fn holds_decoded(store: &SqliteStore, series: &RecordSeriesKey, idx: RecordIdx) -> bool {
    let next = store.next_meta(series, idx, 1).await.unwrap();
    next.first().is_some_and(|meta| meta.idx == idx)
}

fn skipped_history_entry(host: HostId, idx: RecordIdx, reason: SkipReason) -> SkippedRecord {
    SkippedRecord {
        id: RecordId(uuid_v7()),
        idx,
        host,
        tag: RecordTag::History,
        timestamp: 0,
        version: RecordVersion::V2,
        reason,
    }
}

/// How many commands `machine`'s daemon finds for `query`. On a runtime of its own, as the sync
/// server starts its own and runtimes can't nest.
fn daemon_finds(machine: &Machine, query: &str) -> usize {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(search(machine, query))
}

async fn search(machine: &Machine, query: &str) -> usize {
    let mut client = SearchClient::new(machine.env.socket()).await.unwrap();
    let mut replies = client
        .search(SearchParams {
            query: query.to_owned(),
            query_id: 1,
            filter_mode: FilterMode::Global,
            context: None,
            shells: OrFilter::default(),
        })
        .await
        .unwrap();

    let mut found = 0;
    while let Some(reply) = replies.message().await.unwrap() {
        found += reply.ids.len();
    }
    found
}

/// A command synced down by `atuin sync` is found by the daemon's search without restarting it.
#[rstest]
fn synced_history_is_searchable_through_the_daemon() {
    let server = SyncServer::start();
    // The second machine's daemon never syncs on its own, so only `atuin sync` brings it anything.
    let (one, two) = Machine::pair_syncing(&server, 0, "enabled = true\n");

    let word = marker();
    one.env.record(&format!("echo {word}"), SESSION, one.home());
    one.run(&["sync"]);

    assert_eq!(daemon_finds(&two, &word), 0, "found before syncing");

    let synced = two.run(&["sync"]);

    assert_eq!(daemon_finds(&two, &word), 1, "sync printed:\n{synced}\n{}", two.logs());
}

/// Syncing with the wrong encryption key blocks uploads across repeated syncs.
///
/// Rekeying directly with the matching key clears the skipped rows so the next sync downloads
/// remote records and uploads local records.
#[rstest]
fn wrong_key_sync_blocks_upload_until_rekey() {
    let server = SyncServer::start();
    let (one, mut two) = Machine::pair_syncing(&server, 0, "enabled = false\n");
    let one_key = one.run(&["key"]);

    two.stop_daemon();
    two.run(&["store", "rekey"]);
    two.start_daemon();

    let word_one = marker();
    one.env.record(&format!("echo {word_one}"), SESSION, one.home());
    one.run(&["sync"]);

    let word_two = marker();
    two.env.record(&format!("echo {word_two}"), SESSION, two.home());

    let sync_one = two.atuin(&["sync"]).output().unwrap();
    let sync_one_err = ai::failed(&sync_one);
    assert!(
        sync_one_err.contains("encryption key"),
        "expected an encryption key error on Sync 1, got:\n{sync_one_err}"
    );
    one.run(&["sync"]);
    assert_eq!(daemon_finds(&one, &word_two), 0, "Sync 1 leaked local records under the wrong key");

    let sync_two = two.atuin(&["sync"]).output().unwrap();
    let sync_two_err = ai::failed(&sync_two);
    assert!(
        sync_two_err.contains("encryption key"),
        "expected an encryption key error on Sync 2, got:\n{sync_two_err}"
    );
    one.run(&["sync"]);
    assert_eq!(daemon_finds(&one, &word_two), 0, "Sync 2 leaked local records under the wrong key");

    two.stop_daemon();
    two.run(&["store", "rekey", one_key.trim()]);
    two.start_daemon();

    let sync_three = two.run(&["sync"]);
    assert_eq!(daemon_finds(&two, &word_one), 1, "Sync 3 printed:\n{sync_three}\n{}", two.logs());

    let one_synced = one.run(&["sync"]);
    assert_eq!(daemon_finds(&one, &word_two), 1, "sync printed:\n{one_synced}\n{}", one.logs());
}

/// A machine that already synced under the account key blocks uploads after a rekey to another
/// key, even though its store holds decoded records from every remote series.
#[rstest]
fn rekey_to_a_wrong_key_after_a_sync_blocks_upload() {
    let server = SyncServer::start();
    let (one, mut two) = Machine::pair_syncing(&server, 0, "enabled = false\n");
    let one_key = one.run(&["key"]);

    let word_one = marker();
    one.env.record(&format!("echo {word_one}"), SESSION, one.home());
    one.run(&["sync"]);
    let word_early = marker();
    two.env.record(&format!("echo {word_early}"), SESSION, two.home());
    let synced = two.run(&["sync"]);
    assert_eq!(daemon_finds(&two, &word_one), 1, "sync printed:\n{synced}\n{}", two.logs());
    one.run(&["sync"]);
    assert_eq!(daemon_finds(&one, &word_early), 1, "the first sync of `two` must upload");

    two.stop_daemon();
    two.run(&["store", "rekey"]);
    two.start_daemon();

    let word_two = marker();
    two.env.record(&format!("echo {word_two}"), SESSION, two.home());

    for attempt in 1..=2 {
        let sync = two.atuin(&["sync"]).output().unwrap();
        let sync_err = ai::failed(&sync);
        assert!(
            sync_err.contains("encryption key"),
            "expected an encryption key error on attempt {attempt}, got:\n{sync_err}"
        );
        one.run(&["sync"]);
        assert_eq!(
            daemon_finds(&one, &word_two),
            0,
            "attempt {attempt} uploaded local records under the wrong key"
        );
    }

    two.stop_daemon();
    two.run(&["store", "rekey", one_key.trim()]);
    two.start_daemon();

    two.run(&["sync"]);
    let one_synced = one.run(&["sync"]);
    assert_eq!(daemon_finds(&one, &word_two), 1, "sync printed:\n{one_synced}\n{}", one.logs());
}

/// After an upgrade that adds support for a previously unknown record version, `atuin sync`
/// clears the supported `unknown_version` row and downloads the record.
#[rstest]
fn sync_retries_supported_unknown_version_rows_after_upgrade() {
    let server = SyncServer::start();
    let (one, two) = Machine::pair_syncing(&server, 0, "enabled = false\n");

    let word = marker();
    one.env.record(&format!("echo {word}"), SESSION, one.home());
    one.run(&["sync"]);

    let one_host = parse_host_id(&one);
    let skipped = skipped_history_entry(one_host, 0, SkipReason::UnknownVersion);
    with_store(&two, |store| async move {
        store.push_skipped([&skipped]).await.unwrap();
    });

    let synced = two.run(&["sync"]);
    assert_eq!(daemon_finds(&two, &word), 1, "sync printed:\n{synced}\n{}", two.logs());
}

/// After an upgrade, the daemon's first sync clears the supported `unknown_version` rows and
/// downloads their records.
#[rstest]
fn daemon_sync_retries_supported_unknown_version_rows() {
    let server = SyncServer::start();
    let (one, mut two) = Machine::pair_syncing(&server, 1, "enabled = false\n");
    two.stop_daemon();

    let word = marker();
    one.env.record(&format!("echo {word}"), SESSION, one.home());
    one.run(&["sync"]);

    let one_host = parse_host_id(&one);
    let skipped = skipped_history_entry(one_host, 0, SkipReason::UnknownVersion);
    with_store(&two, |store| async move {
        store.push_skipped([&skipped]).await.unwrap();
    });

    two.start_daemon();

    ai::wait("the daemon's first sync to download the retried record", || {
        daemon_finds(&two, &word) == 1
    });
    let remaining =
        with_store(
            &two,
            |store| async move { store.skipped_counts().await.unwrap().unknown_version },
        );
    assert_eq!(remaining, 0, "the daemon's sync left unknown_version rows:\n{}", two.logs());
}

/// `atuin store pull` clears `wrong_key` rows after a key change and retries supported
/// `unknown_version` rows before diffing against the remote index.
#[rstest]
fn store_pull_clears_wrong_key_and_retries_unknown_versions() {
    let server = SyncServer::start();
    let (one, two) = Machine::pair_syncing(&server, 0, "enabled = false\n");

    let word_one = marker();
    let word_two = marker();
    one.env.record(&format!("echo {word_one}"), SESSION, one.home());
    one.env.record(&format!("echo {word_two}"), SESSION, one.home());
    one.run(&["sync"]);

    let one_host = parse_host_id(&one);
    let old_key = paseto_v4::Key::generate();
    let entries = [
        skipped_history_entry(one_host, 0, SkipReason::WrongKey),
        skipped_history_entry(one_host, 1, SkipReason::UnknownVersion),
    ];
    with_store(&two, |store| async move {
        store.note_key_and_clear_wrong_key(&old_key.key_id()).await.unwrap();
        store.push_skipped(&entries).await.unwrap();
    });

    let pulled = two.run(&["store", "pull"]);
    assert_eq!(daemon_finds(&two, &word_one), 1, "pull printed:\n{pulled}\n{}", two.logs());
    assert_eq!(daemon_finds(&two, &word_two), 1, "pull printed:\n{pulled}\n{}", two.logs());
}

/// After an upgrade clears an interior `unknown_version` row, `atuin sync` re-downloads the hole
/// even though the local maximum index already equals the remote maximum index.
#[rstest]
fn sync_retries_interior_unknown_version_hole_after_upgrade() {
    let server = SyncServer::start();
    let (one, two) = Machine::pair_syncing(&server, 0, "enabled = false\n");

    let word_zero = marker();
    let word_one = marker();
    let word_two = marker();
    one.env.record(&format!("echo {word_zero}"), SESSION, one.home());
    one.env.record(&format!("echo {word_one}"), SESSION, one.home());
    one.env.record(&format!("echo {word_two}"), SESSION, one.home());
    one.run(&["sync"]);

    let one_host = parse_host_id(&one);
    let series = RecordSeriesKey::new(one_host, RecordTag::History);
    let [h0, h2] = with_store(&one, |store| {
        let series = &series;
        async move {
            assert_eq!(store.last_idx(series).await.unwrap(), Some(2));
            let db = atuin_client::database::Sqlite::from_store(&store);
            let mut rows =
                db.range(jiff::Timestamp::UNIX_EPOCH, jiff::Timestamp::now()).await.unwrap();
            rows.sort_by_key(|row| row.timestamp);
            assert_eq!(rows.len(), 3);
            let h2 = rows.pop().unwrap();
            let _h1 = rows.pop().unwrap();
            let h0 = rows.pop().unwrap();
            [h0, h2]
        }
    });

    with_store(&two, |store| {
        let series = &series;
        async move {
            let history_store =
                atuin_client::history::store::HistoryStore::new(store.clone(), one_host);
            let pushed_zero = history_store.push(&h0).await.unwrap();
            assert_eq!(pushed_zero.idx, 0);
            let skipped = skipped_history_entry(one_host, 1, SkipReason::UnknownVersion);
            store.push_skipped([&skipped]).await.unwrap();
            let pushed_two = history_store.push(&h2).await.unwrap();
            assert_eq!(pushed_two.idx, 2);
            assert_eq!(store.status().await.unwrap().get(series), Some(2));
            assert!(!holds_decoded(&store, series, 1).await);
        }
    });
    assert_eq!(daemon_finds(&two, &word_one), 0, "interior record must be missing before sync");

    let synced = two.run(&["sync"]);
    assert_eq!(daemon_finds(&two, &word_one), 1, "sync printed:\n{synced}\n{}", two.logs());

    with_store(&two, |store| async move {
        assert!(holds_decoded(&store, &series, 1).await);
        assert!(store.skipped_counts().await.unwrap().is_empty());
        assert!(store.retry_series().await.unwrap().is_empty());
    });
}

/// `atuin store pull` validates the encryption key before clearing skipped rows or modifying
/// `retry_series`.
#[rstest]
fn store_pull_with_wrong_key_leaves_local_store_untouched() {
    let server = SyncServer::start();
    let (one, mut two) = Machine::pair_syncing(&server, 0, "enabled = false\n");

    let word = marker();
    one.env.record(&format!("echo {word}"), SESSION, one.home());
    one.run(&["sync"]);

    two.stop_daemon();
    two.run(&["store", "rekey"]);
    two.start_daemon();

    let one_host = parse_host_id(&one);
    let old_key = paseto_v4::Key::generate();
    let entries = [
        skipped_history_entry(one_host, 0, SkipReason::WrongKey),
        skipped_history_entry(one_host, 1, SkipReason::UnknownVersion),
    ];
    with_store(&two, |store| async move {
        store.note_key_and_clear_wrong_key(&old_key.key_id()).await.unwrap();
        store.push_skipped(&entries).await.unwrap();
    });

    let pull = two.atuin(&["store", "pull"]).output().unwrap();
    let pull_err = ai::failed(&pull);
    assert!(
        pull_err.contains("encryption key"),
        "expected an encryption key error on wrong-key pull, got:\n{pull_err}"
    );

    with_store(&two, |store| async move {
        let counts = store.skipped_counts().await.unwrap();
        assert_eq!(counts.wrong_key, 1);
        assert_eq!(counts.unknown_version, 1);
        assert!(store.retry_series().await.unwrap().is_empty());
    });
}

/// Running `atuin sync` without the daemon migrates legacy threads into `store.db` first.
///
/// Copies legacy `threads.db` checkpoints, decodes encrypted `ai-session` rows, moves `threads.db`
/// into `legacy/`, and syncs the migrated thread to a second machine.
#[rstest]
fn sync_migrates_legacy_ai_sessions_without_daemon() {
    use atuin_client::ai_session::{
        AiSessionDatabase, AiSessionRecord, HarnessKind, HarnessSession, Message, NativeSessionId,
        SessionFilter, SourceId,
    };
    use atuin_client::meta::MetaStore;
    use atuin_common::harnesstools::session::{Checkpoint, Content, Role};
    use atuin_domain::record::{DecryptedData, Host, Record};
    use jiff::Timestamp;

    let server = SyncServer::start();
    let one = Machine::registered_without_daemon(&server);

    let data_dir = one.data_dir();
    let legacy_threads_db = data_dir.join("threads.db");

    let handle = HarnessSession {
        harness: HarnessKind::ClaudeCode,
        session: NativeSessionId::from(format!("sync-legacy-{}", marker())),
    };
    let expected_checkpoint = Checkpoint {
        at: 2048,
        digest: 0x00ca_feba_be12_3456,
        generation: 0,
    };
    {
        let conn = rusqlite::Connection::open(&legacy_threads_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE checkpoints (
                harness INTEGER NOT NULL,
                session_id TEXT NOT NULL,
                \"offset\" INTEGER NOT NULL,
                digest INTEGER NOT NULL,
                PRIMARY KEY (harness, session_id)
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO checkpoints (harness, session_id, \"offset\", digest) VALUES (?1, ?2, \
             ?3, ?4)",
            rusqlite::params![
                handle.harness as i64,
                handle.session.as_ref(),
                expected_checkpoint.at.cast_signed(),
                expected_checkpoint.digest.cast_signed(),
            ],
        )
        .unwrap();
    }

    let prompt_text = format!("sync legacy prompt {}", marker());
    with_store(&one, |store| {
        let handle = handle.clone();
        let prompt_text = prompt_text.clone();
        async move {
            let meta =
                MetaStore::new(data_dir.join("meta.db"), &data_dir, LOCAL_TIMEOUT).await.unwrap();
            let host_id = meta.host_id().await.unwrap();
            let key = paseto_v4::Key::try_load_from_path(&data_dir.joined("key")).unwrap();
            let msg = Message::builder()
                .id(RecordId(uuid_v7()))
                .session(handle)
                .source_id(SourceId::from("sync-legacy-1".to_owned()))
                .timestamp(Timestamp::now())
                .role(Role::User)
                .content(vec![Content::Text(prompt_text)])
                .host(Some(host_id))
                .build();
            let id = msg.id;
            let timestamp = u64::try_from(msg.timestamp.as_nanosecond()).unwrap();
            let ai_record = AiSessionRecord::Message(msg);
            let version = ai_record.version();
            let payload = ai_record.serialize();
            let record = Record {
                id,
                idx: 0,
                host: Host::new(host_id),
                timestamp,
                version,
                tag: RecordTag::AiSession,
                data: DecryptedData(payload),
            }
            .encrypt(&key);
            store.push_legacy_record(&record).await.unwrap();
        }
    });

    // Run sync twice without a daemon to confirm migration and idempotence.
    one.run(&["sync"]);
    one.run(&["sync"]);

    assert!(!legacy_threads_db.exists(), "threads.db is still in the data dir after sync");
    assert!(
        one.data_dir().joined("legacy").joined("threads.db").exists(),
        "sync didn't move threads.db into legacy/"
    );
    assert!(!one.env.socket().exists(), "the daemon should not have been started");

    with_store(&one, |store| {
        let handle = &handle;
        async move {
            let db = AiSessionDatabase::from_store_read_only(&store);
            assert!(!db.has_legacy_encrypted_ai_sessions().await.unwrap());
            assert_eq!(db.checkpoint(handle).await.unwrap(), Some(expected_checkpoint));
            let sessions = db.list_sessions(&SessionFilter::default()).await.unwrap();
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].handle.session, handle.session);
        }
    });

    let two = Machine::logged_in_as(&server, &one);
    two.wait_until_said(handle.session.as_ref(), &[prompt_text]);
}

/// Key-value entries and scripts sync through `store.db` without creating `kv.db` or
/// `scripts.db`.
#[rstest]
fn kv_and_scripts_sync_through_records_db_without_separate_dbs() {
    let server = SyncServer::start();
    let (one, two) = Machine::pair_syncing(&server, 0, "enabled = false\n");

    let kv_key = format!("key-{}", marker());
    let kv_value = format!("val-{}", marker());
    one.run(&["kv", "set", "--namespace", "e2e", "--key", &kv_key, &kv_value]);

    let script_name = format!("deploy-{}", marker());
    let script_body = format!("echo script-{}\n", marker());
    let script_file = one.home().join("script.sh");
    std::fs::write(&script_file, &script_body).unwrap();
    let script_path = script_file.to_str().unwrap();
    one.run(&[
        "scripts",
        "new",
        &script_name,
        "--description",
        "Sync test script",
        "--tags",
        "ops",
        "--shebang",
        "#!/usr/bin/env bash",
        "--script",
        script_path,
        "--no-edit",
    ]);

    one.run(&["sync"]);
    two.run(&["sync"]);

    let got_kv = two.run(&["kv", "get", "--namespace", "e2e", &kv_key]);
    assert_eq!(got_kv.trim(), kv_value);
    let kv_list = two.run(&["kv", "list", "--namespace", "e2e"]);
    assert!(
        kv_list.lines().any(|line| line.trim() == kv_key),
        "expected synced kv key in list, got:\n{kv_list}"
    );

    let got_script = two.run(&["scripts", "get", "--script", &script_name]);
    assert!(
        got_script.contains("#!/usr/bin/env bash"),
        "expected shebang in synced script, got:\n{got_script}"
    );
    assert!(
        got_script.contains(script_body.trim()),
        "expected body in synced script, got:\n{got_script}"
    );

    let got_yaml = two.run(&["scripts", "get", &script_name]);
    assert!(
        got_yaml.contains("Sync test script"),
        "expected description in synced script YAML, got:\n{got_yaml}"
    );
    assert!(got_yaml.contains("- ops"), "expected tag in synced script YAML, got:\n{got_yaml}");

    let scripts_list = two.run(&["scripts", "list"]);
    assert!(
        scripts_list.contains(&script_name),
        "expected synced script in list, got:\n{scripts_list}"
    );

    two.run(&["kv", "rebuild"]);
    two.run(&["store", "rebuild", "scripts"]);
    two.run(&["dotfiles", "alias", "list"]);
    two.run(&["dotfiles", "var", "list"]);

    // Run a second sync round to confirm that repeated syncs keep the same state and never create
    // separate databases.
    one.run(&["sync"]);
    two.run(&["sync"]);
    assert_eq!(two.run(&["kv", "get", "--namespace", "e2e", &kv_key]).trim(), kv_value);

    for (label, machine) in [("machine one", &one), ("machine two", &two)] {
        assert!(!machine.data_dir().joined("kv.db").exists(), "{label} created kv.db");
        assert!(!machine.data_dir().joined("scripts.db").exists(), "{label} created scripts.db");
    }
}

/// Legacy `history.db` rows and legacy encrypted `History` records migrate into `store.db`,
/// sync cleanly across machines, and blank their stored payloads when deleted.
#[rstest]
fn legacy_history_db_and_encrypted_records_migrate_cleanly() {
    use atuin_client::history::store::{HistoryRecord, HistoryStore, LegacyHistoryState};
    use atuin_client::history::{AuthorKind, History, Version};
    use atuin_client::legacy_migration::test_support::write_legacy_history_db;
    use atuin_domain::record::{CmdOrigin, Host, Record};
    use jiff::Timestamp;

    let server = SyncServer::start();
    let mut one = Machine::registered_without_daemon(&server);
    let data_dir = one.data_dir();
    let legacy_history_db = data_dir.join("history.db");

    let db_marker = marker();
    let enc_marker = marker();
    let legacy_db_cmd = format!("echo legacy-db-{db_marker}");
    let legacy_enc_cmd = format!("echo legacy-enc-{enc_marker}");

    let legacy_db_entry: History = History::daemon()
        .timestamp(Timestamp::now())
        .command(&legacy_db_cmd)
        .cwd("/legacy/db")
        .session(SESSION)
        .cmd_origin(CmdOrigin::try_from("legacy-host:legacy-user").unwrap())
        .shell("bash")
        .author("legacy-user")
        .author_kind(Some(AuthorKind::User))
        .build()
        .into();
    write_legacy_history_db(&legacy_history_db, &legacy_db_entry);

    let legacy_enc_entry: History = History::daemon()
        .timestamp(Timestamp::now())
        .command(&legacy_enc_cmd)
        .cwd("/legacy/secret")
        .session(SESSION)
        .cmd_origin(CmdOrigin::try_from("legacy-host:legacy-user").unwrap())
        .shell("zsh")
        .author("legacy-user")
        .intent("secret-intent")
        .author_kind(Some(AuthorKind::User))
        .build()
        .into();

    let legacy_enc_id = legacy_enc_entry.id;
    with_store(&one, |store| {
        let data_dir = one.data_dir();
        async move {
            let meta = atuin_client::meta::MetaStore::new(
                data_dir.join("meta.db"),
                &data_dir,
                LOCAL_TIMEOUT,
            )
            .await
            .unwrap();
            let one_host = meta.host_id().await.unwrap();
            let key = paseto_v4::Key::try_load_from_path(&data_dir.joined("key")).unwrap();
            let encrypted = Record::builder()
                .host(Host::new(one_host))
                .idx(0)
                .version(Version::LATEST.record_version())
                .tag(RecordTag::History)
                .data(HistoryRecord::Create(legacy_enc_entry).serialize().unwrap())
                .build()
                .encrypt(&key);
            store.push_legacy_record(&encrypted).await.unwrap();
        }
    });

    // Listing history triggers CLI legacy migration without starting the daemon.
    let mut list = one.atuin(&["history", "list", "--cmd-only"]);
    list.env("ATUIN_SESSION", SESSION);
    let listed = common::output(list);
    assert!(listed.lines().any(|line| line == legacy_db_cmd), "missing legacy db row:\n{listed}");
    assert!(
        listed.lines().any(|line| line == legacy_enc_cmd),
        "missing legacy encrypted row:\n{listed}"
    );
    assert!(!legacy_history_db.exists(), "history.db is still in the data dir after migration");
    assert!(
        one.data_dir().joined("legacy").joined("history.db").exists(),
        "the migration didn't move history.db into legacy/"
    );
    assert!(!one.env.socket().exists(), "the daemon should not have been started");

    with_store(&one, |store| async move {
        assert_eq!(HistoryStore::legacy_state(&store).await.unwrap(), LegacyHistoryState::Clean);
    });

    // Sync twice without the daemon to confirm migration uploads cleanly and is idempotent.
    one.run(&["sync"]);
    one.run(&["sync"]);

    // Start the daemon on machine one, verify both legacy entries are searchable, then delete one.
    one.start_daemon();
    assert_eq!(daemon_finds(&one, &db_marker), 1);
    assert_eq!(daemon_finds(&one, &enc_marker), 1);

    let mut delete = one.atuin(&["search", "--delete", &enc_marker]);
    delete.env("ATUIN_SESSION", SESSION);
    common::output(delete);

    assert_eq!(daemon_finds(&one, &enc_marker), 0);
    assert_eq!(daemon_finds(&one, &db_marker), 1);

    // Inspect `history_entries` and `history_deletes` in `store.db` directly to verify payload
    // blanking on disk.
    let assert_entry_blanked = |machine: &Machine| {
        #[derive(Debug, PartialEq, Eq)]
        struct EntryPayload {
            command: String,
            cwd: String,
            intent: Option<String>,
            session: String,
        }

        let conn = rusqlite::Connection::open(machine.data_dir().joined("store.db")).unwrap();
        let history_id = legacy_enc_id.to_string();
        let row = conn
            .query_row(
                "SELECT command, cwd, intent, session FROM history_entries WHERE history_id = ?1",
                [history_id.as_str()],
                |row| {
                    Ok(EntryPayload {
                        command: row.get(0)?,
                        cwd: row.get(1)?,
                        intent: row.get(2)?,
                        session: row.get(3)?,
                    })
                },
            )
            .unwrap();
        assert_eq!(row, EntryPayload {
            command: String::new(),
            cwd: String::new(),
            intent: None,
            session: String::new(),
        });

        let delete_count: i64 = conn
            .query_row(
                "SELECT count(*) FROM history_deletes WHERE history_id = ?1",
                [history_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(delete_count, 1);
    };
    assert_entry_blanked(&one);

    // Sync the delete to a second machine and verify both live state and blanked payload match.
    one.run(&["sync"]);
    let two = Machine::logged_in_as(&server, &one);
    two.run(&["sync"]);

    assert_eq!(daemon_finds(&two, &db_marker), 1);
    assert_eq!(daemon_finds(&two, &enc_marker), 0);
    assert_entry_blanked(&two);

    // Machine two never had legacy databases, so it has neither `history.db` nor `legacy/`.
    assert!(!two.data_dir().joined("history.db").exists(), "machine two created history.db");
    assert!(!two.data_dir().joined("legacy").exists(), "machine two created legacy/");
}

struct PrePhase1Seed {
    history_cmd: String,
    legacy_db_cmd: String,
    kv_key: String,
    kv_value: String,
    script_name: String,
    script_body: String,
    thread_handle: atuin_client::ai_session::HarnessSession,
    thread_prompt: String,
    thread_checkpoint: atuin_common::harnesstools::session::Checkpoint,
}

impl PrePhase1Seed {
    /// A seed whose commands, names and values no other test uses.
    fn unique() -> Self {
        use atuin_client::ai_session::{HarnessKind, HarnessSession, NativeSessionId};
        use atuin_common::harnesstools::session::Checkpoint;

        Self {
            history_cmd: format!("echo pre-phase-1-enc-{}", marker()),
            legacy_db_cmd: format!("echo pre-phase-1-db-{}", marker()),
            kv_key: format!("upgrade-key-{}", marker()),
            kv_value: format!("upgrade-val-{}", marker()),
            script_name: format!("upgrade-script-{}", marker()),
            script_body: format!("echo upgrade-script-{}\n", marker()),
            thread_handle: HarnessSession {
                harness: HarnessKind::ClaudeCode,
                session: NativeSessionId::from(format!("pre-phase-1-thread-{}", marker())),
            },
            thread_prompt: format!("pre-phase-1 prompt {}", marker()),
            thread_checkpoint: Checkpoint {
                at: 4096,
                digest: 0x0012_3456_789a_bcde,
                generation: 0,
            },
        }
    }
}

/// The host id of the machine whose data directory is `data_dir`.
fn host_id_in(data_dir: &std::path::Path) -> HostId {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async move {
        let meta =
            atuin_client::meta::MetaStore::new(data_dir.join("meta.db"), data_dir, LOCAL_TIMEOUT)
                .await
                .unwrap();
        meta.host_id().await.unwrap()
    })
}

/// Replaces `store.db` in `data_dir` with the databases of an install of an earlier version, which
/// hold `seed` encrypted under `key`.
fn install_pre_phase_1_data(
    data_dir: &std::path::Path,
    key: &paseto_v4::Key,
    seed: &PrePhase1Seed,
) {
    let host_id = host_id_in(data_dir);
    // Registering the machine created `store.db`. An install of an earlier version has only
    // `records.db`.
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(data_dir.join(format!("store.db{suffix}")));
    }
    create_pre_phase_1_records_db(&data_dir.join("records.db"), host_id, key, seed);
    create_legacy_old_dbs(data_dir, seed);
}

fn insert_pre_phase_1_blob_row(
    conn: &rusqlite::Connection,
    record: &atuin_domain::record::Record<paseto_v4::EncryptedData>,
) {
    let bytes = paseto_v4::EncryptedBytes::try_from(&record.data).unwrap();
    conn.execute(
        "INSERT INTO store (id, idx, host, tag, timestamp, version, data, cek)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            record.id.0.as_hyphenated().to_string(),
            i64::try_from(record.idx).unwrap(),
            record.host.id.0.as_hyphenated().to_string(),
            record.tag.as_str(),
            i64::try_from(record.timestamp).unwrap(),
            record.version.as_str(),
            bytes.data.as_slice(),
            bytes.cek.as_slice(),
        ],
    )
    .unwrap();
}

fn insert_pre_phase_1_text_row(
    conn: &rusqlite::Connection,
    record: &atuin_domain::record::Record<paseto_v4::EncryptedData>,
) {
    conn.execute(
        "INSERT INTO store (id, idx, host, tag, timestamp, version, data, cek)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            record.id.0.as_hyphenated().to_string(),
            i64::try_from(record.idx).unwrap(),
            record.host.id.0.as_hyphenated().to_string(),
            record.tag.as_str(),
            i64::try_from(record.timestamp).unwrap(),
            record.version.as_str(),
            record.data.raw.as_str(),
            record.data.cek.as_str(),
        ],
    )
    .unwrap();
}

fn create_pre_phase_1_records_db(
    records_db: &std::path::Path,
    host_id: HostId,
    key: &paseto_v4::Key,
    seed: &PrePhase1Seed,
) {
    use atuin_client::ai_session::{AiSessionRecord, Message, SourceId};
    use atuin_client::history::store::HistoryRecord;
    use atuin_client::history::{AuthorKind, History, Version};
    use atuin_client::kv::KvRecord;
    use atuin_client::scripts::{Script, ScriptRecord};
    use atuin_common::harnesstools::session::{Content, Role};
    use atuin_domain::record::{CmdOrigin, DecryptedData, Host, Record};
    use jiff::Timestamp;
    use sha2::Digest as _;

    struct MigrationSpec {
        version: i64,
        description: &'static str,
        sql: &'static str,
    }

    const PRE_PHASE_1_MIGRATIONS: [MigrationSpec; 3] = [
        MigrationSpec {
            version: 20_230_531_212_437,
            description: "create-records",
            sql: include_str!(
                "../../atuin-client/record-migrations/20230531212437_create-records.sql"
            ),
        },
        MigrationSpec {
            version: 20_231_127_090_831,
            description: "create-store",
            sql: include_str!(
                "../../atuin-client/record-migrations/20231127090831_create-store.sql"
            ),
        },
        MigrationSpec {
            version: 20_260_723_000_000,
            description: "store tag index",
            sql: include_str!(
                "../../atuin-client/record-migrations/20260723000000_store_tag_index.sql"
            ),
        },
    ];

    for suffix in ["", "-wal", "-shm"] {
        let mut path = records_db.as_os_str().to_os_string();
        path.push(suffix);
        let _ = std::fs::remove_file(path);
    }

    let conn = rusqlite::Connection::open(records_db).unwrap();
    conn.execute_batch(
        "CREATE TABLE _sqlx_migrations (
            version BIGINT PRIMARY KEY,
            description TEXT NOT NULL,
            installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
            success BOOLEAN NOT NULL,
            checksum BLOB NOT NULL,
            execution_time BIGINT NOT NULL
        );",
    )
    .unwrap();

    for migration in PRE_PHASE_1_MIGRATIONS {
        conn.execute_batch(migration.sql).unwrap();
        let checksum = sha2::Sha384::digest(migration.sql.as_bytes());
        conn.execute(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, \
             execution_time)
             VALUES (?1, ?2, 1, ?3, 0)",
            rusqlite::params![migration.version, migration.description, checksum.as_slice()],
        )
        .unwrap();
    }

    let history_entry: History = History::daemon()
        .timestamp(Timestamp::now())
        .command(&seed.history_cmd)
        .cwd("/upgrade/history")
        .session(SESSION)
        .cmd_origin(CmdOrigin::try_from("upgrade-host:upgrade-user").unwrap())
        .shell("bash")
        .author("upgrade-user")
        .author_kind(Some(AuthorKind::User))
        .build()
        .into();
    let history_rec = Record::builder()
        .host(Host::new(host_id))
        .idx(0)
        .version(Version::LATEST.record_version())
        .tag(RecordTag::History)
        .data(HistoryRecord::Create(history_entry).serialize().unwrap())
        .build()
        .encrypt(key);
    insert_pre_phase_1_blob_row(&conn, &history_rec);

    let kv_record = KvRecord::builder()
        .namespace("upgrade".to_owned())
        .key(seed.kv_key.clone())
        .value(Some(seed.kv_value.clone()))
        .build();
    let kv_rec = Record::builder()
        .host(Host::new(host_id))
        .idx(0)
        .version(RecordVersion::V1)
        .tag(RecordTag::Kv)
        .data(kv_record.serialize().unwrap())
        .build()
        .encrypt(key);
    insert_pre_phase_1_text_row(&conn, &kv_rec);

    let script = Script::builder()
        .name(seed.script_name.clone())
        .description("Pre-Phase-1 script".to_owned())
        .shebang("#!/usr/bin/env bash".to_owned())
        .script(seed.script_body.clone())
        .build();
    let script_rec = Record::builder()
        .host(Host::new(host_id))
        .idx(0)
        .version(RecordVersion::V0)
        .tag(RecordTag::Script)
        .data(ScriptRecord::Create(script).serialize().unwrap())
        .build()
        .encrypt(key);
    insert_pre_phase_1_blob_row(&conn, &script_rec);

    let msg = Message::builder()
        .id(RecordId(uuid_v7()))
        .session(seed.thread_handle.clone())
        .source_id(SourceId::from("pre-phase-1-msg-1".to_owned()))
        .timestamp(Timestamp::now())
        .role(Role::User)
        .content(vec![Content::Text(seed.thread_prompt.clone())])
        .host(Some(host_id))
        .build();
    let msg_id = msg.id;
    let msg_timestamp = u64::try_from(msg.timestamp.as_nanosecond()).unwrap();
    let ai_record = AiSessionRecord::Message(msg);
    let ai_version = ai_record.version();
    let ai_payload = ai_record.serialize();
    let ai_rec = Record {
        id: msg_id,
        idx: 0,
        host: Host::new(host_id),
        timestamp: msg_timestamp,
        version: ai_version,
        tag: RecordTag::AiSession,
        data: DecryptedData(ai_payload),
    }
    .encrypt(key);
    insert_pre_phase_1_blob_row(&conn, &ai_rec);

    let custom_rec = Record::builder()
        .host(Host::new(host_id))
        .idx(0)
        .version(RecordVersion::V0)
        .tag(RecordTag::Other("pre-phase-1-custom".to_owned()))
        .data(DecryptedData(b"custom-payload".to_vec()))
        .build()
        .encrypt(key);
    insert_pre_phase_1_blob_row(&conn, &custom_rec);
}

fn create_legacy_old_dbs(data_dir: &std::path::Path, seed: &PrePhase1Seed) {
    use atuin_client::history::{AuthorKind, History};
    use atuin_domain::record::CmdOrigin;
    use jiff::Timestamp;

    let legacy_history_entry: History = History::daemon()
        .timestamp(Timestamp::now())
        .command(&seed.legacy_db_cmd)
        .cwd("/upgrade/legacy-db")
        .session(SESSION)
        .cmd_origin(CmdOrigin::try_from("upgrade-host:upgrade-user").unwrap())
        .shell("zsh")
        .author("upgrade-user")
        .author_kind(Some(AuthorKind::User))
        .build()
        .into();
    {
        let conn = rusqlite::Connection::open(data_dir.join("history.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE history (
                id TEXT PRIMARY KEY,
                timestamp INTEGER NOT NULL,
                duration INTEGER NOT NULL,
                exit INTEGER NOT NULL,
                command TEXT NOT NULL,
                cwd TEXT NOT NULL,
                session TEXT NOT NULL,
                hostname TEXT NOT NULL,
                deleted_at INTEGER,
                author TEXT,
                intent TEXT,
                shell TEXT,
                author_kind INTEGER
            );",
        )
        .unwrap();
        let timestamp = i64::try_from(legacy_history_entry.timestamp.as_nanosecond()).unwrap();
        let author_kind = legacy_history_entry.author_kind.map(|kind| i64::from(kind.as_u8()));
        let legacy_id = legacy_history_entry.id.to_string();
        conn.execute(
            "INSERT INTO history (
                id, timestamp, duration, exit, command, cwd, session, hostname,
                deleted_at, author, intent, shell, author_kind
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, NULL, ?10, ?11)",
            rusqlite::params![
                legacy_id.as_str(),
                timestamp,
                legacy_history_entry.duration,
                legacy_history_entry.exit,
                legacy_history_entry.command.as_str(),
                legacy_history_entry.cwd.as_str(),
                legacy_history_entry.session.as_str(),
                legacy_history_entry.cmd_origin.as_str(),
                legacy_history_entry.author.as_str(),
                legacy_history_entry.shell.as_deref(),
                author_kind,
            ],
        )
        .unwrap();
    }

    for legacy_name in ["kv.db", "scripts.db"] {
        std::fs::write(data_dir.join(legacy_name), b"legacy").unwrap();
    }

    {
        let conn = rusqlite::Connection::open(data_dir.join("threads.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE checkpoints (
                harness INTEGER NOT NULL,
                session_id TEXT NOT NULL,
                \"offset\" INTEGER NOT NULL,
                digest INTEGER NOT NULL,
                PRIMARY KEY (harness, session_id)
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO checkpoints (harness, session_id, \"offset\", digest)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                seed.thread_handle.harness as i64,
                seed.thread_handle.session.as_ref(),
                seed.thread_checkpoint.at.cast_signed(),
                seed.thread_checkpoint.digest.cast_signed(),
            ],
        )
        .unwrap();
    }
}

/// Verifies upgrading a pre-Phase-1 `records.db` and legacy SQLite files end to end.
///
/// Checks that every record tag migrates cleanly, that the old database files move unchanged into
/// `legacy/`, and that `verify`, `compact`, and `rekey` succeed afterwards.
#[rstest]
fn pre_phase_1_records_db_and_old_dbs_upgrade_cleanly() {
    use atuin_client::ai_session::{AiSessionDatabase, SessionFilter};

    let server = SyncServer::start();
    let one = Machine::registered_without_daemon(&server);
    let data_dir = one.data_dir();
    let original_key = paseto_v4::Key::try_load_from_path(&data_dir.join("key")).unwrap();
    let seed = PrePhase1Seed::unique();
    install_pre_phase_1_data(&data_dir, &original_key, &seed);
    let old_dbs = ["records.db", "history.db", "kv.db", "scripts.db", "threads.db"];
    let old_db_bytes: Vec<Vec<u8>> =
        old_dbs.iter().map(|name| std::fs::read(data_dir.join(name)).unwrap()).collect();

    // Run sync twice without a daemon to create `store.db`, migrate every tag, and verify
    // idempotence.
    one.run(&["sync"]);
    one.run(&["sync"]);
    assert!(!one.env.socket().exists(), "sync should not have started the daemon");

    // Verify that `store.db` holds the log without ciphertext, and that every legacy payload was
    // migrated or skipped.
    {
        let conn = rusqlite::Connection::open(data_dir.join("store.db")).unwrap();
        let mut stmt =
            conn.prepare("SELECT name FROM pragma_table_info('store') ORDER BY cid").unwrap();
        let columns: Vec<String> =
            stmt.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(columns, ["id", "idx", "host", "tag", "timestamp", "version", "skipped"]);

        let legacy_payloads: i64 = conn
            .query_row("SELECT count(*) FROM legacy_store_payloads", [], |row| row.get(0))
            .unwrap();
        assert_eq!(legacy_payloads, 0);

        let custom_skipped: String = conn
            .query_row(
                "SELECT skipped FROM store
                 WHERE tag = (SELECT id FROM record_tags WHERE tag = 'pre-phase-1-custom')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(custom_skipped, "unknown_version");
    }

    // Every database of the earlier version moves into `legacy/` unchanged, so that the user can
    // move it back.
    let legacy_dir = data_dir.join("legacy");
    for (old_db, bytes) in old_dbs.iter().zip(&old_db_bytes) {
        assert!(!data_dir.join(old_db).exists(), "{old_db} is still in the data dir");
        assert_eq!(&std::fs::read(legacy_dir.join(old_db)).unwrap(), bytes, "{old_db} changed");
    }

    // All migrated data should be readable locally.
    let mut list_cmd = one.atuin(&["history", "list", "--cmd-only"]);
    list_cmd.env("ATUIN_SESSION", SESSION);
    let listed = common::output(list_cmd);
    assert!(
        listed.lines().any(|line| line == seed.history_cmd),
        "missing migrated encrypted history:\n{listed}"
    );
    assert!(
        listed.lines().any(|line| line == seed.legacy_db_cmd),
        "missing migrated history.db entry:\n{listed}"
    );

    let got_kv = one.run(&["kv", "get", "--namespace", "upgrade", &seed.kv_key]);
    assert_eq!(got_kv.trim(), seed.kv_value);

    let got_script = one.run(&["scripts", "get", "--script", &seed.script_name]);
    assert!(got_script.contains(seed.script_body.trim()), "missing migrated script:\n{got_script}");

    with_store(&one, |store| {
        let handle = &seed.thread_handle;
        let expected_checkpoint = seed.thread_checkpoint;
        async move {
            let db = AiSessionDatabase::from_store_read_only(&store);
            assert!(!db.has_legacy_encrypted_ai_sessions().await.unwrap());
            assert_eq!(db.checkpoint(handle).await.unwrap(), Some(expected_checkpoint));
            let sessions = db.list_sessions(&SessionFilter::default()).await.unwrap();
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].handle.session, handle.session);
        }
    });

    // A second machine logging into the same account receives all upgraded data.
    let two = Machine::logged_in_as(&server, &one);
    two.run(&["sync"]);
    let mut two_history_cmd = two.atuin(&["history", "list", "--cmd-only"]);
    two_history_cmd.env("ATUIN_SESSION", SESSION);
    let two_listed = common::output(two_history_cmd);
    assert!(
        two_listed.lines().any(|line| line == seed.history_cmd),
        "second machine missing synced encrypted history:\n{two_listed}"
    );
    assert!(
        two_listed.lines().any(|line| line == seed.legacy_db_cmd),
        "second machine missing synced legacy history.db entry:\n{two_listed}"
    );
    assert_eq!(
        two.run(&["kv", "get", "--namespace", "upgrade", &seed.kv_key]).trim(),
        seed.kv_value
    );
    assert!(
        two.run(&["scripts", "get", "--script", &seed.script_name])
            .contains(seed.script_body.trim())
    );
    two.wait_until_said(seed.thread_handle.session.as_ref(), &[seed.thread_prompt]);

    // `store verify` and `store compact` succeed on the upgraded store.
    let verify_ok = common::messages(one.atuin(&["store", "verify"]));
    assert!(verify_ok.contains("Local store verified OK"), "{verify_ok}");

    let mut compact_cmd = one.atuin(&["store", "compact"]);
    compact_cmd.env("ATUIN_DAEMON__ENABLED", "false");
    let compact_ok = common::messages(compact_cmd);
    assert!(compact_ok.contains("Compacted local store"), "{compact_ok}");

    // Seeding a `wrong_key` skipped row makes `store verify` log failure, and `store rekey`
    // succeeds and clears the `wrong_key` row while keeping the `unknown_version` row intact.
    let remote_host = HostId(uuid_v7());
    let wrong_key_row = skipped_history_entry(remote_host, 0, SkipReason::WrongKey);
    with_store(&one, |store| async move {
        store.push_skipped([&wrong_key_row]).await.unwrap();
    });

    let verify_failed = common::messages(one.atuin(&["store", "verify"]));
    assert!(verify_failed.contains("failed to verify local store"), "{verify_failed}");
    assert!(verify_failed.contains("wrong_key=1"), "{verify_failed}");

    one.run(&["store", "rekey"]);
    assert!(!one.env.socket().exists(), "rekey should not have started a stopped daemon");

    let rotated_key = paseto_v4::Key::try_load_from_path(&data_dir.joined("key")).unwrap();
    assert_ne!(rotated_key, original_key);

    with_store(&one, |store| async move {
        let counts = store.skipped_counts().await.unwrap();
        assert_eq!(counts.wrong_key, 0);
        assert_eq!(counts.corrupt, 0);
        assert_eq!(counts.unknown_version, 1);
    });

    let verify_after_rekey = common::messages(one.atuin(&["store", "verify"]));
    assert!(verify_after_rekey.contains("Local store verified OK"), "{verify_after_rekey}");
}

/// A read-only data directory with legacy data pending still shows the migrated history.
///
/// The commands that read KV and scripts refuse to read the tags that hold pending records, and
/// `sync` refuses to upload anything until the pending records are migrated.
#[rstest]
fn read_only_data_dir_with_pending_legacy_data() {
    use atuin_client::legacy_migration::test_support::push_legacy_small_tag_records;
    use atuin_client::record::sync::SyncError;
    use atuin_client::stores::PendingLegacyData;
    use atuin_common::test_utils::ReadOnlyTree;

    let server = SyncServer::start();
    let one = Machine::registered_without_daemon(&server);
    let data_dir = one.data_dir();
    let host_id = host_id_in(&data_dir).0.as_hyphenated().to_string();
    let key = paseto_v4::Key::try_load_from_path(&data_dir.join("key")).unwrap();
    let seed = PrePhase1Seed::unique();
    install_pre_phase_1_data(&data_dir, &key, &seed);
    let list = || {
        let mut list = one.atuin(&["history", "list", "--cmd-only"]);
        list.env("ATUIN_SESSION", SESSION);
        common::output(list)
    };
    // The first command opens `store.db` and migrates the data of the earlier version.
    list();
    // Another machine wrote a KV record and a script under the same key, and an older Atuin synced
    // them down.
    with_store(&one, |store| async move {
        push_legacy_small_tag_records(&store, HostId(uuid_v7()), &key).await;
    });
    let two = Machine::logged_in_as(&server, &one);
    let server_holds_one = || {
        two.run(&["sync"]);
        two.run(&["store", "status"]).contains(&host_id)
    };

    {
        let Some(_locked) = ReadOnlyTree::lock(&data_dir) else {
            return;
        };

        let listed = list();
        assert!(listed.lines().any(|line| line == seed.history_cmd), "{listed}");
        assert!(listed.lines().any(|line| line == seed.legacy_db_cmd), "{listed}");

        for (args, tag) in [
            (&["kv", "get", "--namespace", "app", "theme"][..], RecordTag::Kv),
            (&["scripts", "list"][..], RecordTag::Script),
            (&["store", "rebuild", "scripts"][..], RecordTag::Script),
        ] {
            let err = ai::failed(&one.atuin(args).output().unwrap());
            let pending = PendingLegacyData { tag }.to_string();
            assert!(err.contains(&pending), "{args:?}: expected {pending:?}, got:\n{err}");
        }

        let sync = one.atuin(&["sync"]).output().unwrap();
        let sync_err = ai::failed(&sync);
        let refused = SyncError::LegacyDataPending.to_string();
        assert!(sync_err.contains(&refused), "expected {refused:?}, got:\n{sync_err}");
        assert!(!server_holds_one(), "the refused sync uploaded records");
    }

    // Once the directory is writable, the next command migrates the pending records and sync
    // uploads.
    one.run(&["sync"]);
    assert!(server_holds_one(), "sync didn't upload after the migration");
}
