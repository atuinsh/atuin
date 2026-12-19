//! Only the daemon builds indexes. A notification is a hint to catch up from SQLite,
//! so a missed notification or a crash cannot lose an append.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use atuin_common::fs::lock::{LockError, LockMode, LockOptions};
use atuin_common::fs::private;
use itertools::Itertools as _;
use rusqlite::{Connection, OpenFlags, params};
use tantivy::{Index, IndexSettings, IndexWriter, TantivyDocument, Term};
use tokio::sync::watch;
use tokio::task::{JoinError, JoinHandle};
use tracing::warn;
use uuid::Uuid;

use super::super::{AiSessionDatabase, Writer, folded_tokens, fts_fold};
use super::{Cache, Commit, FIELDS, FORMAT, sort_order};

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

/// Tells the search indexer that the thread tables changed. Clones share one channel.
#[derive(Debug, Clone)]
pub(in crate::ai_session::database) struct Changes(Arc<watch::Sender<()>>);

impl Default for Changes {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(())))
    }
}

impl Changes {
    pub(in crate::ai_session::database) fn wake(&self) {
        self.0.send_replace(());
    }
}

/// Keeps the search index of one database up to date until it is stopped or dropped.
#[derive(Debug)]
pub struct SearchIndexer {
    /// Dropping the sender stops the indexer, which receives nothing else on this channel.
    stop: watch::Sender<()>,
    task: JoinHandle<()>,
}

impl SearchIndexer {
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

    /// Keep the index of the database at `path` up to date, and build the index again after each
    /// of `changes`. `readers` is the cache of the searches in this process.
    pub(in crate::ai_session::database) fn spawn(
        path: &Path,
        readers: Cache,
        changes: &Changes,
    ) -> Self {
        let (stop, stopped) = watch::channel(());
        let changes = changes.0.subscribe();
        Self {
            stop,
            task: tokio::spawn(Self::run(path.to_owned(), readers, changes, stopped)),
        }
    }

    /// Stop after the batch that is being indexed, and let go of the database.
    pub async fn stop(self) {
        drop(self.stop);
        if let Err(err) = self.task.await {
            warn!(?err, "thread indexing stopped");
        }
    }

    async fn run(
        path: PathBuf,
        readers: Cache,
        mut changes: watch::Receiver<()>,
        mut stop: watch::Receiver<()>,
    ) {
        let root = Cache::directory(&path);
        let mut last_check = None;
        let mut retry = Self::FIRST_RETRY;
        while stop.has_changed().is_ok() {
            changes.borrow_and_update();
            let validate =
                last_check.is_none_or(|at: Instant| at.elapsed() >= Self::VALIDATE_EVERY);
            let result = match private::ensure_private_dir(&root).await {
                Ok(()) => {
                    let path = path.clone();
                    let root = root.clone();
                    let stop = stop.clone();
                    tokio::task::spawn_blocking(move || refresh(&path, &root, validate, &stop))
                        .await
                        .map_err(Error::Panicked)
                        .flatten()
                }
                Err(err) => Err(err.into()),
            };
            readers.clear();
            if let Err(err) = result {
                // A build that can't succeed, such as one on a full disk, costs as much as one that
                // can. Damage can also be the cause, so check the files before using them again.
                warn!(?err, ?retry, "could not update the thread search index");
                last_check = None;
                if Self::stopped(&mut stop, retry).await {
                    break;
                }
                retry = (retry * 2).min(Self::VALIDATE_EVERY);
                continue;
            }
            retry = Self::FIRST_RETRY;
            if validate {
                last_check = Some(Instant::now());
            }
            tokio::select! {
                // The indexer receives nothing on `stop`, so the wait ends only when it stops.
                _ = stop.changed() => break,
                changed = tokio::time::timeout(Self::IDLE_CHECK, changes.changed()) => match changed {
                    // Every handle of the database is gone, so nothing will change it here.
                    Ok(Err(_)) => break,
                    Ok(Ok(())) if Self::stopped(&mut stop, Self::COALESCE).await => break,
                    Ok(Ok(())) | Err(_) => {}
                },
            }
        }
    }

    /// Wait for `time`, or until the indexer is asked to stop.
    async fn stopped(stop: &mut watch::Receiver<()>, time: Duration) -> bool {
        tokio::time::timeout(time, stop.changed()).await.is_ok()
    }
}

/// Messages between two commits of a build. Readers use each commit, and a build that is
/// interrupted continues from the last one.
const STEP: i64 = 200_000;

/// A `VACUUM` keeps other writers out until it has rewritten the database, which takes seconds. A
/// build that gave up would leave every search without an index until the next attempt.
const BUSY_TIMEOUT: Duration = Duration::from_mins(10);

pub(super) fn refresh(
    path: &Path,
    root: &Path,
    validate: bool,
    stop: &watch::Receiver<()>,
) -> Result<(), Error> {
    let lock = LockOptions {
        create: true,
        mode: LockMode::Exclusive,
    }
    .try_open(&root.join("writer.lock"));
    let _lock = match lock {
        Ok(lock) => lock,
        // Another daemon, which is about to exit, is updating the index.
        Err(LockError::WouldBlock) => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    Writer::configure(&conn)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let result = update(&conn, root, validate, stop);
    if result.is_err() && Commit::read(&conn)?.is_none_or(|published| published.through == 0) {
        // Nobody can use what a failed build leaves behind, and the disk may be full of it.
        retire(root, None);
    }
    result
}

fn update(
    conn: &Connection,
    root: &Path,
    validate: bool,
    stop: &watch::Receiver<()>,
) -> Result<(), Error> {
    let (generation, through, ready): (i64, i64, bool) = conn.query_row(
        "SELECT threads_search_generation, (SELECT coalesce(max(seq), 0) FROM thread_messages),
         threads_search_index_ready FROM store_meta WHERE id = 0",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if !ready {
        return Ok(());
    }
    let current = Commit::read(conn)?.and_then(|published| {
        let index = Index::open_in_dir(published.path(root)).ok()?;
        if validate && !index.validate_checksum().ok()?.is_empty() {
            return None;
        }
        // Opening the segments finds missing files between checksum passes.
        let (held, _) = published.open(&index).ok()??;
        (held.through <= through).then_some((published, held, index))
    });
    let (mut commit, index) = if let Some((published, held, index)) = current {
        // The daemon can exit after Tantivy commits and before SQLite does.
        if held != published && !held.publish(conn)? {
            return Ok(());
        }
        (held, index)
    } else {
        // A damaged index, or one of another generation, takes space that the next one needs.
        retire(root, None);
        if through == 0 {
            conn.execute("DELETE FROM search_commit", [])?;
            return Ok(());
        }
        let commit = Commit {
            directory: Uuid::now_v7(),
            generation,
            through: 0,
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
            return Ok(());
        }
        (commit, index)
    };
    if commit.through < through {
        let mut writer = index.writer_with_num_threads::<TantivyDocument>(1, 32 * 1024 * 1024)?;
        while commit.through < through {
            let next = Commit {
                through: through.min(commit.through + STEP),
                ..commit.clone()
            };
            if !add_messages(conn, &writer, commit.through, next.through, stop)? {
                return Ok(());
            }
            add_sessions(conn, &writer, commit.through, next.through)?;
            // A rebuild of the search tables replaces the rows of every session. The rows are all
            // from this generation if it is still the current one after they were read.
            if !next.is_current(conn)? {
                return Ok(());
            }
            let mut prepared = writer.prepare_commit()?;
            prepared.set_payload(&next.payload());
            prepared.commit()?;
            // Merges can take seconds, so readers get the commit first.
            if !next.publish(conn)? {
                return Ok(());
            }
            commit = next;
        }
        writer.wait_merging_threads()?;
    }
    retire(root, Some(&commit));
    Ok(())
}

impl Commit {
    fn is_current(&self, conn: &Connection) -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM store_meta
             WHERE id = 0 AND threads_search_generation = ? AND threads_search_index_ready)",
            [self.generation],
            |r| r.get(0),
        )
    }

    /// Tell readers about this commit, unless its generation is over.
    fn publish(&self, conn: &Connection) -> rusqlite::Result<bool> {
        let published = conn.execute(
            "INSERT OR REPLACE INTO search_commit(id, directory, version, generation, through_seq)
             SELECT 0, ?1, ?2, ?3, ?4 FROM store_meta
             WHERE id = 0 AND threads_search_generation = ?3 AND threads_search_index_ready",
            params![self.directory.to_string(), FORMAT, self.generation, self.through],
        )?;
        Ok(published != 0)
    }
}

fn retire(root: &Path, current: Option<&Commit>) {
    let keep = current.map(|c| c.path(root));
    let Ok(entries) = root.read_dir() else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if Some(&path) == keep.as_ref() {
            continue;
        }
        let name = entry.file_name();
        if let Some(id) = name.to_str().and_then(|n| n.strip_prefix("index-"))
            && Uuid::parse_str(id).is_ok()
            && let Err(err) = fs::remove_dir_all(path)
        {
            warn!(?err, "could not retire a thread search index");
        }
    }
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
) -> Result<bool, Error> {
    // Reading pins the WAL. Drop the cursor before decoding the bodies or waiting for
    // Tantivy, so the capture writer can checkpoint during a large import.
    let mut stmt = conn.prepare(
        "SELECT m.seq, m.session, msg.content, msg.content_z
         FROM msg_meta m CROSS JOIN thread_messages msg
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
