//! Tests for opening a store, its schema, and `delete_all`.

use super::*;
use crate::history::store::CommandHash;

#[rstest]
#[tokio::test]
async fn threads_migration_creates_tables_and_store_meta_columns(
    #[future(awt)] store: SqliteStore,
) {
    #[derive(sqlx::FromRow)]
    struct StoreMetaThreadsRow {
        threads_schema_version: i64,
        threads_revision: i64,
    }

    let meta: StoreMetaThreadsRow = db::query_as(
        "select threads_schema_version, threads_revision from store_meta where id = 0",
    )
    .fetch_one(store.sqlite().pool())
    .await
    .unwrap();
    assert_eq!(meta.threads_schema_version, THREADS_SCHEMA_VERSION);
    assert_eq!(meta.threads_revision, 0);

    let tables: Vec<String> =
        db::query_scalar("select name from sqlite_master where type = 'table' order by name")
            .fetch_all(store.sqlite().pool())
            .await
            .unwrap();
    for expected in [
        "sessions",
        "interned",
        "thread_messages",
        "calls",
        "regrouped",
        "checkpoints",
        "messages_fts",
        "sessions_fts",
        "msg_meta",
    ] {
        assert!(
            tables.iter().any(|name| name == expected),
            "expected table {expected} in {tables:?}"
        );
    }

    let indexes: Vec<String> =
        db::query_scalar("select name from sqlite_master where type = 'index' order by name")
            .fetch_all(store.sqlite().pool())
            .await
            .unwrap();
    for expected in [
        "sessions_harness_updated_at",
        "sessions_updated_at",
        "sessions_root",
        "sessions_parent",
        "sessions_copy_of",
        "thread_messages_canonical_session_source",
        "thread_messages_session_timestamp",
        "thread_messages_harness_turn_session",
    ] {
        assert!(
            indexes.iter().any(|name| name == expected),
            "expected index {expected} in {indexes:?}"
        );
    }

    let triggers: Vec<String> =
        db::query_scalar("select name from sqlite_master where type = 'trigger'")
            .fetch_all(store.sqlite().pool())
            .await
            .unwrap();
    assert!(
        triggers.iter().any(|name| name == "sessions_regrouped"),
        "expected trigger sessions_regrouped in {triggers:?}"
    );
}

#[derive(Debug, Clone, Copy)]
enum MemoryOpenMode {
    InMemory,
    ColonMemory,
    SqliteMemoryUrl,
}

#[rstest]
#[case::in_memory(MemoryOpenMode::InMemory)]
#[case::colon_memory(MemoryOpenMode::ColonMemory)]
#[case::sqlite_memory_url(MemoryOpenMode::SqliteMemoryUrl)]
#[tokio::test]
async fn in_memory_and_memory_url_share_database_with_rusqlite(#[case] mode: MemoryOpenMode) {
    let store = match mode {
        MemoryOpenMode::InMemory => SqliteStore::in_memory(test_local_timeout()).await.unwrap(),
        MemoryOpenMode::ColonMemory => {
            SqliteStore::new(":memory:", test_local_timeout()).await.unwrap()
        }
        MemoryOpenMode::SqliteMemoryUrl => {
            SqliteStore::new("sqlite::memory:", test_local_timeout()).await.unwrap()
        }
    };

    let uri = store.writer_location().expect("writable in-memory store exposes a shared URI");
    let conn = rusqlite::Connection::open_with_flags(
        uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .unwrap();
    conn.execute(
        "INSERT INTO checkpoints (harness, session_id, \"offset\", digest) VALUES (1, 'sess-1', \
         42, 99)",
        [],
    )
    .unwrap();

    #[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
    struct CheckpointRow {
        offset: i64,
        digest: i64,
    }

    let row: CheckpointRow = db::query_as(
        "select \"offset\", digest from checkpoints where harness = 1 and session_id = 'sess-1'",
    )
    .fetch_one(store.sqlite().pool())
    .await
    .unwrap();
    assert_eq!(row, CheckpointRow {
        offset: 42,
        digest: 99,
    });
}

#[rstest]
#[tokio::test]
async fn writer_location_handles_sqlite_url_on_disk_and_read_only_stores() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("store.db");
    let url = format!("sqlite://{}", db_path.display());

    let store = SqliteStore::new(&url, test_local_timeout()).await.unwrap();
    let location = store.writer_location().expect("writable sqlite URL exposes a path");
    assert_eq!(location, db_path.to_str().unwrap());

    let conn = rusqlite::Connection::open_with_flags(
        location,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .unwrap();
    conn.execute(
        "INSERT INTO checkpoints (harness, session_id, \"offset\", digest) VALUES (2, 'disk-1', \
         7, 13)",
        [],
    )
    .unwrap();

    let offset: i64 = db::query_scalar(
        "select \"offset\" from checkpoints where harness = 2 and session_id = 'disk-1'",
    )
    .fetch_one(store.sqlite().pool())
    .await
    .unwrap();
    assert_eq!(offset, 7);

    let ro = open_read_only_store(async |_| {}).await;
    assert_eq!(ro.store.writer_location(), None);
}

#[rstest]
#[tokio::test]
async fn delete_all_clears_thread_tables_and_preserves_checkpoints(
    #[future(awt)] store: SqliteStore,
) {
    let host = HostId(uuid_v7());
    let rec = history_record(host, 0, &paseto_v4::Key::generate());
    store.push_legacy_record(&rec).await.unwrap();

    db::query(concat!(
        "insert into retry_series (host, tag) values (",
        host_id_sql!("?1"),
        ", ",
        tag_id_sql!("'history'"),
        ")"
    ))
    .bind(host.0.as_bytes().as_slice())
    .execute(store.sqlite().pool())
    .await
    .unwrap();
    db::query("insert into interned (id, value) values (1, '\"User\"')")
        .execute(store.sqlite().pool())
        .await
        .unwrap();
    db::query(
        "insert into sessions (id, harness, session_id, atuin_id, started_at, updated_at) values \
         (1, 1, 'sess-1', X'0102030405060708090a0b0c0d0e0f10', 100, 200)",
    )
    .execute(store.sqlite().pool())
    .await
    .unwrap();
    db::query(
        "insert into thread_messages (seq, record_id, canonical, harness, session, source_key, \
         timestamp, timestamp_sec, timestamp_nsec, role, content_inline) values (1, \
         X'1112131415161718191a1b1c1d1e1f20', 1, 1, 1, 'src-1', 100, 0, 100000000, 1, '[]')",
    )
    .execute(store.sqlite().pool())
    .await
    .unwrap();
    db::query(
        "insert into calls (harness, turn_id, scope, session_id, usage_input, usage_output, \
         usage_cache_read, usage_cache_write, usage_reasoning) values (1, 'turn-1', '', 'sess-1', \
         10, 20, 0, 0, 0)",
    )
    .execute(store.sqlite().pool())
    .await
    .unwrap();
    db::query("insert into regrouped (session) values (1)")
        .execute(store.sqlite().pool())
        .await
        .unwrap();
    for sql in [
        "insert into messages_fts (rowid, body) values (1, 'needle')",
        "insert into sessions_fts (rowid, title, meta) values (1, 'alpha', '/work/repo')",
        "insert into msg_meta (seq, session, role, blocks) values (1, 1, 1, 1)",
    ] {
        db::query(sql).execute(store.sqlite().pool()).await.unwrap();
    }
    db::query(
        "insert into checkpoints (harness, session_id, \"offset\", digest) values (1, 'sess-1', \
         55, 77)",
    )
    .execute(store.sqlite().pool())
    .await
    .unwrap();
    db::query(
        "insert into kv_ops (record_id, namespace, key, value) values ('kv-1', 'ns', 'k', 'v')",
    )
    .execute(store.sqlite().pool())
    .await
    .unwrap();
    db::query(
        "insert into script_ops (record_id, op, script_id, name, description, shebang, tags_json, \
         script) values ('sc-1', 0, 'id-1', 'n', '', '', '[]', 'echo hi')",
    )
    .execute(store.sqlite().pool())
    .await
    .unwrap();
    db::query(
        "insert into dotfiles_alias_ops (record_id, op, name, value) values ('al-1', 0, 'k', \
         'kubectl')",
    )
    .execute(store.sqlite().pool())
    .await
    .unwrap();
    db::query(
        "insert into dotfiles_var_ops (record_id, op, name, value, export) values ('vr-1', 0, \
         'FOO', 'bar', 1)",
    )
    .execute(store.sqlite().pool())
    .await
    .unwrap();

    let revision_before: i64 =
        db::query_scalar("select threads_revision from store_meta where id = 0")
            .fetch_one(store.sqlite().pool())
            .await
            .unwrap();

    store.delete_all().await.unwrap();

    for table in [
        "store",
        "record_hosts",
        "record_tags",
        "legacy_store_payloads",
        "retry_series",
        "sessions",
        "thread_messages",
        "calls",
        "regrouped",
        "msg_meta",
        "kv_ops",
        "script_ops",
        "dotfiles_alias_ops",
        "dotfiles_var_ops",
    ] {
        let count: i64 =
            db::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table}")))
                .fetch_one(store.sqlite().pool())
                .await
                .unwrap();
        assert_eq!(count, 0, "expected {table} to be empty after delete_all");
    }

    let fts_hits: i64 =
        db::query_scalar("select count(*) from messages_fts where messages_fts match 'needle'")
            .fetch_one(store.sqlite().pool())
            .await
            .unwrap();
    assert_eq!(fts_hits, 0);
    let session_hits: i64 =
        db::query_scalar("select count(*) from sessions_fts where sessions_fts match 'alpha'")
            .fetch_one(store.sqlite().pool())
            .await
            .unwrap();
    assert_eq!(session_hits, 0);

    let revision_after: i64 =
        db::query_scalar("select threads_revision from store_meta where id = 0")
            .fetch_one(store.sqlite().pool())
            .await
            .unwrap();
    assert_eq!(revision_after, revision_before + 1);

    let checkpoints_count: i64 = db::query_scalar("select count(*) from checkpoints")
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap();
    assert_eq!(checkpoints_count, 1);

    let interned_count: i64 = db::query_scalar("select count(*) from interned")
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap();
    assert_eq!(interned_count, 1);

    // Running `delete_all` a second time on already-empty tables remains idempotent and keeps
    // checkpoints and interned strings intact.
    store.delete_all().await.unwrap();

    for table in [
        "store",
        "record_hosts",
        "record_tags",
        "legacy_store_payloads",
        "retry_series",
        "sessions",
        "thread_messages",
        "calls",
        "regrouped",
        "msg_meta",
        "kv_ops",
        "script_ops",
        "dotfiles_alias_ops",
        "dotfiles_var_ops",
    ] {
        let count: i64 =
            db::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table}")))
                .fetch_one(store.sqlite().pool())
                .await
                .unwrap();
        assert_eq!(count, 0, "expected {table} to remain empty after second delete_all");
    }
    let revision_after_second: i64 =
        db::query_scalar("select threads_revision from store_meta where id = 0")
            .fetch_one(store.sqlite().pool())
            .await
            .unwrap();
    assert_eq!(revision_after_second, revision_after + 1);
    let checkpoints_after_second: i64 = db::query_scalar("select count(*) from checkpoints")
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap();
    assert_eq!(checkpoints_after_second, 1);
    let interned_after_second: i64 = db::query_scalar("select count(*) from interned")
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap();
    assert_eq!(interned_after_second, 1);
}

/// `delete_all` leaves no smolqlite checkpoint past the messages, so the messages that are written
/// after it don't count as idle since before it.
#[rstest]
#[tokio::test]
async fn delete_all_leaves_no_smolqlite_checkpoint_past_the_messages(
    #[future(awt)] store: SqliteStore,
) {
    db::query("insert into _smolqlite_1_checkpoints (time_ms, counter) values (0, 3), (1, 7)")
        .execute(store.sqlite().pool())
        .await
        .unwrap();

    store.delete_all().await.unwrap();

    let newest: i64 = db::query_scalar("select max(counter) from _smolqlite_1_checkpoints")
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap();
    assert_eq!(newest, 0);
}

#[rstest]
#[tokio::test]
async fn delete_all_clears_kv_scripts_and_dotfiles_ops(#[future(awt)] store: SqliteStore) {
    let host = HostId(uuid_v7());
    let kv = crate::kv::KvStore::new(store.clone(), host);
    let scripts = crate::scripts::ScriptStore::new(store.clone(), host);
    let aliases = crate::dotfiles::AliasStore::new(store.clone());
    let vars = crate::dotfiles::VarStore::new(store.clone());

    kv.set("ns", "key", "value").await.unwrap();
    scripts
        .create(
            crate::scripts::Script::builder()
                .name("hello".to_owned())
                .script("echo hi".to_owned())
                .build(),
        )
        .await
        .unwrap();
    for (tag, data) in [
        (
            RecordTag::ConfigShellAlias,
            crate::dotfiles::AliasRecord::Create(crate::dotfiles::Alias {
                name: "k".to_owned(),
                value: "kubectl".to_owned(),
            })
            .serialize()
            .unwrap(),
        ),
        (
            RecordTag::DotfilesVar,
            crate::dotfiles::VarRecord::Create(crate::dotfiles::Var {
                name: "EDITOR".to_owned(),
                value: "vim".to_owned(),
                export: true,
            })
            .serialize()
            .unwrap(),
        ),
    ] {
        let record = Record::builder()
            .idx(0)
            .host(Host::new(host))
            .version(RecordVersion::V0)
            .tag(tag)
            .data(data)
            .build();
        store.push_synced_small_tag_record(record).await.unwrap();
    }

    store.delete_all().await.unwrap();

    for table in ["kv_ops", "script_ops", "dotfiles_alias_ops", "dotfiles_var_ops", "store"] {
        let count: i64 =
            db::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table}")))
                .fetch_one(store.sqlite().pool())
                .await
                .unwrap();
        assert_eq!(count, 0, "expected {table} to be empty after delete_all");
    }
    assert!(kv.list(None).await.unwrap().is_empty());
    assert!(scripts.list().await.unwrap().is_empty());
    assert!(aliases.aliases().await.unwrap().is_empty());
    assert!(vars.vars().await.unwrap().is_empty());
}

#[rstest]
#[tokio::test]
async fn delete_all_clears_history_and_packfile_tables(#[future(awt)] store: SqliteStore) {
    let host = HostId(uuid_v7());
    let record_id = RecordId(uuid_v7());
    let delete_record_id = RecordId(uuid_v7());
    let manifest_record_id = RecordId(uuid_v7());
    let history_id = uuid_v7().as_simple().to_string();

    db::query(
        "insert into history_entries (
             record_id, history_id, live, timestamp, duration, exit, command, cwd, session,
             hostname, deleted_at, author, intent, shell, author_kind, command_hash
         ) values (?1, ?2, 1, 1000, 10, 0, 'echo hi', '/tmp', 'sess-1', 'host:user', null, 'user', \
         null, 'zsh', 1, ?3)",
    )
    .bind(record_id.0.as_bytes().as_slice())
    .bind(&history_id)
    .bind(CommandHash::of("echo hi"))
    .execute(store.sqlite().pool())
    .await
    .unwrap();

    db::query("insert into history_deletes (record_id, history_id) values (?1, ?2)")
        .bind(delete_record_id.0.as_bytes().as_slice())
        .bind(&history_id)
        .execute(store.sqlite().pool())
        .await
        .unwrap();

    db::query(
        "insert into packfile_manifests (record_id, host, tag, start_idx, end_idx)
         values (?1, ?2, 'history', 0, 999)",
    )
    .bind(manifest_record_id.0.as_bytes().as_slice())
    .bind(host.0.as_hyphenated().to_string())
    .execute(store.sqlite().pool())
    .await
    .unwrap();

    store.delete_all().await.unwrap();

    for table in ["history_entries", "history_deletes", "history", "packfile_manifests"] {
        let count: i64 =
            db::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table}")))
                .fetch_one(store.sqlite().pool())
                .await
                .unwrap();
        assert_eq!(count, 0, "expected {table} to be empty after delete_all");
    }

    // Calling `delete_all` again on empty tables remains idempotent.
    store.delete_all().await.unwrap();
    for table in ["history_entries", "history_deletes", "history", "packfile_manifests"] {
        let count: i64 =
            db::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table}")))
                .fetch_one(store.sqlite().pool())
                .await
                .unwrap();
        assert_eq!(count, 0, "expected {table} to remain empty after second delete_all");
    }
}

#[rstest]
#[tokio::test]
async fn store_schema_serves_live_history_from_history_entries(#[future(awt)] store: SqliteStore) {
    let tables: Vec<String> =
        db::query_scalar("select name from sqlite_master where type = 'table' order by name")
            .fetch_all(store.sqlite().pool())
            .await
            .unwrap();
    for expected in
        ["history_entries", "history_deletes", "packfile_manifests", "legacy_store_payloads"]
    {
        assert!(
            tables.iter().any(|name| name == expected),
            "expected table {expected} in {tables:?}"
        );
    }

    let history_kind: String =
        db::query_scalar("select type from sqlite_master where name = 'history'")
            .fetch_one(store.sqlite().pool())
            .await
            .unwrap();
    assert_eq!(history_kind, "view");

    let indexes: Vec<String> =
        db::query_scalar("select name from sqlite_master where type = 'index' order by name")
            .fetch_all(store.sqlite().pool())
            .await
            .unwrap();
    for expected in [
        "idx_history_entries_history_id",
        "idx_history_deletes_history_id",
        "idx_history_live_timestamp",
        "idx_history_active_command_hash_timestamp",
        "idx_history_active_timestamp",
        "idx_history_active_session_timestamp",
        "idx_history_active_cwd_timestamp",
        "idx_history_active_hostname_timestamp",
        "idx_packfile_manifests_host_tag",
    ] {
        assert!(
            indexes.iter().any(|name| name == expected),
            "expected index {expected} in {indexes:?}"
        );
    }
}
