//! Benchmarks of the local work of a sync that downloads commands from another machine.

#![allow(
    clippy::disallowed_methods,
    clippy::significant_drop_tightening,
    reason = "criterion_group! expands to both"
)]

mod support;

use std::cell::LazyCell;
use std::hint::black_box;

use atuin_client::history::store::HistoryStore;
use atuin_client::packfile::{PackManifestRecordView, try_pack};
use atuin_common::encryption::paseto_v4;
use atuin_common::test_utils::corpus::OutputLines;
use atuin_domain::caps::PackfileCap;
use atuin_domain::record::{
    DecryptedData, Record, RecordId, RecordSeriesKey, RecordTag, RecordVersion,
};
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use easy_cast::Conv;
use support::{HISTORY_LINES, NEWEST, RECORDS, SEED, encrypted, uuid};

/// The number of records in a packfile.
const PACKED: usize = 1_000;

/// A download starts at the first record that the store is missing.
fn first_gap(c: &mut Criterion) {
    let runtime = support::runtime();
    let store = LazyCell::new(|| runtime.block_on(support::store(&encrypted(HISTORY_LINES))));
    let series = RecordSeriesKey {
        host_id: support::host().id,
        tag: RecordTag::History,
    };

    c.bench_function(&format!("client_sync_first_gap/{HISTORY_LINES}_records"), |b| {
        let store = &*store;
        b.iter(|| {
            let gap = runtime
                .block_on(store.first_gap(black_box(&series), 0))
                .expect("the store is readable");
            assert_eq!(gap, u64::conv(HISTORY_LINES));
        });
    });
}

/// The server sends records as JSON, and the client sends its own in the same form.
fn json(c: &mut Criterion) {
    let page = encrypted(RECORDS);
    let body = serde_json::to_vec(&page).expect("the records are valid");

    c.bench_function(&format!("client_sync_page_to_json/{RECORDS}_records"), |b| {
        b.iter(|| serde_json::to_vec(black_box(&page)).expect("the records are valid"));
    });
    c.bench_function(&format!("client_sync_page_from_json/{RECORDS}_records"), |b| {
        b.iter(|| {
            serde_json::from_slice::<Vec<Record<paseto_v4::EncryptedData>>>(black_box(&body))
                .expect("the records were just serialized")
        });
    });
}

/// Save a downloaded page in the record store.
fn save_page(c: &mut Criterion) {
    let runtime = support::runtime();
    let records = LazyCell::new(|| encrypted(HISTORY_LINES));
    let store = LazyCell::new(|| runtime.block_on(support::store(&records)));

    let page = LazyCell::new(|| {
        let mut page = records[..RECORDS].to_vec();
        for (i, record) in (HISTORY_LINES..).zip(&mut page) {
            record.id = RecordId(uuid(i));
            record.idx = u64::conv(i);
        }
        page
    });

    c.bench_function(&format!("client_sync_save_page/{RECORDS}_records"), |b| {
        let (store, page) = (&*store, &*page);
        let save =
            || runtime.block_on(store.push_batch(page.iter())).expect("the store is writable");
        // The store ignores records that it already has.
        support::warm_up(save);
        b.iter_batched(
            // Delete what the previous iteration saved, so that the store doesn't grow.
            || {
                let records = runtime.block_on(async {
                    for record in page {
                        store.delete(record.id).await.expect("the store is writable");
                    }
                    store.len_all().await.expect("the store is readable")
                });
                assert_eq!(records, u64::conv(HISTORY_LINES));
            },
            |()| save(),
            BatchSize::PerIteration,
        );
    });
}

/// The records that a sync downloaded.
struct Download {
    commands: usize,
    /// The messages of AI agents, which a sync downloads too if threads are on.
    messages: usize,
}

impl Download {
    /// The sizes of messages in bytes: a prompt, a reply, and the output of a tool.
    const MESSAGE_BYTES: [usize; 3] = [120, 600, 1_500];

    /// Encrypted records, with the commands spread evenly among the messages.
    fn records(&self) -> Vec<Record<paseto_v4::EncryptedData>> {
        let key = support::key();
        let text = OutputLines::new(SEED).text(64 * 1024, "\n").into_bytes();
        let sizes = Self::MESSAGE_BYTES.into_iter().cycle();
        let mut messages = (0..self.messages).zip(sizes).map(|(i, bytes)| {
            let at = i * 37 % (text.len() - bytes);
            Record::builder()
                .id(RecordId(uuid(HISTORY_LINES + i)))
                .timestamp(u64::conv(NEWEST.as_nanosecond()))
                .host(support::host())
                .version(RecordVersion::V1)
                .tag(RecordTag::AiSession)
                .idx(u64::conv(i))
                .data(DecryptedData(text[at..at + bytes].to_vec()))
                .build()
                .encrypt(&key)
        });

        let mut records = Vec::with_capacity(self.commands + self.messages);
        for command in encrypted(self.commands) {
            records.push(command);
            records.extend(messages.by_ref().take(self.messages / self.commands));
        }
        records
    }
}

/// Decrypt the commands among the records that a sync downloaded, and save them in the history
/// database.
fn build_history(c: &mut Criterion) {
    let runtime = support::runtime();
    let entries = LazyCell::new(|| support::entries(HISTORY_LINES));
    let db = LazyCell::new(|| runtime.block_on(support::database(&entries)));

    let downloads = [
        (format!("{RECORDS}_records"), Download {
            commands: RECORDS,
            messages: 0,
        }),
        ("200_commands_of_1000_records".to_owned(), Download {
            commands: 200,
            messages: 800,
        }),
    ];
    for (name, download) in downloads {
        let store = LazyCell::new(|| {
            // Only the downloaded records are read.
            let records = download.records();
            assert_eq!(records.len(), download.commands + download.messages);
            let ids: Vec<_> = records.iter().map(|record| record.id).collect();
            let store = runtime.block_on(support::store(&records));
            (HistoryStore::new(store, support::host().id, support::key()), ids)
        });
        let delete_commands = || {
            let ids = entries[..download.commands].iter().map(|entry| entry.id);
            let deleted = runtime.block_on(db.delete_rows(ids)).expect("the database is writable");
            // The previous iteration saved them.
            assert_eq!(deleted.len(), download.commands);
        };

        c.bench_function(&format!("client_sync_build_history/{name}"), |b| {
            let (db, (store, ids)) = (&*db, &*store);
            b.iter_batched(
                delete_commands,
                |()| {
                    runtime
                        .block_on(store.build_all(db, black_box(ids)))
                        .expect("the database is writable");
                },
                // Another batch size would delete the commands several times before they are saved
                // again.
                BatchSize::PerIteration,
            );
        });
    }
}

/// The Hub sends and receives most of a history as packfiles. A new machine unpacks all of them.
fn packfile(c: &mut Criterion) {
    let runtime = support::runtime();
    let key = support::key();
    let store = LazyCell::new(|| runtime.block_on(support::store(&encrypted(PACKED))));
    let manifest = LazyCell::new(|| {
        let store = &*store;
        let series = |tag| RecordSeriesKey::new(support::host().id, tag);
        let cap = PackfileCap {
            version: 1,
            record_count: u64::conv(PACKED),
        };
        runtime.block_on(async {
            try_pack(store, &series(RecordTag::History), Some(cap))
                .await
                .expect("the store is writable");
            let manifest = store.last(&series(RecordTag::Packfile)).await;
            manifest.expect("the store is readable").expect("the manifest was just saved")
        })
    });
    let view = || PackManifestRecordView::new(&manifest).expect("the manifest is valid");
    let pack = |view: &PackManifestRecordView<'_>| {
        let (packed, ids) = runtime
            .block_on(view.pack_records(&store, key.clone()))
            .expect("the records can be packed");
        assert_eq!(ids.len(), PACKED);
        packed
    };

    c.bench_function(&format!("client_sync_pack/{PACKED}_records"), |b| {
        let view = view();
        b.iter(|| pack(&view));
    });
    c.bench_function(&format!("client_sync_unpack/{PACKED}_records"), |b| {
        let view = view();
        let packed = pack(&view);
        b.iter_batched(
            || packed.clone(),
            |packed| {
                runtime
                    .block_on(view.unpack_records(packed, key.clone()))
                    .expect("the packfile is valid")
            },
            BatchSize::SmallInput,
        );
    });
}

criterion_group!(benches, first_gap, json, save_page, build_history, packfile);
criterion_main!(benches);
