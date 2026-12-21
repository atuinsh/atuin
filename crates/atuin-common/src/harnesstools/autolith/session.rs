//! Reading Autolith conversations from `$XDG_DATA_HOME/autolith/conversations/<id>/`.
//!
//! Each conversation is a directory named by its channel id. The directory holds numbered `.sexp`
//! segment files, each a stream of top-level Common Lisp S-expressions. A record is a plist whose
//! first element names its kind: `:CONVERSATION` (the header), `:CONFIGURATION`, `:MESSAGE`,
//! `:PROVIDER-ITEM`, `:PROVIDER`, `:TURN-ABORTED` and `:TITLE`. Records that are not messages,
//! such as `:CONTEXT-USAGE` and `:USER-OPERATION`, are skipped.
//!
//! **Ids and rows.** A `:MESSAGE` row takes its id from `:SUBMISSION :ID`. A `:PROVIDER-ITEM` row
//! takes `seq-<its :SEQ>`, because Autolith writes no id on those records. A `:PROVIDER` record
//! carries the model call's usage and response id: it stamps both on the turn's `:PROVIDER-ITEM`
//! rows, which are held until it arrives. A `:TURN-ABORTED` record becomes an assistant error row
//! with an `error` or `aborted` stop reason. Rows link to the conversation row before them in file
//! order; a title row links to none and is no one's parent, as in Kiro's reader.
//!
//! **Titles.** A `:TITLE` record's `:SOURCE :INITIAL` is Autolith's first-message-derived title, so
//! it maps to [`TitleSource::Generated`]. `:NAMED`, `:USER` and `:EXPLICIT` map to
//! [`TitleSource::Named`], `:SUMMARY` to [`TitleSource::Summary`], `:AGENT` to
//! [`TitleSource::Agent`], and any other source to [`TitleSource::Generated`].
//!
//! **Checkpoints.** A checkpoint's `at` is the 1-based ordinal of the record it was taken after,
//! across all segments in file-name order, and its digest is xxh3 of that record's bytes. A read
//! resumed from a checkpoint replays the earlier records silently to rebuild the conversation
//! context, then yields only the rows after the checkpoint. If the record at that ordinal changed
//! or vanished, the read starts over with a later checkpoint generation.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use futures::{Stream, StreamExt};
use jiff::Timestamp;
use serde_json::Value;
use tokio::sync::watch;
use typed_builder::TypedBuilder;
use xxhash_rust::xxh3::xxh3_64;

use crate::fs::tree_watcher::{FileStat, TreeWatcher};
use crate::harnesstools::resume;
use crate::harnesstools::session::model::{
    Content, MessageId, Role, StopReason, TitleChange, TitleSource, Usage,
};
use crate::harnesstools::session::synthetic::SYNTHETIC;
use crate::harnesstools::session::{
    Checkpoint, Listener, Message, MessageError, Observable, RuntimeError, Session, SessionId,
    Sessions, WatchError, modified_after,
};
use crate::path::{AbsPathBuf, PathBufExt as _};
use crate::sync::BlockingPool;

/// The file stem of the first segment of a conversation.
const FIRST_SEGMENT: &str = "00000000000000000001.sexp";

/// The extension of Autolith conversation segment files.
const SEGMENT_EXT: &str = "sexp";

/// The role of the reader's own title rows, which no record has.
const TITLE_ROW: &str = "atuin-title";

/// Seconds between the Common Lisp universal time epoch and the Unix epoch.
const CL_UNIX_EPOCH: i64 = 2_208_988_800;

/// Where Autolith keeps conversations: `$XDG_DATA_HOME/autolith/conversations`, else
/// `~/.local/share/autolith/conversations`.
pub(crate) fn default_root() -> PathBuf {
    super::data_dir().joined("conversations")
}

/// The first segment of conversation `id` under the conversations directory `root`, when it is
/// there.
pub(crate) fn locate(root: &Path, id: &str) -> Option<PathBuf> {
    if !resume::is_plain_name(id) {
        return None;
    }
    let path = root.to_path_buf().joined(id).joined(FIRST_SEGMENT);
    path.is_file().then_some(path)
}

/// The conversation a segment file `path` under the conversations directory `root` belongs to.
fn session_of(root: &Path, path: &Path) -> Option<SessionId> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = relative.components();
    let id = match parts.next()? {
        Component::Normal(name) => name.to_str()?,
        _ => return None,
    };
    let Component::Normal(file) = parts.next()? else {
        return None;
    };
    if parts.next().is_some() || !resume::is_plain_name(id) {
        return None;
    }
    (Path::new(file).extension() == Some(OsStr::new(SEGMENT_EXT)))
        .then(|| SessionId::from(id.to_owned()))
}

/// A parsed top-level record, with the source text its digest is taken over.
#[derive(Debug, Clone)]
struct Record {
    /// The record's 1-based ordinal across the conversation's segments.
    ordinal: u64,
    /// The record's source text, without surrounding whitespace.
    raw: String,
    form: Sexp,
}

/// The record with `ordinal`, when it is there. [`read_records`] assigns contiguous, 1-based
/// ordinals in the order of the returned vector, so a record is found by position.
fn record_at(records: &[Record], ordinal: u64) -> Option<&Record> {
    let index = usize::try_from(ordinal.checked_sub(1)?).ok()?;
    records.get(index).filter(|record| record.ordinal == ordinal)
}

/// Read every complete record of the conversation directory `dir`, in segment file-name order.
fn read_records(dir: &Path) -> std::io::Result<Vec<Record>> {
    let mut files = Vec::new();
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                let path = entry.path();
                let file_type = entry.file_type()?;
                if file_type.is_file()
                    && path.extension() == Some(OsStr::new(SEGMENT_EXT))
                {
                    files.push(path);
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    }
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    let mut records = Vec::new();
    let mut ordinal = 0u64;
    for path in files {
        let bytes = std::fs::read(&path)?;
        let text = String::from_utf8_lossy(&bytes);
        for parsed in parse_forms(&text) {
            ordinal += 1;
            records.push(Record {
                ordinal,
                raw: parsed.raw,
                form: parsed.form,
            });
        }
    }
    Ok(records)
}

#[derive(Debug, Clone, TypedBuilder)]
pub struct AutolithSessions {
    #[builder(default, setter(strip_option, into))]
    root: Option<PathBuf>,
    pool: BlockingPool,
}

impl AutolithSessions {
    fn resolve_root(&self) -> PathBuf {
        self.root.clone().unwrap_or_else(default_root)
    }
}

/// Whether conversation directory `dir` holds a segment file. A directory or entry that cannot be
/// read is an error, so a caller reports it instead of counting the conversation as empty.
fn has_segment(dir: &Path) -> std::io::Result<bool> {
    let mut found = false;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && entry.path().extension() == Some(OsStr::new(SEGMENT_EXT))
        {
            found = true;
        }
    }
    Ok(found)
}

/// Every conversation directory under `root` that holds a segment file.
fn scan(root: &Path, pool: &BlockingPool) -> Vec<Result<AutolithSession, RuntimeError>> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) => return vec![Err(RuntimeError::Io(err))],
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                out.push(Err(RuntimeError::Io(err)));
                continue;
            }
        };
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(err) => {
                out.push(Err(RuntimeError::Io(err)));
                continue;
            }
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !resume::is_plain_name(&id) {
            continue;
        }
        let dir = entry.path();
        match has_segment(&dir) {
            Ok(true) => {
                out.push(Ok(AutolithSession::open(SessionId::from(id), dir, pool.clone())));
            }
            Ok(false) => {}
            Err(err) => out.push(Err(RuntimeError::Io(err))),
        }
    }
    out
}

impl Sessions for AutolithSessions {
    type Listener = AutolithListener;

    fn last_active(&self) -> Option<SystemTime> {
        crate::fs::newest_modified(self.resolve_root())
    }

    fn listener(&self) -> Result<AutolithListener, RuntimeError> {
        let root = self.resolve_root();
        if !root.is_dir() {
            return Err(RuntimeError::NotFound(root));
        }
        Ok(AutolithListener {
            root,
            pool: self.pool.clone(),
        })
    }

    fn existing(
        &self,
    ) -> Result<
        impl Stream<Item = Result<AutolithSession, RuntimeError>> + Send + 'static,
        RuntimeError,
    > {
        let root = self.resolve_root();
        if !root.is_dir() {
            return Err(RuntimeError::NotFound(root));
        }
        let pool = self.pool.clone();
        Ok(async_stream::stream! {
            let scan_pool = pool.clone();
            let scan_root = root.clone();
            let found = pool.run(move || scan(&scan_root, &scan_pool)).await;
            match found {
                Ok(items) => {
                    for item in items {
                        yield item;
                    }
                }
                Err(cancelled) => {
                    yield Err(RuntimeError::Io(std::io::Error::other(cancelled)));
                }
            }
        })
    }
}

impl Observable for super::Autolith {
    type Sessions = AutolithSessions;

    fn sessions(&self, pool: BlockingPool) -> AutolithSessions {
        AutolithSessions::builder().pool(pool).build()
    }
}

#[derive(Debug, Clone)]
pub struct AutolithListener {
    root: PathBuf,
    pool: BlockingPool,
}

impl Listener for AutolithListener {
    type Session = AutolithSession;

    fn watch(self) -> impl Stream<Item = Result<AutolithSession, WatchError>> + Send + 'static {
        let (root, pool) = (self.root, self.pool);
        async_stream::stream! {
            // The watcher reports paths under the canonical root.
            let canonical = AbsPathBuf::canonicalize(&root)
                .map_or_else(|_| root.clone(), PathBuf::from);
            let files = {
                let canonical = canonical.clone();
                TreeWatcher::builder()
                    .filter(move |path| session_of(&canonical, path).is_some())
                    .watch(&root)
            };
            let files = match files {
                Ok(files) => files,
                Err(err) => {
                    yield Err(WatchError::from(err));
                    return;
                }
            };
            // Every segment of a conversation feeds one change channel. The default `events`
            // keeps one live stream per session id and replaces it when the watcher reports the
            // session again; a stream watching a single segment would miss writes to any of the
            // conversation's other segments.
            let mut conversations: HashMap<SessionId, (watch::Sender<FileStat>, watch::Receiver<FileStat>)> =
                HashMap::new();
            let mut forwards = Vec::new();
            for await file in files {
                let (path, stat) = file.into_parts();
                let Some(id) = session_of(&canonical, &path) else {
                    continue;
                };
                let Some(dir) = path.parent().map(Path::to_path_buf) else {
                    continue;
                };
                let now = *stat.borrow();
                let (tx, rx) =
                    conversations.entry(id.clone()).or_insert_with(|| watch::channel(now));
                // The initial report is a change too: another segment appeared or changed.
                let _ = tx.send(now);
                let tx = tx.clone();
                let mut forward = stat;
                forwards.push(tokio::spawn(async move {
                    while forward.changed().await.is_ok() {
                        let _ = tx.send(*forward.borrow());
                    }
                }));
                yield Ok(AutolithSession {
                    id,
                    dir,
                    changes: Some(rx.clone()),
                    pool: pool.clone(),
                });
            }
            for forward in forwards {
                forward.abort();
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct AutolithSession {
    id: SessionId,
    /// The conversation's directory, holding its segment files.
    dir: PathBuf,
    /// Wakes the read when a segment changes; `None` reads the conversation once.
    changes: Option<watch::Receiver<FileStat>>,
    pool: BlockingPool,
}

impl AutolithSession {
    /// A session over the conversation directory `dir` as it stands:
    /// [`messages`](Session::messages) ends at its end.
    #[must_use]
    pub fn open(id: SessionId, dir: PathBuf, pool: BlockingPool) -> Self {
        Self {
            id,
            dir,
            changes: None,
            pool,
        }
    }

    /// The records from `from` on: a checkpoint is the ordinal and xxh3 digest of one record,
    /// and a read replays earlier records silently to rebuild the conversation context.
    fn messages_at(
        self,
        from: Option<Checkpoint>,
    ) -> impl Stream<Item = Result<(Checkpoint, AutolithMessage), MessageError>> + Send + 'static
    {
        async_stream::stream! {
            let mut changes = self.changes.clone();
            let mut generation = 0u32;
            let mut suppress_through = 0u64;
            // The ordinal and digest of the last record whose row was yielded, so a rewrite under
            // a followed read restarts it.
            let mut boundary: Option<(u64, u64)> = None;
            let mut resume = from;
            loop {
                let dir = self.dir.clone();
                let records = self.pool.run(move || read_records(&dir)).await;
                let records = match records {
                    Ok(Ok(records)) => records,
                    Ok(Err(err)) => {
                        tracing::warn!(
                            path = %self.dir.display(),
                            %err,
                            "can't read an Autolith conversation"
                        );
                        yield Err(MessageError::Incomplete);
                        break;
                    }
                    Err(cancelled) => {
                        tracing::warn!(
                            path = %self.dir.display(),
                            %cancelled,
                            "can't read an Autolith conversation"
                        );
                        yield Err(MessageError::Incomplete);
                        break;
                    }
                };
                if let Some(checkpoint) = resume.take() {
                    let holds = if checkpoint.at == 0 {
                        checkpoint.names(b"")
                    } else {
                        record_at(&records, checkpoint.at)
                            .is_some_and(|record| checkpoint.names(record.raw.as_bytes()))
                    };
                    if holds {
                        suppress_through = checkpoint.at;
                    } else {
                        generation = checkpoint.generation.wrapping_add(1);
                        suppress_through = 0;
                        boundary = None;
                    }
                } else if let Some((at, digest)) = boundary {
                    let holds = record_at(&records, at)
                        .is_some_and(|record| xxh3_64(record.raw.as_bytes()) == digest);
                    if !holds {
                        tracing::debug!(
                            path = %self.dir.display(),
                            "an Autolith conversation changed under a read; reading it again"
                        );
                        generation = generation.wrapping_add(1);
                        suppress_through = 0;
                        boundary = None;
                    }
                }

                let mut processor = Processor::default();
                let mut emitted = Vec::new();
                for record in &records {
                    processor.absorb(record, &mut emitted);
                }
                // A title record can sit between a provider item and the `:PROVIDER` that
                // flushes it. Rows are yielded in record order, and nothing from the earliest
                // row still held on (for a later record) is yielded until it flushes: otherwise
                // a checkpoint would pass the held row, or a row after it could hide it.
                let held = processor.pending.iter().map(|pending| pending.ordinal).min();
                emitted.sort_by_key(|(ordinal, _)| *ordinal);
                for (ordinal, message) in emitted {
                    if ordinal <= suppress_through || held.is_some_and(|held| ordinal >= held) {
                        continue;
                    }
                    let Some(record) = record_at(&records, ordinal) else {
                        continue;
                    };
                    let checkpoint = Checkpoint {
                        generation,
                        ..Checkpoint::new(ordinal, record.raw.as_bytes())
                    };
                    boundary = Some((ordinal, checkpoint.digest));
                    // Everything up to this row is now yielded: the next read resumes past it
                    // instead of replaying the conversation's earlier rows.
                    suppress_through = suppress_through.max(ordinal);
                    yield Ok((checkpoint, message));
                }

                match changes.as_mut() {
                    Some(wake) => {
                        if wake.changed().await.is_err() {
                            // The watched file is gone: read what changed once more, then end.
                            changes = None;
                        }
                    }
                    None => break,
                }
            }
        }
    }
}

impl Session for AutolithSession {
    type Message = AutolithMessage;

    fn id(&self) -> SessionId {
        self.id.clone()
    }

    fn messages_from(
        self,
        from: Option<Checkpoint>,
    ) -> impl Stream<Item = Result<(Checkpoint, AutolithMessage), MessageError>> + Send + 'static
    {
        self.messages_at(from)
    }

    fn read(
        &self,
    ) -> impl Stream<Item = Result<AutolithMessage, MessageError>> + Send + 'static {
        Self {
            changes: None,
            ..self.clone()
        }
        .messages_at(None)
        .map(|item| item.map(|(_, message)| message))
    }

    async fn changed_after(mut self, since: SystemTime) -> Option<Self> {
        modified_after(self.changes.as_mut(), since).await?;
        Some(self)
    }
}

/// One row of an Autolith conversation: a user message, a provider item, an error turn or a title.
#[derive(Debug, Clone)]
pub struct AutolithMessage {
    id: String,
    parent: Option<String>,
    at: Option<Timestamp>,
    role: Role,
    content: Vec<Content>,
    model: Option<String>,
    provider: Option<String>,
    usage: Option<Usage>,
    stop: Option<StopReason>,
    turn_id: Option<String>,
    cwd: Option<PathBuf>,
    title: Option<TitleChange>,
}

impl Message for AutolithMessage {
    fn id(&self) -> Option<MessageId> {
        Some(MessageId::from(self.id.clone()))
    }

    fn role(&self) -> Role {
        self.role.clone()
    }

    fn timestamp(&self) -> Option<Timestamp> {
        self.at
    }

    fn content(&self) -> Vec<Content> {
        self.content.clone()
    }

    fn model(&self) -> Option<String> {
        self.model.clone()
    }

    fn provider(&self) -> Option<String> {
        self.provider.clone()
    }

    fn usage(&self) -> Option<Usage> {
        self.usage
    }

    fn stop_reason(&self) -> Option<StopReason> {
        self.stop.clone()
    }

    fn cwd(&self) -> Option<PathBuf> {
        self.cwd.clone()
    }

    fn parent_id(&self) -> Option<MessageId> {
        self.parent.clone().map(MessageId::from)
    }

    fn turn_id(&self) -> Option<String> {
        self.turn_id.clone()
    }

    fn title(&self) -> Option<TitleChange> {
        self.title.clone()
    }
}

/// What a conversation has told the reader so far, and the rows waiting for their turn's
/// `:PROVIDER` record.
#[derive(Debug, Default)]
struct Processor {
    cwd: Option<PathBuf>,
    model: Option<String>,
    provider: Option<String>,
    /// The id of the conversation row before the next one.
    last_id: Option<String>,
    /// The `:PROVIDER-ITEM` rows of the current turn, held for its `:PROVIDER` usage and response
    /// id.
    pending: Vec<Pending>,
    /// The failure message of the current turn's failed `:PROVIDER`, for its `:TURN-ABORTED`.
    failure: Option<String>,
    turn_id: Option<String>,
    turn_model: Option<String>,
    turn_provider: Option<String>,
}

/// A held `:PROVIDER-ITEM` row, not yet emitted.
#[derive(Debug)]
struct Pending {
    ordinal: u64,
    id: String,
    parent: Option<String>,
    at: Option<Timestamp>,
    content: Vec<Content>,
}

impl Pending {
    fn into_message(self, model: Option<String>, provider: Option<String>) -> AutolithMessage {
        AutolithMessage {
            id: self.id,
            parent: self.parent,
            at: self.at,
            role: Role::Assistant,
            content: self.content,
            model,
            provider,
            usage: None,
            stop: None,
            turn_id: None,
            cwd: None,
            title: None,
        }
    }
}

impl Processor {
    fn absorb(&mut self, record: &Record, out: &mut Vec<(u64, AutolithMessage)>) {
        let Some(form) = record.form.as_list() else {
            tracing::debug!("skipping an Autolith record that is not a list");
            return;
        };
        let Some(kind) = form.first().and_then(Sexp::symbol) else {
            tracing::debug!("skipping an Autolith record with no kind");
            return;
        };
        match kind {
            ":CONVERSATION" => self.conversation(&record.form),
            ":CONFIGURATION" => self.configuration(&record.form),
            ":MESSAGE" => self.message(record, &record.form, out),
            ":PROVIDER-ITEM" => self.provider_item(record, &record.form),
            ":PROVIDER" => self.provider(record, &record.form, out),
            ":TURN-ABORTED" => self.turn_aborted(record, &record.form, out),
            ":TITLE" => self.title(record, &record.form, out),
            ":USER-OPERATION" | ":CONTEXT-USAGE" => {}
            other => tracing::debug!(kind = other, "skipping an Autolith record"),
        }
    }

    fn conversation(&mut self, form: &Sexp) {
        if let Some(dir) = prop(form, ":DIRECTORY").and_then(Sexp::as_str) {
            self.cwd = Some(PathBuf::from(dir));
        }
        self.update_model(form);
    }

    fn configuration(&mut self, form: &Sexp) {
        self.update_model(form);
    }

    fn update_model(&mut self, form: &Sexp) {
        if let Some(model) = prop(form, ":MODEL").and_then(Sexp::as_str) {
            self.model = Some(model.to_owned());
        }
        if let Some(provider) = prop(form, ":MODEL-PROVIDER").and_then(Sexp::as_str) {
            self.provider = Some(provider.to_owned());
        }
    }

    fn message(&mut self, record: &Record, form: &Sexp, out: &mut Vec<(u64, AutolithMessage)>) {
        if !self.pending.is_empty() {
            self.flush_pending(out, None, &StopReason::EndTurn);
        }
        let role = match prop(form, ":ROLE").and_then(Sexp::symbol) {
            Some(":ASSISTANT") => Role::Assistant,
            Some(":SYSTEM") => Role::System,
            Some(":TOOL") => Role::Tool,
            _ => Role::User,
        };
        let Some(text) = message_content(form) else {
            tracing::debug!("skipping an Autolith message with no text");
            return;
        };
        let id = prop(form, ":SUBMISSION")
            .and_then(|submission| prop(submission, ":ID"))
            .and_then(Sexp::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("seq-{}", seq_of(form, record.ordinal)));
        let parent = self.last_id.clone();
        self.last_id = Some(id.clone());
        out.push((
            record.ordinal,
            AutolithMessage {
                id,
                parent,
                at: prop(form, ":TIME").and_then(cl_time),
                role,
                content: vec![Content::Text(text)],
                model: self.model.clone(),
                provider: self.provider.clone(),
                usage: None,
                stop: None,
                turn_id: None,
                cwd: self.cwd.clone(),
                title: None,
            },
        ));
    }

    fn provider_item(&mut self, record: &Record, form: &Sexp) {
        let content = provider_item_content(form);
        if content.is_empty() {
            tracing::debug!("skipping an Autolith provider item with no text or reasoning");
            return;
        }
        let id = prop(form, ":ID")
            .and_then(Sexp::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("seq-{}", seq_of(form, record.ordinal)));
        let parent = self.last_id.clone();
        self.last_id = Some(id.clone());
        self.pending.push(Pending {
            ordinal: record.ordinal,
            id,
            parent,
            at: prop(form, ":TIME").and_then(cl_time),
            content,
        });
    }

    fn provider(&mut self, record: &Record, form: &Sexp, out: &mut Vec<(u64, AutolithMessage)>) {
        let metadata = prop(form, ":METADATA");
        let usage = metadata.and_then(|meta| prop(meta, ":USAGE")).and_then(parse_usage);
        let failure = metadata
            .and_then(|meta| prop(meta, ":FAILURE"))
            .and_then(|failed| prop(failed, ":MESSAGE"))
            .and_then(Sexp::as_str)
            .map(str::to_owned);
        let response_id = metadata
            .and_then(|meta| prop(meta, ":RESPONSE-ID"))
            .and_then(Sexp::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let identity =
            metadata.and_then(|meta| prop(meta, ":REQUEST-IDENTITY")).and_then(request_identity);
        if let Some(failure) = failure {
            self.failure = Some(failure);
        }
        if let Some((provider, model)) = identity {
            self.turn_provider = Some(provider);
            self.turn_model = Some(model);
        }
        self.turn_id = response_id;

        if self.pending.is_empty() {
            if let Some(usage) = usage {
                let model = self.turn_model.take().or_else(|| self.model.clone());
                let provider = self.turn_provider.take().or_else(|| self.provider.clone());
                let turn_id = self.turn_id.take();
                let id = format!("seq-{}", seq_of(form, record.ordinal));
                let parent = self.last_id.clone();
                self.last_id = Some(id.clone());
                self.failure = None;
                out.push((
                    record.ordinal,
                    AutolithMessage {
                        id,
                        parent,
                        at: prop(form, ":TIME").and_then(cl_time),
                        role: Role::Assistant,
                        content: Vec::new(),
                        model,
                        provider,
                        usage: Some(usage),
                        stop: Some(StopReason::EndTurn),
                        turn_id,
                        cwd: self.cwd.clone(),
                        title: None,
                    },
                ));
            }
            return;
        }
        let stop = if self.failure.is_some() {
            StopReason::Error
        } else {
            self.failure = None;
            StopReason::EndTurn
        };
        self.flush_pending(out, usage, &stop);
    }

    fn flush_pending(
        &mut self,
        out: &mut Vec<(u64, AutolithMessage)>,
        usage: Option<Usage>,
        stop: &StopReason,
    ) {
        let turn_id = self.turn_id.take();
        let model = self.turn_model.take().or_else(|| self.model.clone());
        let provider = self.turn_provider.take().or_else(|| self.provider.clone());
        let items = std::mem::take(&mut self.pending);
        let last = items.len().saturating_sub(1);
        for (n, item) in items.into_iter().enumerate() {
            let ordinal = item.ordinal;
            let mut message = item.into_message(model.clone(), provider.clone());
            message.cwd.clone_from(&self.cwd);
            message.turn_id.clone_from(&turn_id);
            if n == last {
                message.usage = usage;
                message.stop = Some(stop.clone());
            }
            out.push((ordinal, message));
        }
    }

    fn turn_aborted(
        &mut self,
        record: &Record,
        form: &Sexp,
        out: &mut Vec<(u64, AutolithMessage)>,
    ) {
        let reason = prop(form, ":REASON").and_then(Sexp::symbol);
        let stop = match reason {
            Some(":APPLICATION-ERROR") => StopReason::Error,
            Some(reason)
                if reason.contains("ABORT")
                    || reason.contains("CANCEL")
                    || reason.contains("INTERRUPT") =>
            {
                StopReason::Aborted
            }
            _ => StopReason::Error,
        };
        if !self.pending.is_empty() {
            self.flush_pending(out, None, &stop);
        }
        let message = self
            .failure
            .take()
            .or_else(|| prop(form, ":MESSAGE").and_then(Sexp::as_str).map(str::to_owned))
            .or_else(|| reason.map(str::to_owned))
            .unwrap_or_else(|| "the turn was aborted".to_owned());
        let id = format!("err-{}", seq_of(form, record.ordinal));
        let parent = self.last_id.clone();
        self.last_id = Some(id.clone());
        out.push((
            record.ordinal,
            AutolithMessage {
                id,
                parent,
                at: prop(form, ":TIME").and_then(cl_time),
                role: Role::Assistant,
                content: vec![Content::Error(message)],
                model: self.model.clone(),
                provider: self.provider.clone(),
                usage: None,
                stop: Some(stop),
                turn_id: None,
                cwd: self.cwd.clone(),
                title: None,
            },
        ));
    }

    fn title(&self, record: &Record, form: &Sexp, out: &mut Vec<(u64, AutolithMessage)>) {
        let text = prop(form, ":VALUE").and_then(Sexp::as_str).unwrap_or_default();
        let source = match prop(form, ":SOURCE").and_then(Sexp::symbol) {
            Some(":NAMED" | ":USER" | ":EXPLICIT") => TitleSource::Named,
            Some(":SUMMARY") => TitleSource::Summary,
            Some(":AGENT") => TitleSource::Agent,
            _ => TitleSource::Generated,
        };
        let id = format!("{SYNTHETIC}title-{:016x}", seq_of(form, record.ordinal));
        out.push((
            record.ordinal,
            AutolithMessage {
                id,
                parent: None,
                at: prop(form, ":TIME").and_then(cl_time),
                role: Role::Other(TITLE_ROW.to_owned()),
                content: Vec::new(),
                model: None,
                provider: None,
                usage: None,
                stop: None,
                turn_id: None,
                cwd: self.cwd.clone(),
                title: Some(TitleChange::new(source, text)),
            },
        ));
    }
}

/// The text of a user `:MESSAGE`: `:CONTENT`, or the `input_text` blocks of its `:WIRE-JSON`.
fn message_content(form: &Sexp) -> Option<String> {
    if let Some(text) = prop(form, ":CONTENT").and_then(Sexp::as_str)
        && !text.is_empty()
    {
        return Some(text.to_owned());
    }
    let wire = prop(form, ":WIRE-JSON").and_then(Sexp::as_str)?;
    wire_json_text(wire, &["input_text"])
}

/// The text blocks of `kind` in a `:WIRE-JSON` payload, joined by newlines.
fn wire_json_text(wire: &str, kinds: &[&str]) -> Option<String> {
    let value = match serde_json::from_str::<Value>(wire) {
        Ok(value) => value,
        Err(err) => {
            tracing::debug!(%err, "skipping Autolith WIRE-JSON that is not JSON");
            return None;
        }
    };
    let blocks = value.get("content")?.as_array()?;
    let texts: Vec<&str> = blocks
        .iter()
        .filter(|block| {
            block
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kinds.contains(&kind))
        })
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

/// The content blocks of a `:PROVIDER-ITEM`'s `:WIRE-JSON`: reasoning content and assistant text.
fn provider_item_content(form: &Sexp) -> Vec<Content> {
    let Some(wire) = prop(form, ":WIRE-JSON").and_then(Sexp::as_str) else {
        return Vec::new();
    };
    let value = match serde_json::from_str::<Value>(wire) {
        Ok(value) => value,
        Err(err) => {
            tracing::debug!(%err, "skipping Autolith provider WIRE-JSON that is not JSON");
            return Vec::new();
        }
    };
    match value.get("type").and_then(Value::as_str) {
        Some("reasoning_content") => value
            .get("content")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(|text| vec![Content::Reasoning(text.to_owned())])
            .unwrap_or_default(),
        Some("message") => value
            .get("content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|block| {
                        block.get("type").and_then(Value::as_str) == Some("output_text")
                    })
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .filter(|text| !text.is_empty())
                    .map(|text| Content::Text(text.to_owned()))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The token usage of a `:PROVIDER` record's `:USAGE` alist.
fn parse_usage(usage: &Sexp) -> Option<Usage> {
    let entries = usage.as_list()?;
    let get = |key: &str| -> Option<i64> {
        entries.iter().find_map(|entry| {
            let pair = entry.as_list()?;
            let name = pair.first()?.key_text()?;
            (name == key).then(|| pair.get(1).and_then(Sexp::as_int)).flatten()
        })
    };
    let nested = |outer: &str, inner: &str| -> Option<i64> {
        entries.iter().find_map(|entry| {
            let pair = entry.as_list()?;
            let name = pair.first()?.key_text()?;
            if name != outer {
                return None;
            }
            let inner_entries = pair.get(1)?.as_list()?;
            inner_entries.iter().find_map(|entry| {
                let pair = entry.as_list()?;
                let name = pair.first()?.key_text()?;
                (name == inner).then(|| pair.get(1).and_then(Sexp::as_int)).flatten()
            })
        })
    };
    let input_tokens = get("input_tokens");
    let cached =
        get("cached_input_tokens").or_else(|| nested("prompt_tokens_details", "cached_tokens"));
    let output = get("output_tokens").or_else(|| get("completion_tokens"));
    let reasoning = nested("completion_tokens_details", "reasoning_tokens");
    if input_tokens.is_none() && cached.is_none() && output.is_none() && reasoning.is_none() {
        return None;
    }
    let count = |value: i64| u64::try_from(value).ok();
    let input = input_tokens.and_then(|tokens| {
        count(tokens.saturating_sub(cached.unwrap_or(0)))
    });
    Some(Usage {
        input,
        output: output.and_then(count),
        cache_read: cached.and_then(count),
        cache_write: None,
        reasoning: reasoning.and_then(count),
    })
}

/// The provider and model of a `:PROVIDER` record's `:REQUEST-IDENTITY`, such as
/// `(:REFUSELESS "deepseek-v4.1-flash-1214")`.
fn request_identity(identity: &Sexp) -> Option<(String, String)> {
    let list = identity.as_list()?;
    let provider = list.first()?.symbol()?.trim_start_matches(':').to_ascii_lowercase();
    let model = list.get(1)?.as_str()?.to_owned();
    (!provider.is_empty() && !model.is_empty()).then_some((provider, model))
}

/// A Common Lisp universal time as a UTC timestamp.
fn cl_time(value: &Sexp) -> Option<Timestamp> {
    let seconds = value.as_int()?.checked_sub(CL_UNIX_EPOCH)?;
    Timestamp::from_second(seconds).ok()
}

/// A record's `:SEQ`, else its ordinal.
fn seq_of(form: &Sexp, ordinal: u64) -> i64 {
    prop(form, ":SEQ")
        .and_then(Sexp::as_int)
        .unwrap_or_else(|| i64::try_from(ordinal).unwrap_or(i64::MAX))
}

/// `key`'s value in a plist or record list `form`.
fn prop<'a>(form: &'a Sexp, key: &str) -> Option<&'a Sexp> {
    let items = form.as_list()?;
    items.iter().enumerate().find_map(|(i, item)| {
        (item.symbol() == Some(key)).then(|| items.get(i + 1)).flatten()
    })
}

/// A Common Lisp datum read from a conversation record.
#[derive(Debug, Clone, PartialEq)]
enum Sexp {
    Nil,
    T,
    Int(i64),
    Str(String),
    Char(char),
    /// A symbol or keyword, as written, with the colon of a keyword kept.
    Symbol(String),
    List(Vec<Self>),
    /// A dotted list, with the elements before the dot in the vector and the tail after it.
    Dotted(Vec<Self>, Box<Self>),
    Vector(Vec<Self>),
}

impl Sexp {
    fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }

    fn symbol(&self) -> Option<&str> {
        match self {
            Self::Symbol(symbol) => Some(symbol),
            _ => None,
        }
    }

    fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }

    /// The text of a string or symbol, for the keys of an alist.
    fn key_text(&self) -> Option<&str> {
        match self {
            Self::Str(text) | Self::Symbol(text) => Some(text),
            _ => None,
        }
    }
}

/// A top-level record's datum and its source text.
#[derive(Debug)]
struct ParsedRecord {
    form: Sexp,
    raw: String,
}

/// Errors for a malformed record; the caller skips the record and logs it.
#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error("unexpected end of input")]
    End,
    #[error("unexpected character {0:?}")]
    Unexpected(char),
    #[error("unterminated string")]
    UnterminatedString,
    #[error("unterminated list")]
    UnterminatedList,
    #[error("unknown label #{0}")]
    UnknownLabel(u32),
}

/// Parse every complete top-level S-expression of `text`, skipping malformed records.
fn parse_forms(text: &str) -> Vec<ParsedRecord> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < text.len() {
        let mut skipper = Scanner::new(text, pos);
        skipper.skip_ws();
        pos = skipper.pos;
        if pos >= text.len() {
            break;
        }
        let start = pos;
        let mut scanner = Scanner::new(text, start);
        match scanner.read_form() {
            Ok(form) => {
                let end = scanner.pos;
                out.push(ParsedRecord {
                    form,
                    raw: text[start..end].to_owned(),
                });
                pos = end;
            }
            Err(err) => {
                tracing::debug!(%err, "skipping a malformed Autolith record");
                pos = recover(text, start);
            }
        }
    }
    out
}

/// The start of the next line whose first character is `(`, or the end of `text`.
fn recover(text: &str, from: usize) -> usize {
    let mut at = from;
    while let Some(offset) = text[at..].find('\n') {
        let next = at + offset + 1;
        if text[next..].starts_with('(') {
            return next;
        }
        at = next;
    }
    text.len()
}

/// A reader over one top-level Common Lisp datum.
struct Scanner<'a> {
    text: &'a str,
    pos: usize,
    labels: HashMap<u32, Sexp>,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str, pos: usize) -> Self {
        Self {
            text,
            pos,
            labels: HashMap::new(),
        }
    }

    fn peek(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    /// Skip whitespace, `;` line comments and `#| ... |#` block comments.
    fn skip_ws(&mut self) {
        loop {
            while self.peek().is_some_and(char::is_whitespace) {
                self.bump();
            }
            if self.peek() == Some(';') {
                while let Some(ch) = self.bump() {
                    if ch == '\n' {
                        break;
                    }
                }
                continue;
            }
            if self.text[self.pos..].starts_with("#|") {
                self.bump();
                self.bump();
                let mut depth = 1usize;
                while depth > 0 {
                    if self.text[self.pos..].starts_with("#|") {
                        self.bump();
                        self.bump();
                        depth += 1;
                    } else if self.text[self.pos..].starts_with("|#") {
                        self.bump();
                        self.bump();
                        depth -= 1;
                    } else if self.bump().is_none() {
                        break;
                    }
                }
                continue;
            }
            break;
        }
    }

    fn read_form(&mut self) -> Result<Sexp, ReadError> {
        self.skip_ws();
        let Some(ch) = self.peek() else {
            return Err(ReadError::End);
        };
        match ch {
            '(' => {
                self.bump();
                self.read_list()
            }
            ')' => Err(ReadError::Unexpected(')')),
            '"' => self.read_string(),
            '\'' => {
                self.bump();
                let form = self.read_form()?;
                Ok(Sexp::List(vec![Sexp::Symbol("QUOTE".to_owned()), form]))
            }
            '#' => {
                self.bump();
                self.read_dispatch()
            }
            _ => self.read_atom(),
        }
    }

    fn read_list(&mut self) -> Result<Sexp, ReadError> {
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            let Some(ch) = self.peek() else {
                return Err(ReadError::UnterminatedList);
            };
            match ch {
                ')' => {
                    self.bump();
                    return Ok(Sexp::List(items));
                }
                '.' if self.dot_token() => {
                    self.bump();
                    let tail = self.read_form()?;
                    self.skip_ws();
                    if self.peek() == Some(')') {
                        self.bump();
                        return Ok(Sexp::Dotted(items, Box::new(tail)));
                    }
                    return Err(ReadError::Unexpected(self.peek().unwrap_or(' ')));
                }
                _ => items.push(self.read_form()?),
            }
        }
    }

    /// Whether the next token is the dot of a dotted pair.
    fn dot_token(&self) -> bool {
        let mut chars = self.text[self.pos..].chars();
        if chars.next() != Some('.') {
            return false;
        }
        chars.next().is_none_or(|ch| {
            ch.is_whitespace() || matches!(ch, '(' | ')' | ';' | '\'')
        })
    }

    fn read_string(&mut self) -> Result<Sexp, ReadError> {
        self.bump();
        let mut out = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(ReadError::UnterminatedString);
            };
            match ch {
                '"' => return Ok(Sexp::Str(out)),
                '\\' => {
                    let Some(escaped) = self.bump() else {
                        return Err(ReadError::UnterminatedString);
                    };
                    match escaped {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        other => out.push(other),
                    }
                }
                ch => out.push(ch),
            }
        }
    }

    fn read_atom(&mut self) -> Result<Sexp, ReadError> {
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() || matches!(ch, '(' | ')' | '"' | ';' | '\'') {
                break;
            }
            self.bump();
        }
        if start == self.pos {
            return Err(ReadError::Unexpected(self.peek().unwrap_or(' ')));
        }
        let token = &self.text[start..self.pos];
        Ok(match token {
            "NIL" => Sexp::Nil,
            "T" => Sexp::T,
            _ => match token.parse::<i64>() {
                Ok(value) => Sexp::Int(value),
                Err(_) => Sexp::Symbol(token.to_owned()),
            },
        })
    }

    fn read_dispatch(&mut self) -> Result<Sexp, ReadError> {
        match self.peek() {
            Some('A' | 'a') => {
                self.bump();
                self.read_array()
            }
            Some('(') => {
                self.bump();
                match self.read_list()? {
                    Sexp::List(items) => Ok(Sexp::Vector(items)),
                    _ => Err(ReadError::Unexpected('(')),
                }
            }
            Some('\\') => {
                self.bump();
                self.read_char_literal()
            }
            Some(ch) if ch.is_ascii_digit() => self.read_label(),
            Some(ch) => Err(ReadError::Unexpected(ch)),
            None => Err(ReadError::End),
        }
    }

    /// `#A((N) BASE-CHAR . "...")`, read as its string contents.
    fn read_array(&mut self) -> Result<Sexp, ReadError> {
        match self.read_form()? {
            Sexp::Dotted(_, tail) => match *tail {
                Sexp::Str(text) => Ok(Sexp::Str(text)),
                Sexp::Nil => Ok(Sexp::Str(String::new())),
                _ => Err(ReadError::Unexpected('A')),
            },
            Sexp::Str(text) => Ok(Sexp::Str(text)),
            Sexp::Nil => Ok(Sexp::Str(String::new())),
            _ => Err(ReadError::Unexpected('A')),
        }
    }

    fn read_char_literal(&mut self) -> Result<Sexp, ReadError> {
        let Some(first) = self.peek() else {
            return Err(ReadError::End);
        };
        // A single character is the name itself; a longer alphabetic token is a character name.
        if !first.is_alphabetic() {
            self.bump();
            return Ok(Sexp::Char(first));
        }
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() || matches!(ch, '(' | ')' | '"' | ';' | '\'') {
                break;
            }
            self.bump();
        }
        let name = &self.text[start..self.pos];
        if name.chars().count() == 1 {
            return Ok(Sexp::Char(first));
        }
        let ch = match name.to_ascii_lowercase().as_str() {
            "space" => ' ',
            "newline" | "linefeed" => '\n',
            "tab" => '\t',
            "return" => '\r',
            "page" => '\u{c}',
            "backspace" => '\u{8}',
            "rubout" => '\u{7f}',
            "null" => '\0',
            _ => first,
        };
        Ok(Sexp::Char(ch))
    }

    fn read_label(&mut self) -> Result<Sexp, ReadError> {
        let start = self.pos;
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            self.bump();
        }
        let label: u32 = self.text[start..self.pos]
            .parse()
            .map_err(|_| ReadError::Unexpected('#'))?;
        match self.peek() {
            Some('=') => {
                self.bump();
                let form = self.read_form()?;
                self.labels.insert(label, form.clone());
                Ok(form)
            }
            Some('#') => {
                self.bump();
                self.labels
                    .get(&label)
                    .cloned()
                    .ok_or(ReadError::UnknownLabel(label))
            }
            Some(ch) => Err(ReadError::Unexpected(ch)),
            None => Err(ReadError::End),
        }
    }
}

#[cfg(test)]
mod tests;
