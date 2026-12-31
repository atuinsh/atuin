//! Benchmarks of rebuilding the key-value database, which every sync without the daemon does.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

use std::time::Duration;

use atuin_client::record::sqlite_store::SqliteStore;
use atuin_common::encryption::paseto_v4;
use atuin_domain::record::{Host, HostId, Record, RecordId, RecordTag, RecordVersion};
use atuin_kv::database::Database;
use atuin_kv::store::KvStore;
use atuin_kv::store::record::KvRecord;
use criterion::{Criterion, criterion_group, criterion_main};
use easy_cast::Conv;
use uuid::Uuid;

/// Every value that was ever set has a record.
const RECORDS: usize = 200;

const KEYS: usize = 50;

const TIMEOUT: Duration = Duration::from_secs(5);

fn records(key: &paseto_v4::Key, host: HostId) -> Vec<Record<paseto_v4::EncryptedData>> {
    (0..RECORDS)
        .map(|i| {
            let record = KvRecord::builder()
                .namespace("default".to_owned())
                .key(format!("key-{}", i % KEYS))
                .value(Some(format!("the value number {i}")))
                .build();
            Record::builder()
                .id(RecordId(Uuid::from_u128(u128::conv(i))))
                // The newest record of a key wins.
                .timestamp(u64::conv(i))
                .host(Host::new(host))
                .version(RecordVersion::V1)
                .tag(RecordTag::Kv)
                .idx(u64::conv(i))
                .data(record.serialize().expect("the record is valid"))
                .build()
                .encrypt(key)
        })
        .collect()
}

fn build(c: &mut Criterion) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the runtime can start");
    let key = paseto_v4::Key::from([0x42; 32]);
    let host = HostId(Uuid::from_u128(0));
    let store = runtime.block_on(async {
        let store = SqliteStore::in_memory(TIMEOUT).await.expect("the store opens");
        store.push_batch(records(&key, host).iter()).await.expect("the store is writable");
        let db = Database::in_memory(TIMEOUT).await.expect("the database opens");
        KvStore::new(store, db, host, key)
    });

    // Records that can't be decoded are skipped, which would otherwise look like a fast build.
    let saved = runtime.block_on(async {
        store.build().await.expect("the database is writable");
        store.kv_db.list(None).await.expect("the database is readable")
    });
    assert_eq!(saved.len(), KEYS);

    c.bench_function(&format!("kv_build/{RECORDS}_records"), |b| {
        b.iter(|| runtime.block_on(store.build()).expect("the database is writable"));
    });
}

criterion_group!(benches, build);
criterion_main!(benches);
