//! A model-based test of the rules that decide which history rows are live.
//!
//! Random sequences of writes run against a history store and against a [`Model`] of the rules,
//! and the live rows of both must match after every write. The writes use a small pool of
//! histories, so that ids and `(timestamp, cwd, command)` keys collide often.

use std::collections::{BTreeMap, HashSet};

use proptest::prelude::*;
use uuid::Uuid;

use super::*;

/// How many histories the pool holds.
const POOL_SIZE: usize = 5;

/// The state of a pool history that a write carries.
#[derive(Debug, Clone, Copy)]
enum Version {
    /// A command that has started and hasn't finished.
    Pending,
    /// A command that has finished.
    Finished,
    /// A command that has finished with a duration of 0.
    ZeroDuration,
    /// A finished command that an older client soft-deleted by setting `deleted_at`.
    SoftDeleted,
}

/// A write to history.
#[derive(Debug, Clone, Copy)]
enum Op {
    /// Writes a version of history `i` as a live row without a record, with
    /// [`HistoryStore::start_pending`].
    Start(usize, Version),
    /// Cancels history `i` with [`HistoryStore::cancel_pending`].
    Cancel(usize),
    /// Pushes a version of history `i` with [`HistoryStore::push`].
    Push(usize, Version),
    /// Applies a version of history `i` as a synced create from a new host.
    SyncCreate(usize, Version),
    /// Imports the finished history `i` with [`HistoryStore::import_batch`].
    Import(usize),
    /// Deletes history `i` with [`HistoryStore::delete`].
    Delete(usize),
    /// Rebuilds live history with [`HistoryStore::rebuild`].
    Rebuild,
}

/// Picks each version with equal weight.
fn version() -> impl Strategy<Value = Version> {
    prop_oneof![
        Just(Version::Pending),
        Just(Version::Finished),
        Just(Version::ZeroDuration),
        Just(Version::SoftDeleted),
    ]
}

/// Picks each kind of write with equal weight.
fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..POOL_SIZE, version()).prop_map(|(i, version)| Op::Start(i, version)),
        (0..POOL_SIZE).prop_map(Op::Cancel),
        (0..POOL_SIZE, version()).prop_map(|(i, version)| Op::Push(i, version)),
        (0..POOL_SIZE, version()).prop_map(|(i, version)| Op::SyncCreate(i, version)),
        (0..POOL_SIZE).prop_map(Op::Import),
        (0..POOL_SIZE).prop_map(Op::Delete),
        Just(Op::Rebuild),
    ]
}

/// The id of history `i` of the pool.
fn id(i: usize) -> HistoryId {
    HistoryId::new(Uuid::from_u128(0x100 + u128::conv(i)))
}

/// History `i` of the pool, in `version`.
///
/// Histories 0 and 1 share `(timestamp, cwd, command)`, and so do histories 2 and 3. History 4
/// has a `(timestamp, cwd, command)` of its own.
fn pool_history(i: usize, version: Version) -> History {
    let group = i / 2;
    let sample = sample_history();
    let timestamp = sample.timestamp + SignedDuration::from_secs(i64::conv(group));
    let finished = History {
        id: id(i),
        timestamp,
        duration: 100,
        exit: 0,
        command: format!("command {group}"),
        ..sample
    };
    match version {
        Version::Pending => History {
            duration: -1,
            exit: -1,
            ..finished
        },
        Version::Finished => finished,
        Version::ZeroDuration => History {
            duration: 0,
            ..finished
        },
        Version::SoftDeleted => History {
            deleted_at: Some(timestamp + SignedDuration::from_secs(1)),
            ..finished
        },
    }
}

impl Op {
    /// Makes the write in the store of `env`.
    async fn run(self, env: &AtomicTestEnv) {
        match self {
            Self::Start(i, version) => {
                HistoryStore::start_pending(&env.store, &pool_history(i, version)).await.unwrap();
            }
            Self::Cancel(i) => {
                HistoryStore::cancel_pending(&env.store, id(i)).await.unwrap();
            }
            Self::Push(i, version) => {
                env.history_store.push(&pool_history(i, version)).await.unwrap();
            }
            Self::SyncCreate(i, version) => {
                let entry = synced_from_new_host(&HistoryRecord::Create(pool_history(i, version)));
                apply_synced_history_page(&env.store, [entry]).await.unwrap();
            }
            Self::Import(i) => {
                env.history_store.import_batch([pool_history(i, Version::Finished)]).await.unwrap();
            }
            Self::Delete(i) => {
                env.history_store.delete(id(i)).await.unwrap();
            }
            Self::Rebuild => env.history_store.rebuild().await.unwrap(),
        }
    }
}

/// A model of the rules that decide which history rows are live.
#[derive(Debug, Default)]
struct Model {
    live: LiveRows,
    /// The recorded history entries, in the order of their creation.
    entries: Vec<Entry>,
    /// The ids that a delete record covers.
    deleted: HashSet<HistoryId>,
}

/// A recorded history entry.
#[derive(Debug)]
struct Entry {
    history: History,
    /// Whether the sensitive fields of the entry are blanked.
    blanked: bool,
}

/// The rows of live history, by id.
#[derive(Debug, Default)]
struct LiveRows(BTreeMap<HistoryId, LiveRow>);

/// A row of live history.
#[derive(Debug)]
struct LiveRow {
    history: History,
    /// Whether a recorded entry produced the row.
    recorded: bool,
}

impl LiveRows {
    /// The histories of the rows, sorted by id.
    fn histories(&self) -> impl Iterator<Item = &History> {
        self.0.values().map(|row| &row.history)
    }

    /// Whether a row has the id or the `(timestamp, cwd, command)` of `history`.
    fn conflicts_with(&self, history: &History) -> bool {
        self.0.contains_key(&history.id)
            || self.0.values().any(|row| {
                row.history.timestamp == history.timestamp
                    && row.history.cwd == history.cwd
                    && row.history.command == history.command
            })
    }

    /// Inserts `row` unless it conflicts with a row.
    fn insert_or_ignore(&mut self, row: LiveRow) {
        if !self.conflicts_with(&row.history) {
            self.0.insert(row.history.id, row);
        }
    }

    /// Removes the row of `id`.
    fn remove(&mut self, id: HistoryId) {
        self.0.remove(&id);
    }

    /// Removes the row of `id` if `condition` holds for the history of the row.
    fn remove_if(&mut self, id: HistoryId, condition: impl FnOnce(&History) -> bool) {
        if self.0.get(&id).is_some_and(|row| condition(&row.history)) {
            self.0.remove(&id);
        }
    }

    /// Keeps the rows for which `keep` holds, and removes the others.
    fn retain(&mut self, mut keep: impl FnMut(HistoryId, &LiveRow) -> bool) {
        self.0.retain(|id, row| keep(*id, row));
    }
}

impl Model {
    /// The live rows, sorted by id.
    fn live_rows(&self) -> impl Iterator<Item = &History> {
        self.live.histories()
    }

    /// Makes the write `op` in the model.
    fn apply(&mut self, op: Op) {
        match op {
            Op::Start(i, version) => self.live.insert_or_ignore(LiveRow {
                history: pool_history(i, version),
                recorded: false,
            }),
            // A row that has a record keeps the record, so a rebuild derives the row again.
            Op::Cancel(i) => self.live.remove_if(id(i), |row| row.duration <= 0),
            Op::Push(i, version) | Op::SyncCreate(i, version) => {
                self.record_create(pool_history(i, version));
            }
            Op::Import(i) => self.import(pool_history(i, Version::Finished)),
            Op::Delete(i) => self.delete(id(i)),
            Op::Rebuild => self.rebuild(),
        }
    }

    /// Records a create of `history`, as a push and a synced create do.
    ///
    /// A create that carries `deleted_at`, or whose id is deleted, only adds a blanked entry. Any
    /// other create removes the pending live row of the same id. The create then becomes live,
    /// unless the create conflicts with a live row.
    fn record_create(&mut self, history: History) {
        if history.deleted_at.is_some() || self.deleted.contains(&history.id) {
            self.entries.push(Entry {
                history,
                blanked: true,
            });
            return;
        }
        self.live.remove_if(history.id, |row| row.duration < 0 && row.deleted_at.is_none());
        self.live.insert_or_ignore(LiveRow {
            history: history.clone(),
            recorded: true,
        });
        self.entries.push(Entry {
            history,
            blanked: false,
        });
    }

    /// Imports `history`, as `import_batch` does.
    ///
    /// An import that conflicts with a live row does nothing. Any other import is recorded and
    /// becomes live, including an import of a deleted id.
    fn import(&mut self, history: History) {
        if self.live.conflicts_with(&history) {
            return;
        }
        self.live.insert_or_ignore(LiveRow {
            history: history.clone(),
            recorded: true,
        });
        self.entries.push(Entry {
            history,
            blanked: false,
        });
    }

    /// Records a delete of `id`.
    ///
    /// The delete blanks the entries of `id` and removes the live row of `id`.
    fn delete(&mut self, id: HistoryId) {
        self.deleted.insert(id);
        for entry in self.entries.iter_mut().filter(|entry| entry.history.id == id) {
            entry.blanked = true;
        }
        self.live.remove(id);
    }

    /// Derives the live rows again from the recorded entries, as `rebuild` does.
    fn rebuild(&mut self) {
        // An import of a deleted id records an intact entry. `rebuild` blanks that entry first.
        for entry in &mut self.entries {
            if self.deleted.contains(&entry.history.id) {
                entry.blanked = true;
            }
        }

        // The rebuild keeps each live row without a record, because the records can't derive such
        // a row again. A soft-deleted row without a record also stays. An entry or a delete of the
        // same id drops the row.
        self.live.retain(|id, row| {
            !row.recorded
                && !self.deleted.contains(&id)
                && !self.entries.iter().any(|entry| entry.history.id == id)
        });

        let mut derived: Vec<&Entry> = self.entries.iter().filter(|entry| !entry.blanked).collect();
        // The store breaks ties by record id, and `Uuid::now_v7` makes record ids in the order of
        // their creation within one process. The stable sort keeps entries with equal keys in
        // that order.
        derived.sort_by_key(|entry| (entry.history.duration < 0, entry.history.timestamp));
        for entry in derived {
            self.live.insert_or_ignore(LiveRow {
                history: entry.history.clone(),
                recorded: true,
            });
        }
    }
}

/// Queries that each find the entries that break an invariant of live history.
const INVARIANT_VIOLATIONS: [&str; 3] = [
    // At most one live entry has a given history id.
    "select history_id from history_entries where live = 1 group by history_id having count(*) > 1",
    // At most one live entry has a given `(timestamp, cwd, command)`.
    "select 1 from history_entries where live = 1 group by timestamp, cwd, command
     having count(*) > 1",
    // Every entry without a record is live.
    "select 1 from history_entries where record_id is null and live = 0",
];

/// Checks the store of `env` against `model`, after step `step` made the write `op`.
async fn check(env: &AtomicTestEnv, model: &Model, step: usize, op: Op) {
    let rows = live_rows(&env.db).await;
    assert_eq!(
        rows.iter().collect::<Vec<_>>(),
        model.live_rows().collect::<Vec<_>>(),
        "live rows after step {step}, {op:?}"
    );

    for violations in INVARIANT_VIOLATIONS {
        let found = db::query(violations)
            .fetch_optional(env.store.sqlite().pool())
            .await
            .unwrap()
            .is_some();
        assert!(!found, "`{violations}` found a row after step {step}, {op:?}");
    }

    let entries: Vec<HashedCommand> =
        db::query_as("select command, command_hash from history_entries")
            .fetch_all(env.store.sqlite().pool())
            .await
            .unwrap();
    for entry in entries {
        assert_eq!(
            entry.command_hash,
            CommandHash::of(&entry.command),
            "the hash of {:?} after step {step}, {op:?}",
            entry.command
        );
    }
}

/// The command of an entry and the hash that the entry stores for it.
#[derive(sqlx::FromRow)]
struct HashedCommand {
    command: String,
    command_hash: CommandHash,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Any sequence of writes leaves the store with the live rows that the model derives.
    #[rstest]
    fn live_rows_follow_the_live_history_rules(ops in prop::collection::vec(op(), 1..24)) {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async move {
            let env = atomic_env().await;
            let mut model = Model::default();
            for (step, op) in ops.into_iter().enumerate() {
                op.run(&env).await;
                model.apply(op);
                check(&env, &model, step, op).await;
            }
        });
    }
}
