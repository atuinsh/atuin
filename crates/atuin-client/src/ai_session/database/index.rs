//! A disposable search index for one projection of the threads database.
//!
//! SQLite publishes a directory and a sequence number after Tantivy commits. A reader
//! pins both snapshots for the duration of a query. It reads any newer messages and
//! session revisions directly from the same SQLite transaction.
//!
//! Tantivy commits first, so for a moment the index covers more than SQLite says. A reader uses
//! such an index as it is: the rows of a search come from SQLite, which leaves out a message that
//! the snapshot doesn't hold yet.

#[cfg(test)]
mod tests;
mod worker;

use std::collections::HashSet;
use std::ops::Bound::{Excluded, Included, Unbounded};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use atuin_common::panic::AbortCleanup;
use atuin_common::path::AbsPathBuf;
use itertools::Itertools as _;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension as _};
use tantivy::index::{IndexMeta, SegmentReader};
use tantivy::query::{
    BooleanQuery, EnableScoring, PhraseQuery, Query, RangeQuery, RegexPhraseQuery, TermQuery,
};
use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, Schema, Term, TextFieldIndexing, TextOptions,
};
use tantivy::{Index, IndexSortByField, Order, TERMINATED};
use tracing::{debug, warn};
use uuid::Uuid;
pub(super) use worker::Indexer;

use super::{QueryTerms, prefix_successor};

/// What an index holds and how its text is split. Change this with [`FIELDS`], [`fts_fold`] or
/// [`folded_tokens`], so that the daemon replaces every index that an older build wrote.
///
/// A release that leaves these alone keeps the index. Until an index is replaced, a search has to
/// decode every message.
///
/// [`fts_fold`]: super::fts_fold
/// [`folded_tokens`]: super::folded_tokens
const FORMAT: &str = "1";

fn sort_order() -> IndexSortByField {
    IndexSortByField {
        field: "id".into(),
        order: Order::Desc,
    }
}

struct Fields {
    schema: Schema,
    id: Field,
    session: Field,
    owner: Field,
    body: Field,
    title: Field,
    meta: Field,
}

static FIELDS: LazyLock<Fields> = LazyLock::new(|| {
    // The projection and queries share the same folding and token boundaries.
    let positions = {
        TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer("whitespace")
                .set_index_option(IndexRecordOption::WithFreqsAndPositions)
                .set_fieldnorms(false),
        )
    };
    let mut schema = Schema::builder();
    Fields {
        id: schema.add_i64_field("id", FAST),
        // Only session documents can be replaced within a generation.
        session: schema.add_i64_field("session", INDEXED),
        // The session of a message, which no update can change within a generation.
        owner: schema.add_i64_field("owner", FAST),
        body: schema.add_text_field("body", positions.clone()),
        title: schema.add_text_field("title", positions.clone()),
        meta: schema.add_text_field("meta", positions),
        schema: schema.build(),
    }
});

#[derive(Debug, Clone, PartialEq, Eq)]
struct Commit {
    directory: Uuid,
    generation: i64,
    through: i64,
}

impl Commit {
    fn read(conn: &Connection) -> rusqlite::Result<Option<Self>> {
        let row = conn
            .query_row(
                "SELECT directory, c.generation, through_seq FROM search_commit c
                 JOIN projection_state p ON p.id = c.id AND p.generation = c.generation
                 WHERE version = ? AND search_index_ready
                 AND through_seq <= (SELECT seq FROM thread_search_head)",
                [FORMAT],
                |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row.and_then(|(dir, generation, through)| {
            Some(Self {
                directory: Uuid::parse_str(&dir).ok()?,
                generation,
                through,
            })
        }))
    }

    fn payload(&self) -> String {
        format!("{FORMAT}/{}/{}/{}", self.directory, self.generation, self.through)
    }

    /// What an index holds: this commit, or a later one of the same build that SQLite doesn't know
    /// about yet.
    fn held(&self, metas: &IndexMeta) -> Option<Self> {
        if metas.schema != FIELDS.schema || metas.index_settings.sort_by_field != Some(sort_order())
        {
            return None;
        }
        let build = format!("{FORMAT}/{}/{}/", self.directory, self.generation);
        let through = metas.payload.as_deref()?.strip_prefix(&build)?.parse().ok()?;
        (through >= self.through).then_some(Self {
            through,
            ..self.clone()
        })
    }

    fn path(&self, root: &Path) -> PathBuf {
        root.join(format!("index-{}", self.directory))
    }

    /// Open the segments of `index`, with the commit that they belong to.
    ///
    /// `IndexReader` takes a lock for this, which needs write access and sleeps if another process
    /// holds the lock. A merge can delete a segment here instead, and then the metadata already
    /// names the segment that replaces it.
    fn open(&self, index: &Index) -> tantivy::Result<Option<(Self, Segments)>> {
        const ATTEMPTS: usize = 5;

        let mut attempt = 1;
        loop {
            let metas = index.load_metas()?;
            let Some(held) = self.held(&metas) else {
                return Ok(None);
            };
            let segments = metas
                .segments
                .into_iter()
                .map(|segment| SegmentReader::open(&index.segment(segment)))
                .collect::<tantivy::Result<Segments>>();
            match segments {
                Ok(segments) => return Ok(Some((held, segments))),
                Err(err) if attempt == ATTEMPTS => return Err(err),
                Err(_) => attempt += 1,
            }
        }
    }
}

type Segments = Arc<[SegmentReader]>;

/// The published commit that was read last, with what its index held at that time.
#[derive(Clone, Default)]
pub(super) struct Cache(Arc<Mutex<Option<(Commit, Snapshot)>>>);

impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Cache").field(&self.0.lock().as_ref().map(|(commit, _)| commit)).finish()
    }
}

impl Cache {
    /// Where the index of the database at `path` is.
    ///
    /// SQLite follows a link to a database, so the index is beside the file that the link leads to.
    pub(super) fn directory(path: &Path) -> PathBuf {
        AbsPathBuf::canonicalize(path)
            .map_or_else(|_| path.to_owned(), Into::into)
            .with_added_extension("search")
    }

    /// Delete the index of the database at `path` if a panic aborts the process while the guard is
    /// held.
    ///
    /// Tantivy panics on some damage, and a build that aborts can't catch that. Each search would
    /// then end its process until the daemon next checks the index. Without an index, searches
    /// read the database, and the daemon builds a new one.
    pub(super) fn discard_on_abort(path: &Path) -> AbortCleanup {
        let path = path.to_owned();
        AbortCleanup::new(move || {
            // Logging could panic, or wait for a lock that the panicking thread holds.
            worker::retire_with(&Self::directory(&path), None, |_| {});
        })
    }

    /// Let go of the index, whose files take up space for as long as they are open.
    pub(super) fn clear(&self) {
        *self.0.lock() = None;
    }

    /// The index, for a search that reads the database through `conn`.
    pub(super) fn snapshot(&self, conn: &Connection) -> rusqlite::Result<Snapshot> {
        let snapshot = self.published(conn)?;
        let last: i64 = conn.query_row("SELECT seq FROM thread_search_head", [], |r| r.get(0))?;
        Ok(Snapshot {
            ahead: snapshot.through > last,
            ..snapshot
        })
    }

    fn published(&self, conn: &Connection) -> rusqlite::Result<Snapshot> {
        // A build that has just started has nothing to find, and opening its files would get in the
        // way of its first commit on Windows.
        let Some(commit) = Commit::read(conn)?.filter(|commit| commit.through > 0) else {
            self.clear();
            return Ok(Snapshot::default());
        };
        if let Some((current, snapshot)) = self.0.lock().as_ref()
            && *current == commit
        {
            return Ok(snapshot.clone());
        }
        let Some(path) = conn.path() else {
            return Ok(Snapshot::default());
        };
        let directory = commit.path(&Self::directory(Path::new(path)));
        match Index::open_in_dir(directory).and_then(|index| commit.open(&index)) {
            Ok(Some((held, segments))) => {
                let snapshot = Snapshot {
                    through: held.through,
                    segments: Some(segments),
                    ahead: false,
                };
                *self.0.lock() = Some((commit, snapshot.clone()));
                Ok(snapshot)
            }
            Err(err) => {
                warn!(?err, "could not open the thread search index");
                Ok(Snapshot::default())
            }
            Ok(None) => Ok(Snapshot::default()),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Scope {
    Body,
    Title,
    Meta,
    Session,
}

#[derive(Clone, Default)]
pub(super) struct Snapshot {
    through: i64,
    segments: Option<Segments>,
    /// Whether the index holds changes that the search can't see in the database. A message stays
    /// the same once it is stored, but a rename replaces the title that the search should find.
    ahead: bool,
}

/// What the index says about a query.
pub(super) struct Candidates {
    /// The last sequence number that the index covers.
    pub(super) through: i64,
    /// Matching ids in descending order.
    pub(super) hits: Box<dyn Iterator<Item = i64>>,
    /// Whether a hit only might match, so that its text has to be checked.
    pub(super) verify: bool,
}

impl Snapshot {
    /// Look up `terms`. If the index is unavailable, the caller reads the whole projection as an
    /// unindexed tail.
    ///
    /// `sessions` limits the ids to those sessions and their messages.
    pub(super) fn candidates(
        &self,
        terms: &QueryTerms,
        scope: Scope,
        sessions: Option<&Arc<HashSet<i64>>>,
    ) -> Candidates {
        let usable = matches!(scope, Scope::Body) || !self.ahead;
        if let Some(segments) = self.segments.as_ref().filter(|_| usable) {
            let fields: &[Field] = match scope {
                Scope::Body => &[FIELDS.body],
                Scope::Title => &[FIELDS.title],
                Scope::Meta => &[FIELDS.meta],
                Scope::Session => &[FIELDS.title, FIELDS.meta],
            };
            let owner = match scope {
                Scope::Body => "owner",
                Scope::Title | Scope::Meta | Scope::Session => "id",
            };
            for precision in [Precision::Exact, Precision::Superset] {
                let only = sessions.map(|sessions| (owner, sessions));
                match matches(segments, fields, terms, precision, only) {
                    Ok(hits) => {
                        return Candidates {
                            through: self.through,
                            hits: Box::new(hits),
                            verify: matches!(precision, Precision::Superset),
                        };
                    }
                    Err(err) => {
                        debug!(?err, ?precision, "the thread search index can't answer a query");
                    }
                }
            }
            warn!("could not read the thread search index");
        }
        Candidates {
            through: 0,
            hits: Box::new(std::iter::empty()),
            verify: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Precision {
    Exact,
    /// Everything that matches, with messages that hold the words of a phrase somewhere else.
    ///
    /// Tantivy refuses to expand the prefix at the end of a phrase into more than 16,384 words, or
    /// to look for a very long one.
    Superset,
}

fn matches(
    segments: &[SegmentReader],
    fields: &[Field],
    terms: &QueryTerms,
    precision: Precision,
    only: Option<(&str, &Arc<HashSet<i64>>)>,
) -> tantivy::Result<impl Iterator<Item = i64> + use<>> {
    let mut clauses = Vec::new();
    for (words, prefix) in &terms.phrases {
        // One phrase must fit in one column. Different phrases may span the title and metadata.
        let mut alternatives = Vec::new();
        for &field in fields {
            alternatives.push(phrase(field, words, *prefix, precision));
        }
        clauses.push(if alternatives.len() == 1 {
            alternatives.remove(0)
        } else {
            Box::new(BooleanQuery::union(alternatives))
        });
    }
    let query = BooleanQuery::intersection(clauses);
    let weight = query.weight(EnableScoring::disabled_from_schema(&FIELDS.schema))?;
    // Each segment is sorted by descending id, including after merges. Stop consuming
    // postings as soon as the ranker has enough eligible messages from distinct groups.
    let mut streams = Vec::new();
    for segment in segments {
        let ids = segment.fast_fields().i64("id")?;
        let only = match only {
            Some((owner, sessions)) => {
                Some((segment.fast_fields().i64(owner)?, Arc::clone(sessions)))
            }
            None => None,
        };
        let alive = segment.alive_bitset().cloned();
        let mut scorer = weight.scorer(segment, 1.0)?;
        streams.push(std::iter::from_fn(move || {
            while scorer.doc() != TERMINATED {
                let doc = scorer.doc();
                scorer.advance();
                if alive.as_ref().is_none_or(|set| set.is_alive(doc))
                    && only.as_ref().is_none_or(|(owner, sessions)| {
                        owner.first(doc).is_some_and(|id| sessions.contains(&id))
                    })
                    && let Some(id) = ids.first(doc)
                {
                    return Some(id);
                }
            }
            None
        }));
    }
    Ok(streams.into_iter().kmerge_by(|a, b| a > b))
}

fn phrase(field: Field, words: &[String], prefix: bool, precision: Precision) -> Box<dyn Query> {
    if let [word] = words {
        let term = Term::from_field_text(field, word);
        if prefix {
            let end = prefix_successor(word)
                .map(|word| Excluded(Term::from_field_text(field, &word)))
                .unwrap_or(Unbounded);
            return Box::new(RangeQuery::new(Included(term), end));
        }
        return Box::new(TermQuery::new(term, IndexRecordOption::Basic));
    }
    if prefix && matches!(precision, Precision::Superset) {
        let last = words.len() - 1;
        return Box::new(BooleanQuery::intersection(
            words
                .iter()
                .enumerate()
                .map(|(i, word)| phrase(field, std::slice::from_ref(word), i == last, precision))
                .collect(),
        ));
    }
    if prefix {
        // The tokenizer emits only alphanumerics. A regex phrase expands the final token
        // without silently dropping matches after the first 50 terms of a PhrasePrefixQuery.
        let mut patterns = words.to_vec();
        patterns.last_mut().expect("nonempty phrase").push_str(".*");
        return Box::new(RegexPhraseQuery::new(field, patterns));
    }
    Box::new(PhraseQuery::new(
        words.iter().map(|word| Term::from_field_text(field, word)).collect(),
    ))
}
