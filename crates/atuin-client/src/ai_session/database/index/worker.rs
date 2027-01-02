//! Only the daemon builds indexes. A notification is a hint to catch up from SQLite,
//! so a missed notification or a crash cannot lose an append.

use std::collections::HashSet;
use std::fs;
use std::ops::Bound::Included;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use atuin_common::fs::lock::{LockError, LockMode, LockOptions};
use atuin_common::fs::private;
use itertools::Itertools as _;
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, params};
use tantivy::index::SegmentComponent;
use tantivy::query::doc_predicate_query::{DocPredicateQuery, FunctionPredicate};
use tantivy::query::{BooleanQuery, RangeQuery};
use tantivy::{Index, IndexSettings, IndexWriter, SegmentReader, TantivyDocument, Term};
use tokio::sync::watch;
use tokio::task::{JoinError, JoinHandle};
use tracing::warn;
use uuid::Uuid;

use super::super::{AiSessionDatabase, Writer, folded_tokens, fts_fold};
use super::{Cache, Commit, FIELDS, FORMAT, IndexDir, Segments, sort_order};

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Search(#[from] tantivy::TantivyError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error("thread indexing panicked: {0}")]
    Panicked(JoinError),
}

/// Keeps the index of one database up to date until it is stopped or dropped.
#[derive(Debug)]
pub(in crate::ai_session::database) struct Indexer {
    wake: watch::Sender<()>,
    progress: Arc<Mutex<Option<u8>>>,
    task: JoinHandle<()>,
}

impl Indexer {
    /// Updates coalesce for this long during imports.
    const COALESCE: Duration = Duration::from_secs(2);

    /// The periodic check repairs a deleted directory when no one has appended anything since the
    /// deletion.
    const IDLE_CHECK: Duration = Duration::from_mins(1);

    /// Most failures are over at once. For example, Windows refuses to replace a file that a search
    /// is opening. Each further failure doubles the wait.
    const FIRST_RETRY: Duration = Duration::from_secs(2);

    /// Checksums find damaged postings even on a busy daemon that never goes idle.
    const VALIDATE_EVERY: Duration = Duration::from_hours(1);

    /// Keep the index of the database at `path` up to date. `readers` is the cache of the searches in
    /// this process.
    pub(in crate::ai_session::database) fn spawn(path: &Path, readers: Cache) -> Self {
        let (wake, pending) = watch::channel(());
        let progress = Arc::default();
        Self {
            wake,
            task: tokio::spawn(Self::run(path.to_owned(), readers, pending, Arc::clone(&progress))),
            progress,
        }
    }

    pub(in crate::ai_session::database) fn progress(&self) -> Option<u8> {
        *self.progress.lock()
    }

    pub(in crate::ai_session::database) fn wake(&self) {
        self.wake.send_replace(());
    }

    /// Stop after the batch that is being indexed, and let go of the database.
    pub(in crate::ai_session::database) async fn stop(self) {
        drop(self.wake);
        if let Err(err) = self.task.await {
            warn!(?err, "thread indexing stopped");
        }
    }

    async fn run(
        path: PathBuf,
        readers: Cache,
        mut pending: watch::Receiver<()>,
        progress: Arc<Mutex<Option<u8>>>,
    ) {
        let root = IndexDir::of(&path);
        let mut last_check = None;
        let mut retry = Self::FIRST_RETRY;
        let mut held = None;
        while pending.has_changed().is_ok() {
            pending.borrow_and_update();
            let validate =
                last_check.is_none_or(|at: Instant| at.elapsed() >= Self::VALIDATE_EVERY);
            let result = match private::ensure_private_dir(&root).await {
                Ok(()) => {
                    let path = path.clone();
                    let root = root.clone();
                    let stop = pending.clone();
                    let progress = Arc::clone(&progress);
                    let held = held.take();
                    tokio::task::spawn_blocking(move || {
                        refresh(&path, &root, validate, &stop, &progress, held)
                    })
                    .await
                    .map_err(Error::Panicked)
                    .flatten()
                }
                Err(err) => Err(err.into()),
            };
            *progress.lock() = None;
            readers.clear();
            match result {
                Ok(next) => held = next,
                Err(err) => {
                    // A build that can't succeed, such as one on a full disk, costs as much as one
                    // that can. Damage can also be the cause, so check the files before using them
                    // again.
                    warn!(?err, ?retry, "could not update the thread search index");
                    last_check = None;
                    if Self::stopped(&mut pending, retry).await {
                        break;
                    }
                    retry = (retry * 2).min(Self::VALIDATE_EVERY);
                    continue;
                }
            }
            retry = Self::FIRST_RETRY;
            if validate {
                last_check = Some(Instant::now());
            }
            match tokio::time::timeout(Self::IDLE_CHECK, pending.changed()).await {
                Ok(Err(_)) => break,
                Ok(Ok(())) if Self::stopped(&mut pending, Self::COALESCE).await => break,
                Ok(Ok(())) | Err(_) => {}
            }
        }
    }

    /// Wait for `time`, or until the index is asked to stop.
    async fn stopped(pending: &mut watch::Receiver<()>, time: Duration) -> bool {
        let stopped = async { while pending.changed().await.is_ok() {} };
        tokio::time::timeout(time, stopped).await.is_ok()
    }
}

/// Messages between two commits of a build. Readers use each commit, and a build that is
/// interrupted continues from the last one.
const STEP: i64 = 200_000;

/// A `VACUUM` keeps other writers out until it has rewritten the database, which takes seconds. A
/// build that gave up would leave every search without an index until the next attempt.
const BUSY_TIMEOUT: Duration = Duration::from_mins(10);

/// Whether the worker keeps the segments open between updates.
///
/// Windows can't delete a file that is open. The messages that someone deleted would stay on disk
/// until the update after the next one.
const HOLD: bool = !cfg!(windows);

/// The index as the last update left it.
///
/// Tantivy shares the memory map of a file for as long as something uses it. While this holds the
/// segments, an update doesn't open their files again.
#[derive(Debug)]
pub(super) struct Held {
    commit: Commit,
    index: Index,
    segments: Segments,
    /// What each file looked like after the update.
    files: Vec<(PathBuf, Stamp)>,
}

/// The size of a file and when its content last changed.
type Stamp = (u64, SystemTime);

impl Held {
    /// Returns `None` if a file is missing, so that the next update opens the index and repairs it.
    fn new(root: &IndexDir, commit: Commit, index: Index, segments: Segments) -> Option<Self> {
        let dir = commit.path(root);
        let metas = index.load_metas().ok()?;
        let components = metas.segments.iter().flat_map(|segment| {
            [
                SegmentComponent::Postings,
                SegmentComponent::Positions,
                SegmentComponent::Terms,
                SegmentComponent::Store,
                SegmentComponent::FastFields,
                SegmentComponent::FieldNorms,
            ]
            .into_iter()
            .chain(segment.has_deletes().then_some(SegmentComponent::Delete))
            .map(|component| segment.relative_path(component))
        });
        // `Index` reads the list of managed files only once. Another daemon that writes to the
        // index changes both of these.
        let files = ["meta.json", ".managed.json"]
            .map(PathBuf::from)
            .into_iter()
            .chain(components)
            .map(|file| {
                let path = dir.join(file);
                let stamp = Self::stamp(&path)?;
                Some((path, stamp))
            })
            .collect::<Option<_>>()?;
        Some(Self {
            commit,
            index,
            segments,
            files,
        })
    }

    fn stamp(path: &Path) -> Option<Stamp> {
        let metadata = fs::metadata(path).ok()?;
        Some((metadata.len(), metadata.modified().ok()?))
    }

    /// Whether the files are still the ones that the update left.
    fn is_intact(&self) -> bool {
        self.files.iter().all(|(path, stamp)| Self::stamp(path) == Some(*stamp))
    }
}

/// Bring the index up to date. `held` is what the previous call returned.
///
/// Returns `None` if there is no index to keep open.
pub(super) fn refresh(
    path: &Path,
    root: &IndexDir,
    validate: bool,
    stop: &watch::Receiver<()>,
    progress: &Mutex<Option<u8>>,
    held: Option<Held>,
) -> Result<Option<Held>, Error> {
    let lock = LockOptions {
        create: true,
        mode: LockMode::Exclusive,
    }
    .try_open(&root.join("writer.lock"));
    let _lock = match lock {
        Ok(lock) => lock,
        // Another daemon, which is about to exit, is updating the index.
        Err(LockError::WouldBlock) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    Writer::configure(&conn)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let on_abort = root.retire_on_abort();
    let result = update(&conn, root, validate, stop, progress, held);
    drop(on_abort);
    if result.is_err() && Commit::read(&conn)?.is_none_or(|published| published.through == 0) {
        // Nobody can use what a failed build leaves behind, and the disk may be full of it.
        root.retire(None);
        conn.execute("DELETE FROM search_commit WHERE through_seq = 0", [])?;
    }
    result
}

fn update(
    conn: &Connection,
    root: &IndexDir,
    validate: bool,
    stop: &watch::Receiver<()>,
    progress: &Mutex<Option<u8>>,
    held: Option<Held>,
) -> Result<Option<Held>, Error> {
    let (generation, through, ready): (i64, i64, bool) = conn.query_row(
        "SELECT generation, (SELECT seq FROM thread_search_head), search_index_ready
         FROM projection_state WHERE id=0",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if !ready {
        return Ok(None);
    }
    let published = Commit::read(conn)?;
    // The checksums have to come from the files, so open them again to validate them.
    let held = held
        .filter(|held| !validate && published.as_ref() == Some(&held.commit) && held.is_intact());
    let current = if let Some(held) = held {
        Some((held.commit.clone(), held.commit, held.index, Some(held.segments)))
    } else {
        published.and_then(|published| {
            let index = Index::open_in_dir(published.path(root)).ok()?;
            if validate && !index.validate_checksum().ok()?.is_empty() {
                return None;
            }
            // Opening the segments finds missing files between checksum passes.
            let (held, segments) = published.open(&index).ok()??;
            (held.through <= through).then_some((published, held, index, HOLD.then_some(segments)))
        })
    };
    let (mut commit, index, mut segments) = if let Some((published, held, index, open)) = current {
        // The daemon can exit after Tantivy commits and before SQLite does.
        if held.through != published.through && !held.publish(conn)? {
            return Ok(None);
        }
        (held, index, open)
    } else {
        // A damaged index, or one of another generation, takes space that the next one needs.
        root.retire(None);
        if through == 0 {
            conn.execute("DELETE FROM search_commit", [])?;
            return Ok(None);
        }
        let commit = Commit {
            directory: Uuid::now_v7(),
            generation,
            through: 0,
            reindexing: true,
        };
        let dir = commit.path(root);
        fs::create_dir(&dir)?;
        let index = Index::builder()
            .schema(FIELDS.schema.clone())
            .settings(IndexSettings {
                sort_by_field: Some(sort_order()),
                ..IndexSettings::default()
            })
            .create_in_dir(dir)?;
        // The id in SQLite is what ties a directory to this database.
        if !commit.publish(conn)? {
            return Ok(None);
        }
        (commit, index, None)
    };
    if commit.through < through {
        // Report work within a commit, even for a database smaller than STEP.
        let reindexing = commit.reindexing;
        let report = |seq: i64| {
            if reindexing {
                let percent = seq.saturating_mul(100) / through;
                *progress.lock() = Some(u8::try_from(percent.min(99)).unwrap_or(0));
            }
        };
        report(commit.through);
        let mut writer = index.writer_with_num_threads::<TantivyDocument>(1, 32 * 1024 * 1024)?;
        while commit.through < through {
            let end = through.min(commit.through + STEP);
            let next = Commit {
                through: end,
                reindexing: commit.reindexing && end < through,
                ..commit.clone()
            };
            // Remove the old documents before adding any session that reuses their local id.
            if commit.through > 0 {
                remove_documents(conn, &writer, commit.through, next.through)?;
            }
            if !add_messages(conn, &writer, commit.through, next.through, stop, report)? {
                return Ok(None);
            }
            add_sessions(conn, &writer, commit.through, next.through)?;
            // A reset reuses sequence numbers. The rows are all from this generation if it is still
            // the current one after they were read.
            if !next.is_current(conn)? {
                return Ok(None);
            }
            let mut prepared = writer.prepare_commit()?;
            prepared.set_payload(&next.payload());
            prepared.commit()?;
            // Merges can take seconds, so readers get the commit first.
            if !next.publish(conn)? {
                return Ok(None);
            }
            commit = next;
        }
        *progress.lock() = None;
        writer.wait_merging_threads()?;
        if HOLD {
            // `segments` still holds the other files, so this opens only what the update wrote. The
            // update is complete. If this fails, the next one opens the index again.
            segments = commit.open(&index).ok().flatten().map(|(_, segments)| segments);
        }
    }
    root.retire(Some(&commit));
    Ok(segments.and_then(|segments| Held::new(root, commit, index, segments)))
}

impl Commit {
    fn is_current(&self, conn: &Connection) -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM projection_state
             WHERE id = 0 AND generation = ? AND search_index_ready)",
            [self.generation],
            |r| r.get(0),
        )
    }

    /// Tell readers about this commit, unless its generation is over.
    fn publish(&self, conn: &Connection) -> rusqlite::Result<bool> {
        let tx = conn.unchecked_transaction()?;
        let published = tx.execute(
            "INSERT OR REPLACE INTO search_commit(id, directory, version, generation, through_seq)
             SELECT 0, ?1, ?2, ?3, ?4 FROM projection_state
             WHERE id = 0 AND generation = ?3 AND search_index_ready",
            params![self.directory.to_string(), FORMAT, self.generation, self.through],
        )?;
        if published != 0 {
            tx.execute("DELETE FROM search_removals WHERE changed <= ?", [self.through])?;
        }
        tx.commit()?;
        Ok(published != 0)
    }
}

/// A message has an owner and a sequence number. A session document has no owner and
/// can have the same numeric id as a message. SQLite excludes pending removals already.
fn remove_documents(
    conn: &Connection,
    writer: &IndexWriter,
    after: i64,
    through: i64,
) -> Result<(), Error> {
    let mut stmt = conn.prepare(
        "SELECT session, message FROM search_removals WHERE changed > ? AND changed <= ?",
    )?;
    let rows = stmt
        .query_map([after, through], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)))?;
    let mut removed = RemovedMessages::default();
    for row in rows {
        let (session, seq) = row?;
        if let Some(seq) = seq {
            removed.messages.insert((session, seq));
        } else {
            writer.delete_term(Term::from_field_i64(FIELDS.session, session));
            removed.sessions.insert(session);
        }
    }

    // Let Tantivy skip segments outside a single target's range.
    let exact = |field, value| {
        let term = Term::from_field_i64(field, value);
        Box::new(RangeQuery::new(Included(term.clone()), Included(term)))
    };
    match (removed.sessions.len(), removed.messages.len()) {
        (0, 0) => return Ok(()),
        (1, 0) => {
            writer.delete_query(exact(FIELDS.owner, *removed.sessions.iter().next().unwrap()))?
        }
        (0, 1) => {
            let &(session, seq) = removed.messages.iter().next().unwrap();
            writer.delete_query(Box::new(BooleanQuery::intersection(vec![
                exact(FIELDS.id, seq),
                exact(FIELDS.owner, session),
            ])))?
        }
        _ => {
            // Both fields are fast columns. A single predicate checks the batch in one
            // pass per segment even when messages from other sessions are interleaved.
            let removed = Arc::new(removed);
            let predicate = FunctionPredicate::from(move |segment: &SegmentReader| {
                let owners = segment.fast_fields().column_opt::<i64>("owner")?;
                let ids = segment.fast_fields().i64("id")?;
                let removed = Arc::clone(&removed);
                Ok(move |doc| {
                    owners.as_ref().and_then(|column| column.first(doc)).is_some_and(|owner| {
                        removed.sessions.contains(&owner)
                            || (!removed.messages.is_empty()
                                && ids
                                    .first(doc)
                                    .is_some_and(|id| removed.messages.contains(&(owner, id))))
                    })
                })
            });
            writer.delete_query(Box::new(DocPredicateQuery::from(predicate)))?
        }
    };
    Ok(())
}

#[derive(Default)]
struct RemovedMessages {
    sessions: HashSet<i64>,
    messages: HashSet<(i64, i64)>,
}

pub(super) fn normalize(text: &str) -> String {
    folded_tokens(&fts_fold(text)).join(" ")
}

fn add_messages(
    conn: &Connection,
    writer: &IndexWriter,
    mut after: i64,
    through: i64,
    stop: &watch::Receiver<()>,
    report: impl Fn(i64),
) -> Result<bool, Error> {
    // Reading pins the WAL. Drop the cursor before decoding the bodies or waiting for
    // Tantivy, so the capture writer can checkpoint during a large import.
    let mut stmt = conn.prepare(
        "SELECT m.seq, m.session, msg.content, msg.content_z
         FROM msg_meta m CROSS JOIN messages msg
         ON msg.seq = m.seq WHERE m.seq > ? AND m.seq <= ? ORDER BY m.seq LIMIT 128",
    )?;
    while after < through {
        if stop.has_changed().is_err() {
            return Ok(false);
        }
        let mut batch = Vec::with_capacity(128);
        {
            let mut rows = stmt.query([after, through])?;
            let mut bytes = 0;
            while let Some(row) = rows.next()? {
                let content: String = row.get(2)?;
                let compressed: Option<Vec<u8>> = row.get(3)?;
                bytes += content.len() + compressed.as_ref().map_or(0, Vec::len);
                batch.push((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, content, compressed));
                if bytes >= 1024 * 1024 {
                    break;
                }
            }
        }
        if batch.is_empty() {
            break;
        }
        for (seq, session, content, compressed) in batch {
            after = seq;
            let body = match AiSessionDatabase::body_from_parts(content, compressed) {
                Ok(body) => normalize(&body),
                Err(err) => {
                    warn!(?err, seq, "skipping unreadable thread message");
                    continue;
                }
            };
            let mut doc = TantivyDocument::default();
            doc.add_i64(FIELDS.id, seq);
            doc.add_i64(FIELDS.owner, session);
            doc.add_text(FIELDS.body, body);
            writer.add_document(doc)?;
        }
        report(after);
    }
    Ok(true)
}

fn add_sessions(
    conn: &Connection,
    writer: &IndexWriter,
    after: i64,
    through: i64,
) -> Result<(), Error> {
    // Many sessions can share a revision after migration. Break ties by row id.
    let mut cursor = (after, i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT t.changed, t.session, coalesce(s.title, ''), t.meta
         FROM session_terms t JOIN sessions s ON t.session = s.id
         WHERE (t.changed, t.session) > (?, ?) AND t.changed <= ?
         ORDER BY t.changed, t.session LIMIT 128",
    )?;
    loop {
        let batch = stmt
            .query_map([cursor.0, cursor.1, through], |row| {
                Ok(((row.get(0)?, row.get(1)?), row.get::<_, String>(2)?, row.get::<_, String>(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if batch.is_empty() {
            return Ok(());
        }
        for (key, title, meta) in batch {
            cursor = key;
            let session = key.1;
            if after != 0 {
                writer.delete_term(Term::from_field_i64(FIELDS.session, session));
            }
            let mut doc = TantivyDocument::default();
            doc.add_i64(FIELDS.id, session);
            doc.add_i64(FIELDS.session, session);
            doc.add_text(FIELDS.title, normalize(&title));
            doc.add_text(FIELDS.meta, normalize(&meta));
            writer.add_document(doc)?;
        }
    }
}
