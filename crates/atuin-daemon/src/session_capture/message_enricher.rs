use std::collections::{BTreeMap, HashMap};

use atuin_client::ai_session::{
    HarnessKind, HarnessSession, Message, NativeSessionId, Session, SourceId,
};
use atuin_common::harnesstools::continuation;
pub(super) use atuin_common::harnesstools::session::synthetic::SYNTHETIC;
use atuin_common::harnesstools::session::synthetic::{self, content_hash};
use atuin_common::harnesstools::session::{
    AnyMessage, Content, Message as HarnessMessage, ParentKind, SessionId, TitleChange, TitleSource,
};
use atuin_domain::record::RecordId;
use jiff::Timestamp;

/// Builds the canonical [`Message`] rows for one harness's lines, carrying the per-session
/// bookkeeping (title, timestamps, parent, synthetic id ordinals) that a single line cannot
/// resolve on its own. The live capture loop and the backfill importer both drive it, so a line
/// re-read later resolves to the same row (see [`MessageEnricher::capture`]).
///
/// Rows carry usage exactly as the harness reported it; counting each model call once is the
/// sidecar's job, since only it sees every session a call was copied into.
pub struct MessageEnricher {
    harness: HarnessKind,
    sessions: HashMap<String, SessionState>,
    /// Whether capture keeps the patches of calls (`threads.capture_tools`).
    patches: bool,
}

impl MessageEnricher {
    pub fn new(harness: HarnessKind) -> Self {
        Self {
            harness,
            sessions: HashMap::new(),
            patches: true,
        }
    }

    /// With `patches` false (capture keeps no patches), a line holding nothing but a call's patch
    /// (Codex records one per applied patch) makes no row, rather than an empty one. Left out
    /// here, not when appended: a Codex row is chained to the row before it, which must exist.
    #[must_use]
    pub fn keeping_patches(mut self, patches: bool) -> Self {
        self.patches = patches;
        self
    }

    pub fn handle(&self, session: &SessionId) -> HarnessSession {
        HarnessSession {
            harness: self.harness,
            session: NativeSessionId::from(session.to_string()),
        }
    }

    /// Forget a session's bookkeeping: its transcript is about to be read from the beginning.
    pub fn restart(&mut self, session: &SessionId) {
        self.sessions.remove(session.as_ref());
    }

    /// Set a session up for a transcript about to be read from its start. Every line replays, so
    /// nothing of an earlier read carries over but the parent the session's stored `row` names,
    /// which counts as one the harness named: a continuation's marker the lines carry can't
    /// replace it. A restored fork written without its link (pi's) holds no parent of its own,
    /// but its first prompt opens with the marker of the continuation it was forked from; the
    /// parent sync stored for it is the fork's. A parent the lines name still replaces the stored
    /// one, and with none stored a marker links the session as it did.
    pub fn begin(&mut self, session: &SessionId, row: Option<&Session>) {
        let parent = row.and_then(|r| r.parent.clone());
        self.sessions.insert(session.to_string(), SessionState {
            native_parent: parent.is_some(),
            parent,
            parent_kind: row.and_then(|r| r.parent_kind),
            ..SessionState::default()
        });
    }

    /// Warm a session's bookkeeping from what the sidecar holds, for a transcript about to be
    /// read from past its start: its row (parent, and the title when no title change is
    /// stored), every title change its lines made (replayed, so each source's title is known
    /// and a later clear falls back to the next), its newest stored message (the timestamp an
    /// untimed line takes) and the source ids of its stored content-addressed rows (so
    /// identical id-less lines keep counting where the earlier read left off).
    pub fn resume(
        &mut self,
        session: &SessionId,
        row: Option<&Session>,
        titles: &[TitleChange],
        last: Option<&Message>,
        synthetic: &[SourceId],
    ) {
        let mut occurrences = HashMap::new();
        for id in synthetic {
            // The last ordinal there is can't be counted past: no read made it, so it is malformed.
            if let Some((hash, ordinal)) = parse_synthetic(id)
                && let Some(after) = ordinal.checked_add(1)
            {
                let next = occurrences.entry(hash).or_insert(0);
                *next = (*next).max(after);
            }
        }
        let mut replayed = BTreeMap::new();
        for change in titles {
            apply(&mut replayed, change.clone());
        }
        if titles.is_empty()
            && let Some((source, title)) =
                row.and_then(|r| Some((r.title_source?, r.title.clone()?)))
        {
            replayed.insert(source, title);
        }
        self.sessions.insert(session.to_string(), SessionState {
            titles: replayed,
            last_ts: last.map(|m| m.timestamp),
            parent: row.and_then(|r| r.parent.clone()),
            parent_kind: row.and_then(|r| r.parent_kind),
            // What an earlier read settled on: a marker naming another parent was passed over
            // for it, and one naming the same changes nothing.
            native_parent: row.is_some_and(|r| r.parent.is_some()),
            occurrences,
            untimed: Vec::new(),
            previous: None,
        });
    }

    /// Observe a line and return the rows now ready: none for a bookkeeping line or for a title
    /// its source already has (see [`Message::is_bare_title`]), and none yet for a row with no
    /// timestamp to take (see [`SessionState::untimed`]), which comes out with the next
    /// timestamped line.
    pub fn capture(&mut self, session: &SessionId, m: &AnyMessage) -> Vec<Message> {
        let handle = self.handle(session);
        let state = self.sessions.entry(session.to_string()).or_default();
        if let Some(ts) = m.timestamp() {
            state.last_ts = Some(ts);
        }
        let repeats_title = m.title().is_some_and(|change| state.has_title(&change));
        if let Some(change) = m.title() {
            apply(&mut state.titles, change);
        }
        if let Some(follows) = m.follows() {
            let follows = SourceId::from(String::from(follows));
            state.previous = match parse_synthetic(&follows) {
                // A line keyed on its content: the reader cannot know which of identical lines it
                // is, and names the first; the newest row of that content captured is the one
                // (none: the line made no row, and there is nothing to follow).
                Some((hash, _)) => state
                    .occurrences
                    .get(&hash)
                    .and_then(|n| n.checked_sub(1))
                    .map(|n| synthetic_id(hash, n)),
                None => Some(follows),
            };
        }
        if let Some(parent) = m.parent_session().filter(|p| p != session) {
            state.parent = Some(HarnessSession {
                harness: handle.harness,
                session: NativeSessionId::from(parent.to_string()),
            });
            state.parent_kind = m.parent_kind();
            state.native_parent = true;
        }
        // A session continued from another (`atuin threads resume --in`), maybe another harness's:
        // its first line, which the harness wrote itself, names it. Unless the harness names a
        // parent itself: a fork of a continuation (Claude Code `--fork-session`, Codex and
        // opencode forks, Pi `/fork`) copies the marker with the rest, but forks the
        // continuation, not the session the marker names. An opencode fork's marker
        // (`atuin threads resume --fork`) stands for the link opencode can't write: it names the parent
        // as a harness would, and a marker copied in after it doesn't replace it.
        if !state.native_parent
            && let Some((harness, parent, kind)) = continuation::linked_from_message(m)
        {
            let parent = HarnessSession {
                harness: HarnessKind::from(&harness),
                session: NativeSessionId::from(parent),
            };
            if parent != handle {
                state.parent = Some(parent);
                state.parent_kind = Some(kind);
                state.native_parent = kind == ParentKind::Fork;
            }
        }

        // The line of a dropped row still took its ordinal in `build`. Older builds stored a row
        // for every repeat, so the kept lines keep the ids those builds gave them, and a read of a
        // whole transcript still finds its rows stored.
        let row = build(handle, session, m, state, self.patches)
            .filter(|row| !(repeats_title && row.is_bare_title()));
        let Some(ts) = state.last_ts else {
            state.untimed.extend(row);
            return Vec::new();
        };
        let mut ready = std::mem::take(&mut state.untimed);
        for untimed in &mut ready {
            untimed.timestamp = ts;
        }
        ready.extend(row);
        ready
    }

    /// Whether rows of `session` are waiting for a timestamp (see [`Self::finish`]).
    pub fn has_untimed(&self, session: &SessionId) -> bool {
        self.sessions.get(session.as_ref()).is_some_and(|state| !state.untimed.is_empty())
    }

    /// The transcript has ended, or gone quiet: rows still waiting for a timestamp take capture
    /// time, as a session with no timestamped line at all has nothing better.
    pub fn finish(&mut self, session: &SessionId) -> Vec<Message> {
        let Some(state) = self.sessions.get_mut(session.as_ref()) else {
            return Vec::new();
        };
        let now = Timestamp::now();
        let mut rows = std::mem::take(&mut state.untimed);
        for row in &mut rows {
            row.timestamp = now;
        }
        rows
    }

    /// The identity of the first occurrence of a line. Harnesses that carry a native message id
    /// use it directly; otherwise the line is content-addressed over every field a row takes
    /// from it, so re-capturing it (daemon restart, transcript re-read) resolves to the same id
    /// instead of minting a fresh one. Later lines identical to it in every field are told apart
    /// by their ordinal, which only [`Self::capture`] tracks.
    #[cfg(test)]
    pub fn source_id(session: &SessionId, m: &AnyMessage) -> SourceId {
        match m.id() {
            Some(id) => SourceId::from(String::from(id)),
            None => synthetic_id(content_hash(session, m), 0),
        }
    }
}

/// `None` for a line that carries nothing worth a row: harness bookkeeping (Claude Code mode
/// switches, Codex `item_completed` twins) with no content, usage, stop reason, title or session
/// context (cwd, branch, model). Session context is kept because the session row is projected
/// from rows alone (Codex `session_meta`, the Pi header). A line with its own id is a node of the
/// transcript tree and keeps an empty row (Claude Code attachments), so no kept line's parent
/// link dangles.
///
/// A row with no timestamp of its own takes the session's last one; with none yet, the epoch
/// stands in until [`MessageEnricher::capture`] knows better.
fn build(
    handle: HarnessSession,
    session: &SessionId,
    m: &AnyMessage,
    state: &mut SessionState,
    patches: bool,
) -> Option<Message> {
    let content = m.content();
    if !patches && !content.is_empty() && content.iter().all(|c| matches!(c, Content::Patch(_))) {
        return None;
    }
    let usage = m.usage();
    let stop_reason = m.stop_reason();
    let model = m.model();
    let provider = m.provider();
    let cwd = m.cwd();
    let git_branch = m.git_branch();
    if m.id().is_none()
        && content.is_empty()
        && usage.is_none()
        && stop_reason.is_none()
        && model.is_none()
        && cwd.is_none()
        && git_branch.is_none()
        && m.title().is_none()
    {
        return None;
    }

    let source_id = match m.id() {
        Some(id) => SourceId::from(String::from(id)),
        None => {
            let hash = content_hash(session, m);
            let ordinal = state.occurrences.entry(hash).or_insert(0);
            let id = synthetic_id(hash, *ordinal);
            *ordinal = ordinal.saturating_add(1);
            id
        }
    };
    // Codex and Grok Build lines name no parent: each row follows the row captured before it, so
    // the rows of two hosts continuing one transcript part where they did (see
    // `AiSessionDatabase::analyse`). An applied Codex patch row or a Grok title-change row hangs
    // beside the chain rather than on it, so the conversational rows around it link the same
    // regardless of when it arrived.
    let patch_only = !content.is_empty() && content.iter().all(|c| matches!(c, Content::Patch(_)));
    // A pushed message names its own parent, whatever the harness's transcripts do.
    let pushed = matches!(m, AnyMessage::Pushed(_));
    let chained = !pushed && handle.harness.chains_rows();
    let beside_chain = !pushed
        && ((handle.harness == HarnessKind::Codex && patch_only)
            || (handle.harness == HarnessKind::Grok && m.parent_id().is_some()));
    let parent_source_id = if beside_chain {
        m.parent_id().map(|id| SourceId::from(String::from(id))).or_else(|| state.previous.clone())
    } else if chained {
        state.previous.replace(source_id.clone())
    } else {
        m.parent_id().map(|id| SourceId::from(String::from(id)))
    };
    Some(
        Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(handle)
            .source_id(source_id)
            .parent(state.parent.clone())
            .parent_kind(state.parent_kind)
            .parent_source_id(parent_source_id)
            .turn_id(m.turn_id())
            .timestamp(state.last_ts.unwrap_or(Timestamp::UNIX_EPOCH))
            .role(m.role())
            .content(content)
            .model(model)
            .provider(provider)
            .usage(usage)
            .stop_reason(stop_reason)
            .cwd(cwd)
            .git_branch(git_branch)
            .session_title(state.title().map(|(_, text)| text.to_owned()))
            .session_title_source(state.title().map(|(source, _)| source))
            .title_change(m.title())
            .build(),
    )
}

/// A title set or cleared, applied to the newest title of each source.
fn apply(titles: &mut BTreeMap<TitleSource, String>, change: TitleChange) {
    match change.text {
        Some(text) => titles.insert(change.source, text),
        None => titles.remove(&change.source),
    };
}

/// A content-addressed source id (see [`synthetic::synthetic_id`]).
fn synthetic_id(hash: u64, ordinal: u32) -> SourceId {
    SourceId::from(synthetic::synthetic_id(hash, ordinal))
}

fn parse_synthetic(id: &SourceId) -> Option<(u64, u32)> {
    synthetic::parse_synthetic(id.as_ref())
}

/// What the capture pipeline carries from one line to the next, per native session id.
///
/// Warm for any session whose lines have all streamed past this run. A session resumed past its
/// start (the engine's checkpoints) is warmed from the sidecar first, via
/// [`MessageEnricher::resume`], or titles and synthetic ids would silently break after a restart;
/// one read from its start keeps only its stored parent ([`MessageEnricher::begin`]).
#[derive(Default)]
struct SessionState {
    /// The newest title from each source. The highest-ranked is stamped onto each captured
    /// message so session-level metadata rides the synced records (see `Message::session_title`).
    titles: BTreeMap<TitleSource, String>,
    /// Timestamp of the last line that had one. Lines without (Claude Code `ai-title` and
    /// friends) take it, so a replayed session is not stamped with capture time.
    last_ts: Option<Timestamp>,
    /// Session this one was spawned from, when it has one (subagents, forks), or continues
    /// (maybe another harness's).
    parent: Option<HarnessSession>,
    /// How this session relates to [`Self::parent`], when the line naming it said: always
    /// [`ParentKind::Continuation`] for a continuation's marker.
    parent_kind: Option<ParentKind>,
    /// Whether [`Self::parent`] is one the harness named (a fork's, a subagent's), which a
    /// continuation's marker never replaces.
    native_parent: bool,
    /// How many rows each content hash has produced, so identical id-less lines (the same
    /// prompt twice in one millisecond) get distinct, re-read-stable ids.
    occurrences: HashMap<u64, u32>,
    /// Rows from before the first timestamped line, waiting to take its timestamp: the session
    /// started no earlier, and capture time would make an old session look new.
    untimed: Vec<Message>,
    /// The source id of the row captured last, which a Codex row names as its parent; what the
    /// reader says a line [follows](HarnessMessage::follows) where capture has seen no row yet
    /// (a read resumed past its checkpoint, a reverted thread's rollout).
    previous: Option<SourceId>,
}

impl SessionState {
    /// The title the session shows: the newest from its highest-ranked source.
    fn title(&self) -> Option<(TitleSource, &str)> {
        self.titles.iter().next_back().map(|(source, text)| (*source, text.as_str()))
    }

    /// Whether `change` sets the title its source already has, or clears one it has none of.
    fn has_title(&self, change: &TitleChange) -> bool {
        self.titles.get(&change.source) == change.text.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use atuin_common::harnesstools::ccode::session::CcodeMessage;
    use atuin_common::harnesstools::codex::session::CodexMessage;
    use atuin_common::harnesstools::pi::session::PiMessage;
    use atuin_common::harnesstools::session::Role;
    use rstest::rstest;

    use super::*;

    fn ccode(raw: &serde_json::Value) -> AnyMessage {
        AnyMessage::Ccode(serde_json::from_str::<CcodeMessage>(&raw.to_string()).unwrap())
    }

    fn codex(raw: &serde_json::Value) -> AnyMessage {
        AnyMessage::Codex(serde_json::from_str::<CodexMessage>(&raw.to_string()).unwrap())
    }

    fn session() -> SessionId {
        SessionId::from("s1".to_owned())
    }

    /// Every row a whole transcript of `lines` produces.
    fn rows(n: &mut MessageEnricher, session: &SessionId, lines: &[AnyMessage]) -> Vec<Message> {
        let mut out: Vec<Message> = lines.iter().flat_map(|m| n.capture(session, m)).collect();
        out.extend(n.finish(session));
        out
    }

    /// Pushed messages keep the parents they name, under a harness whose transcripts capture
    /// chains instead: two answers to one prompt are siblings, not one after the other.
    #[rstest]
    fn pushed_messages_keep_their_parents(
        #[values(HarnessKind::Codex, HarnessKind::Grok, HarnessKind::Amp)] harness: HarnessKind,
    ) {
        let line = |id: &str, parent: Option<&str>| {
            AnyMessage::Pushed(
                serde_json::from_value(serde_json::json!({
                    "v": 1, "id": id, "parent": parent, "role": "user",
                    "time": "2026-11-03T10:00:00Z", "content": [{"type": "text", "text": id}]
                }))
                .unwrap(),
            )
        };
        let lines = [line("m1", None), line("m2", Some("m1")), line("m3", Some("m1"))];
        let parents: Vec<_> = rows(&mut MessageEnricher::new(harness), &session(), &lines)
            .into_iter()
            .map(|m| m.parent_source_id.map(String::from))
            .collect();
        assert_eq!(parents, [None, Some("m1".to_owned()), Some("m1".to_owned())]);
    }

    /// The row a one-line transcript produces.
    fn one(harness: HarnessKind, m: &AnyMessage) -> Option<Message> {
        rows(&mut MessageEnricher::new(harness), &session(), std::slice::from_ref(m)).pop()
    }

    fn scripted_message_with_id(id: &str) -> AnyMessage {
        let raw = serde_json::json!({
            "type": "message",
            "id": id,
            "message": {"role": "user", "content": "hi"},
        })
        .to_string();
        AnyMessage::from(serde_json::from_str::<PiMessage>(&raw).unwrap())
    }

    fn scripted_message_without_id() -> AnyMessage {
        let raw = serde_json::json!({
            "type": "message",
            "message": {"role": "user", "content": "hi"},
        })
        .to_string();
        AnyMessage::from(serde_json::from_str::<PiMessage>(&raw).unwrap())
    }

    #[rstest]
    fn source_id_prefers_native_message_id() {
        let m = scripted_message_with_id("msg-1");
        assert_eq!(String::from(MessageEnricher::source_id(&session(), &m)), "msg-1".to_string());
    }

    #[rstest]
    fn synthetic_source_id_is_stable_and_prefixed() {
        let m = scripted_message_without_id();
        let a = MessageEnricher::source_id(&session(), &m);
        let b = MessageEnricher::source_id(&session(), &m);
        assert_eq!(a, b);
        assert!(String::from(a).starts_with(SYNTHETIC));
    }

    #[rstest]
    #[case(0)]
    #[case(1)]
    #[case(u32::MAX)]
    fn synthetic_ids_parse_back(#[case] ordinal: u32) {
        let id = synthetic_id(0x00ab_cdef_0123_4567, ordinal);
        assert_eq!(parse_synthetic(&id), Some((0x00ab_cdef_0123_4567, ordinal)));
    }

    /// A row keeps the provider its line names.
    #[rstest]
    fn rows_keep_their_provider(#[values(HarnessKind::Pi, HarnessKind::Omp)] harness: HarnessKind) {
        let raw = serde_json::json!({
            "type": "message", "id": "a1", "timestamp": "2026-10-16T18:39:48.190Z",
            "message": {"role": "assistant", "content": "hi", "provider": "openai-codex",
                "model": "gpt-5.6-luna"},
        });
        let line = AnyMessage::from(serde_json::from_value::<PiMessage>(raw).unwrap());
        let msg = one(harness, &line).unwrap();
        assert_eq!(msg.provider.as_deref(), Some("openai-codex"));
    }

    #[rstest]
    fn enrich_stamps_handle_from_harness_kind() {
        let n = MessageEnricher::new(HarnessKind::Pi);
        let msg = one(HarnessKind::Pi, &scripted_message_without_id()).unwrap();
        assert_eq!(msg.session, n.handle(&session()));
        assert_eq!(msg.session.harness, HarnessKind::Pi);
    }

    #[rstest]
    fn attachment_lines_keep_an_empty_row_so_the_tree_stays_linked() {
        let m = ccode(&serde_json::json!({
            "type": "attachment", "uuid": "a1", "parentUuid": "u0", "cwd": "/x",
            "attachment": {"type": "hook_success", "stdout": "secret"},
        }));
        let msg = one(HarnessKind::ClaudeCode, &m).unwrap();
        assert_eq!(msg.source_id, SourceId::from("a1".to_owned()));
        assert_eq!(msg.parent_source_id, Some(SourceId::from("u0".to_owned())));
        assert_eq!(msg.role, Role::Other("attachment".to_owned()));
        assert!(msg.content.is_empty());
    }

    #[rstest]
    #[case(serde_json::json!({"type": "mode", "mode": "default"}))]
    #[case(serde_json::json!({"type": "last-prompt", "leafUuid": "a1"}))]
    #[case(serde_json::json!({"type": "file-history-snapshot", "messageId": "m1", "snapshot": {}}))]
    fn bookkeeping_lines_produce_no_row(#[case] raw: serde_json::Value) {
        assert!(one(HarnessKind::ClaudeCode, &ccode(&raw)).is_none());
    }

    #[rstest]
    fn title_lines_keep_a_row_stamped_with_the_given_timestamp() {
        let ts = Timestamp::from_second(1_700_000_000).unwrap();
        let m = ccode(&serde_json::json!({
            "type": "ai-title", "aiTitle": "Fix it", "timestamp": "2023-11-14T22:13:20Z",
        }));
        let msg = one(HarnessKind::ClaudeCode, &m).unwrap();
        assert_eq!(msg.timestamp, ts);
        assert_eq!(msg.session_title.as_deref(), Some("Fix it"));
        assert!(msg.content.is_empty());
    }

    /// Rows before the first timestamped line wait for it and take its timestamp, rather than
    /// capture time; rows after an untimed line take the last timestamp seen.
    #[rstest]
    fn untimed_rows_take_the_nearest_known_timestamp() {
        let at = |ts: &str| {
            ccode(&serde_json::json!({
                "type": "user", "uuid": ts, "timestamp": ts,
                "message": {"role": "user", "content": "hi"},
            }))
        };
        let title = |t: &str| ccode(&serde_json::json!({"type": "ai-title", "aiTitle": t}));
        let mut n = MessageEnricher::new(HarnessKind::ClaudeCode);
        assert!(n.capture(&session(), &title("first")).is_empty(), "waits for a timestamp");
        let flushed = n.capture(&session(), &at("2020-01-01T00:00:00Z"));
        let later = n.capture(&session(), &title("second"));
        let expected = Timestamp::from_second(1_577_836_800).unwrap();
        assert_eq!(flushed.iter().map(|m| m.timestamp).collect::<Vec<_>>(), vec![
            expected, expected
        ]);
        assert_eq!(flushed[0].session_title.as_deref(), Some("first"));
        assert_eq!(later[0].timestamp, expected);
        assert!(n.finish(&session()).is_empty());
    }

    /// A line carrying only session context (Codex `session_meta`, the Pi header) is a row by
    /// rule: the session row is projected from rows alone.
    #[rstest]
    fn session_context_lines_keep_a_row() {
        let m = codex(&serde_json::json!({
            "type": "session_meta", "payload": {"cwd": "/work/atuin"},
        }));
        let msg = one(HarnessKind::Codex, &m).unwrap();
        assert_eq!(msg.cwd.as_deref(), Some(std::path::Path::new("/work/atuin")));
        assert!(msg.content.is_empty());
    }

    /// The session row is a projection of rows: for every fixture, folding the captured rows the
    /// way the sessions upsert does yields what the (since deleted) per-file `meta()` read
    /// returned. Values are what `meta()` produced on these redacted fixtures before deletion.
    ///
    /// Known difference: `meta()` never set a model for Claude Code (rows carry it from each
    /// assistant line), and Pi's model came from the header's `modelId` where rows carry the
    /// assistant line's `message.model`; on these fixtures both redact to the same string.
    #[rstest]
    #[case::ccode1(
        include_str!("../../../atuin-common/tests/fixtures/ccode/session1.jsonl"),
        HarnessKind::ClaudeCode, "fe23275d-ec6d-fbd0-dff0-69a857f5a8a4",
        Some("<path>"), Some("<redacted>"), Some("<redacted>"), Some("<redacted>")
    )]
    #[case::ccode2(
        include_str!("../../../atuin-common/tests/fixtures/ccode/session2.jsonl"),
        HarnessKind::ClaudeCode, "b6edc00c-95da-8ccc-5d2f-a8202b668926",
        Some("<path>"), Some("<redacted>"), Some("<redacted>"), Some("<redacted>")
    )]
    #[case::ccode3(
        include_str!("../../../atuin-common/tests/fixtures/ccode/session3.jsonl"),
        HarnessKind::ClaudeCode, "ad2b77ac-8b01-ecc3-a4fb-608c770200bf",
        Some("<path>"), Some("<redacted>"), Some("<redacted>"), Some("<redacted>")
    )]
    #[case::codex1(
        include_str!("../../../atuin-common/tests/fixtures/codex/session1.jsonl"),
        HarnessKind::Codex, "fbf768ea-a58c-ab8f-a29f-6a640df5ba7b",
        Some("<path>"), None, Some("<redacted>"), None
    )]
    #[case::pi1(
        include_str!("../../../atuin-common/tests/fixtures/pi/session1.jsonl"),
        HarnessKind::Pi, "372bddb6-5d16-1553-fe79-3ffc84a47b20",
        Some("<path>"), None, Some("<redacted>"), None
    )]
    #[case::pi2(
        include_str!("../../../atuin-common/tests/fixtures/pi/session2.jsonl"),
        HarnessKind::Pi, "7b496138-2a3f-3cb1-279a-4cdb9915fa98",
        Some("<path>"), None, Some("<redacted>"), None
    )]
    fn rows_project_the_session_that_meta_used_to_read(
        #[case] jsonl: &str,
        #[case] harness: HarnessKind,
        #[case] session_id: &str,
        #[case] cwd: Option<&str>,
        #[case] git_branch: Option<&str>,
        #[case] model: Option<&str>,
        #[case] title: Option<&str>,
    ) {
        let sid = SessionId::from(session_id.to_owned());
        let lines: Vec<AnyMessage> = jsonl
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| match harness {
                HarnessKind::ClaudeCode => ccode(&serde_json::from_str(l).unwrap()),
                HarnessKind::Codex => codex(&serde_json::from_str(l).unwrap()),
                HarnessKind::Pi => AnyMessage::from(serde_json::from_str::<PiMessage>(l).unwrap()),
                _ => unreachable!(),
            })
            .collect();
        let rows = rows(&mut MessageEnricher::new(harness), &sid, &lines);
        assert!(!rows.is_empty());

        // Latest non-null wins, as the sessions upsert's COALESCE(excluded.x, sessions.x) does.
        let last = |pick: fn(&Message) -> Option<String>| rows.iter().rev().find_map(pick);
        assert_eq!(
            last(|m| m.cwd.as_ref().map(|p| p.to_string_lossy().into_owned())).as_deref(),
            cwd
        );
        assert_eq!(last(|m| m.git_branch.clone()).as_deref(), git_branch);
        assert_eq!(last(|m| m.model.clone()).as_deref(), model);
        assert_eq!(last(|m| m.session_title.clone()).as_deref(), title);
        assert!(rows.iter().all(|m| m.parent.is_none()), "no fixture is a fork or subagent");
    }

    /// The title every row carries after each line: Claude Code re-appends its generated title
    /// as a session goes on, which must not replace a name the user set or the agent's name.
    #[rstest]
    #[case::a_generated_title_shows_until_renamed(
        &[("ai-title", "aiTitle", "Draft"), ("custom-title", "customTitle", "Mine"), ("ai-title", "aiTitle", "Draft 2")],
        &["Draft", "Mine", "Mine"],
    )]
    #[case::an_agent_name_outranks_a_custom_title(
        &[("custom-title", "customTitle", "Mine"), ("agent-name", "agentName", "reviewer"), ("custom-title", "customTitle", "Mine 2")],
        &["Mine", "reviewer", "reviewer"],
    )]
    #[case::a_legacy_summary_never_replaces_a_generated_title(
        &[("ai-title", "aiTitle", "Draft"), ("summary", "summary", "Old summary")],
        &["Draft", "Draft"],
    )]
    fn titles_are_ranked_by_source(
        #[case] lines: &[(&str, &str, &str)],
        #[case] expected: &[&str],
    ) {
        let mut n = MessageEnricher::new(HarnessKind::ClaudeCode);
        let opener = ccode(&serde_json::json!({
            "type": "user", "uuid": "u0", "timestamp": "2026-09-18T10:00:00Z",
            "message": {"role": "user", "content": "hi"},
        }));
        assert_eq!(n.capture(&session(), &opener).len(), 1);
        let shown: Vec<String> = lines
            .iter()
            .map(|(kind, field, text)| {
                let line = ccode(&serde_json::json!({"type": kind, (*field): text}));
                n.capture(&session(), &line).pop().unwrap().session_title.unwrap()
            })
            .collect();
        assert_eq!(shown, expected);
    }

    /// Clearing the title a source gave lets a lower-ranked one show again, or none.
    #[rstest]
    fn a_cleared_name_falls_back_to_the_generated_title() {
        let mut n = MessageEnricher::new(HarnessKind::Pi);
        let named = |name: &str| {
            let raw = serde_json::json!({
                "type": "session_info", "id": format!("i-{name}"), "name": name,
                "timestamp": "2026-09-18T10:00:00Z",
            });
            AnyMessage::Pi(serde_json::from_value::<PiMessage>(raw).unwrap())
        };
        let shown = |n: &mut MessageEnricher, m: &AnyMessage| {
            n.capture(&session(), m).pop().and_then(|row| row.session_title)
        };
        assert_eq!(shown(&mut n, &named("Mine")).as_deref(), Some("Mine"));
        assert_eq!(shown(&mut n, &named("  ")), None, "a blank name clears the title");
    }

    /// A resumed capture keeps ranking against the stored title: a generated title arriving
    /// after a restart does not replace the name the user set before it.
    #[rstest]
    fn a_resumed_capture_keeps_the_stored_titles_rank() {
        let mut n = MessageEnricher::new(HarnessKind::ClaudeCode);
        let ts = Timestamp::from_second(1_700_000_000).unwrap();
        let row = Session::builder()
            .handle(n.handle(&session()))
            .title(Some("Mine".to_owned()))
            .title_source(Some(TitleSource::Named))
            .started_at(ts)
            .updated_at(ts)
            .usage(atuin_common::harnesstools::session::Usage::default())
            .build();
        let last = Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(n.handle(&session()))
            .source_id(SourceId::from("u0".to_owned()))
            .timestamp(ts)
            .role(Role::Assistant)
            .content(vec![])
            .build();
        n.resume(&session(), Some(&row), &[], Some(&last), &[]);

        let generated = ccode(&serde_json::json!({"type": "ai-title", "aiTitle": "Draft"}));
        let msg = n.capture(&session(), &generated).pop().unwrap();
        assert_eq!(msg.session_title.as_deref(), Some("Mine"));
        assert_eq!(msg.session_title_source, Some(TitleSource::Named));
    }

    #[rstest]
    fn distinct_titles_get_distinct_source_ids() {
        let a = ccode(&serde_json::json!({"type": "ai-title", "aiTitle": "one"}));
        let b = ccode(&serde_json::json!({"type": "ai-title", "aiTitle": "two"}));
        assert_ne!(
            MessageEnricher::source_id(&session(), &a),
            MessageEnricher::source_id(&session(), &b)
        );
    }

    /// A subagent line names the parent session; a main-session line names its own and gets
    /// no parent.
    #[rstest]
    #[case("s1", None)]
    #[case("p", Some("p"))]
    fn tree_fields_ride_the_message(#[case] line_session: &str, #[case] parent: Option<&str>) {
        let m = ccode(&serde_json::json!({
            "type": "assistant", "uuid": "u2", "parentUuid": "u1", "sessionId": line_session,
            "message": {"role": "assistant", "id": "msg_01", "content": [{"type": "text", "text": "hi"}]},
        }));
        let msg = one(HarnessKind::ClaudeCode, &m).unwrap();
        assert_eq!(msg.parent_source_id, Some(SourceId::from("u1".to_owned())));
        assert_eq!(
            msg.parent.map(|p| p.session),
            parent.map(|p| NativeSessionId::from(p.to_owned()))
        );
        assert_eq!(msg.parent_kind, parent.map(|_| ParentKind::Subagent));
        assert_eq!(msg.turn_id.as_deref(), Some("msg_01"));
        assert_eq!(msg.role, Role::Assistant);
        assert_eq!(msg.content, vec![Content::Text("hi".into())]);
    }

    /// Every row of one model call keeps the usage it reported: the sidecar, not the enricher,
    /// counts the call once.
    #[rstest]
    fn split_rows_of_a_call_keep_their_reported_usage() {
        let line = |uuid: &str, output: u64| {
            ccode(&serde_json::json!({
                "type": "assistant", "uuid": uuid, "sessionId": "s1",
                "timestamp": "2026-09-18T10:00:00Z",
                "message": {"role": "assistant", "id": "msg_01",
                    "content": [{"type": "text", "text": uuid}],
                    "usage": {"input_tokens": 1, "output_tokens": output}},
            }))
        };
        let mut n = MessageEnricher::new(HarnessKind::ClaudeCode);
        let rows = rows(&mut n, &session(), &[line("u1", 2), line("u2", 20)]);
        let outputs: Vec<_> = rows.iter().map(|m| m.usage.and_then(|u| u.output)).collect();
        assert_eq!(outputs, vec![Some(2), Some(20)]);
        assert!(rows.iter().all(|m| m.turn_id.as_deref() == Some("msg_01")));
    }

    /// Resumed state stands in for the lines a resumed session did not replay: an untimed line
    /// takes the last stored timestamp, rows carry the stored title and parent, and an id-less
    /// line identical to stored ones continues their ordinals.
    #[rstest]
    fn resumed_state_carries_over_a_restart() {
        let mut n = MessageEnricher::new(HarnessKind::ClaudeCode);
        let ts = Timestamp::from_second(1_700_000_000).unwrap();
        let parent = HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from("p".to_owned()),
        };
        let row = Session::builder()
            .handle(n.handle(&session()))
            .parent(Some(parent.clone()))
            .title(Some("Seeded".to_owned()))
            .started_at(ts)
            .updated_at(ts)
            .usage(atuin_common::harnesstools::session::Usage::default())
            .build();
        let last = Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(n.handle(&session()))
            .source_id(SourceId::from("u0".to_owned()))
            .timestamp(ts)
            .role(Role::Assistant)
            .content(vec![])
            .build();
        let untimed = ccode(&serde_json::json!({"type": "ai-title", "aiTitle": "Renamed"}));
        let first = MessageEnricher::source_id(&session(), &untimed);
        let (hash, _) = parse_synthetic(&first).unwrap();
        n.resume(&session(), Some(&row), &[], Some(&last), &[first, synthetic_id(hash, 1)]);

        let msg = n.capture(&session(), &untimed).pop().unwrap();
        assert_eq!(msg.timestamp, ts);
        assert_eq!(msg.source_id, synthetic_id(hash, 2));
        assert_eq!(msg.session_title.as_deref(), Some("Renamed"));
        assert_eq!(msg.parent, Some(parent));

        // A transcript read again from the start counts from the first occurrence again.
        n.restart(&session());
        let again = rows(&mut n, &session(), &[untimed]);
        assert_eq!(again[0].source_id, synthetic_id(hash, 0));
        assert_eq!(again[0].parent, None);
    }

    /// A stored id that reads as content-keyed at the last ordinal there is (a native id made to
    /// look like one: Claude Code takes any `uuid`) can't be counted past: it is passed over as
    /// malformed, and capture goes on.
    #[rstest]
    fn a_stored_synthetic_id_at_the_last_ordinal_is_passed_over() {
        let mut n = MessageEnricher::new(HarnessKind::ClaudeCode);
        let id_less = scripted_message_without_id();
        let (hash, _) = parse_synthetic(&MessageEnricher::source_id(&session(), &id_less)).unwrap();
        n.resume(&session(), None, &[], None, &[synthetic_id(hash, u32::MAX)]);

        let rows = rows(&mut n, &session(), &[id_less.clone(), id_less]);
        let ids: Vec<_> = rows.into_iter().map(|m| m.source_id).collect();
        assert_eq!(ids, [synthetic_id(hash, 0), synthetic_id(hash, 1)]);
    }

    fn generated(title: &str) -> AnyMessage {
        ccode(&serde_json::json!({"type": "ai-title", "aiTitle": title}))
    }

    fn named(title: &str) -> AnyMessage {
        ccode(&serde_json::json!({"type": "custom-title", "customTitle": title}))
    }

    /// The id of the `ordinal`th line identical to `m`.
    fn nth(m: &AnyMessage, ordinal: u32) -> SourceId {
        let (hash, _) = parse_synthetic(&MessageEnricher::source_id(&session(), m)).unwrap();
        synthetic_id(hash, ordinal)
    }

    /// A title line makes no row when its source already has that title. A dropped line still
    /// counts toward its ordinal, so a change back to an earlier title keeps the id it would have
    /// had if every repeat made a row.
    #[rstest]
    fn a_title_its_source_already_has_makes_no_row() {
        let lines = [
            generated("a"),
            generated("a"),
            named("a"),
            generated("b"),
            generated("b"),
            generated("a"),
        ];
        let rows = rows(&mut MessageEnricher::new(HarnessKind::ClaudeCode), &session(), &lines);
        let ids: Vec<_> = rows.into_iter().map(|m| m.source_id).collect();
        assert_eq!(ids, [
            nth(&lines[0], 0),
            nth(&lines[2], 0),
            nth(&lines[3], 0),
            nth(&lines[5], 2)
        ]);
    }

    /// A resumed read knows each source's title from the title changes stored, so a repeat of
    /// it makes no row, and a change does.
    #[rstest]
    fn a_resumed_read_makes_no_row_for_a_stored_title() {
        let mut n = MessageEnricher::new(HarnessKind::ClaudeCode);
        let stored = TitleChange::new(TitleSource::Generated, "a");
        n.resume(&session(), None, &[stored], None, &[nth(&generated("a"), 0)]);

        let rows = rows(&mut n, &session(), &[generated("a"), generated("b")]);
        let ids: Vec<_> = rows.into_iter().map(|m| m.source_id).collect();
        assert_eq!(ids, [nth(&generated("b"), 0)]);
    }

    /// Codex lines name no parent: each row names the row captured before it, a content-keyed
    /// one included, passing over lines capture keeps no row of.
    #[rstest]
    fn codex_rows_follow_the_row_captured_before() {
        let at = "2026-09-24T03:00:00.000Z";
        let lines = [
            codex(&serde_json::json!({"timestamp": at, "type": "session_meta",
                "payload": {"id": "s1", "cwd": "/work"}})),
            codex(&serde_json::json!({"timestamp": at, "type": "turn_context",
                "payload": {"cwd": "/work", "model": "gpt-5"}})),
            codex(&serde_json::json!({"timestamp": at, "type": "event_msg",
                "payload": {"type": "task_started"}})),
            codex(&serde_json::json!({"timestamp": at, "type": "response_item",
                "payload": {"type": "message", "id": "msg_1", "role": "user",
                    "content": [{"type": "input_text", "text": "hi"}]}})),
        ];
        let rows = rows(&mut MessageEnricher::new(HarnessKind::Codex), &session(), &lines);
        let ids: Vec<&str> = rows.iter().map(|r| r.source_id.as_ref()).collect();
        assert_eq!(ids.len(), 3, "{ids:?}");
        assert!(ids[1].starts_with(SYNTHETIC));
        let parents: Vec<Option<&str>> =
            rows.iter().map(|r| r.parent_source_id.as_ref().map(AsRef::as_ref)).collect();
        assert_eq!(parents, [None, Some(ids[0]), Some(ids[1])]);
    }

    /// An applied Codex patch is a row of its own, hanging from the row before it beside the
    /// line, which goes on from that row as it would without it; with patches not kept it makes
    /// no row.
    #[rstest]
    #[case::kept(true)]
    #[case::not_kept(false)]
    fn a_codex_patch_row_is_chained_or_left_out(#[case] kept: bool) {
        let at = "2026-09-24T03:00:00.000Z";
        let lines = [
            codex(&serde_json::json!({"timestamp": at, "type": "response_item",
                "payload": {"type": "custom_tool_call", "id": "ctc_1", "call_id": "call_1",
                    "name": "apply_patch", "input": "*** Begin Patch\n*** End Patch"}})),
            codex(&serde_json::json!({"timestamp": at, "type": "event_msg",
                "payload": {"type": "patch_apply_end", "call_id": "call_1", "stdout": "",
                    "stderr": "", "success": true, "status": "completed",
                    "changes": {"/w/a.rs": {"type": "add", "content": "a\n"}}}})),
            codex(&serde_json::json!({"timestamp": at, "type": "response_item",
                "payload": {"type": "custom_tool_call_output", "id": "ctco_1",
                    "call_id": "call_1", "output": "Done"}})),
        ];
        let mut n = MessageEnricher::new(HarnessKind::Codex).keeping_patches(kept);
        let rows = rows(&mut n, &session(), &lines);
        let chain: Vec<(&str, Option<&str>)> = rows
            .iter()
            .map(|r| (r.source_id.as_ref(), r.parent_source_id.as_ref().map(AsRef::as_ref)))
            .collect();
        if kept {
            assert_eq!(chain, [
                ("ctc_1", None),
                ("call_1#patch", Some("ctc_1")),
                ("ctco_1", Some("ctc_1"))
            ]);
        } else {
            assert_eq!(chain, [("ctc_1", None), ("ctco_1", Some("ctc_1"))]);
        }
    }

    /// Codex has no turn id: a bookkeeping line must not make the accounting line that follows
    /// look like a repeat, and every accounting line keeps its own usage.
    #[rstest]
    fn codex_accounting_lines_keep_their_usage() {
        let started = codex(&serde_json::json!({
            "type": "event_msg", "payload": {"type": "task_started", "turn_id": "t1"},
        }));
        let usage = |response: &str, output: u64| {
            codex(&serde_json::json!({
                "type": "token_usage_record", "timestamp": "2026-09-18T10:00:00Z",
                "payload": {"turn_id": "t1", "response_id": response,
                    "usage": {"input_tokens": 1, "output_tokens": output}},
            }))
        };

        let mut n = MessageEnricher::new(HarnessKind::Codex);
        let rows = rows(&mut n, &session(), &[started, usage("r1", 5), usage("r2", 7)]);
        let outputs: Vec<_> = rows.iter().map(|m| m.usage.and_then(|u| u.output)).collect();
        assert_eq!(outputs, vec![Some(5), Some(7)]);
    }

    /// An id-less Pi assistant line (a v1 session) reporting `output` tokens.
    fn idless_pi_usage(output: u64) -> AnyMessage {
        AnyMessage::from(
            serde_json::from_value::<PiMessage>(serde_json::json!({
                "type": "message", "timestamp": "2026-09-18T10:00:00.123Z",
                "message": {"role": "assistant", "content": [],
                    "usage": {"input": 10, "output": output, "cacheRead": 0, "cacheWrite": 0}},
            }))
            .unwrap(),
        )
    }

    /// Two model calls recorded in the same millisecond by id-less lines with no content are
    /// told apart by their usage alone: it is part of the hash.
    #[rstest]
    fn idless_lines_differing_only_in_usage_keep_distinct_source_ids() {
        let a = MessageEnricher::source_id(&session(), &idless_pi_usage(5));
        let b = MessageEnricher::source_id(&session(), &idless_pi_usage(7));
        assert!(a.as_ref().starts_with(SYNTHETIC));
        assert_ne!(a, b, "distinct model calls collapse to one row");
    }

    /// Lines identical in every field get consecutive ordinals, so both are rows.
    #[rstest]
    fn identical_idless_lines_get_distinct_source_ids() {
        let line = codex(&serde_json::json!({
            "type": "response_item", "timestamp": "2026-09-18T10:00:00.123Z",
            "payload": {"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "continue"}]},
        }));
        let mut n = MessageEnricher::new(HarnessKind::Codex);
        let rows = rows(&mut n, &session(), &[line.clone(), line.clone()]);
        let first = MessageEnricher::source_id(&session(), &line);
        let (hash, _) = parse_synthetic(&first).unwrap();
        let ids: Vec<_> = rows.into_iter().map(|m| m.source_id).collect();
        assert_eq!(ids, vec![first, synthetic_id(hash, 1)]);
    }
}

/// What the Claude Code and Pi parsers resolve for a row, as seen through the enricher: fork
/// parents, legacy titles and stable ids.
#[cfg(test)]
mod parser_contract {
    use atuin_common::harnesstools::ccode::session::CcodeMessage;
    use atuin_common::harnesstools::pi::session::PiMessage;
    use atuin_common::harnesstools::session::Role;
    use rstest::rstest;

    use super::*;

    fn ccode(raw: &serde_json::Value) -> AnyMessage {
        AnyMessage::Ccode(serde_json::from_str::<CcodeMessage>(&raw.to_string()).unwrap())
    }

    /// The row a one-line transcript produces.
    fn capture(harness: HarnessKind, session: &SessionId, m: &AnyMessage) -> Option<Message> {
        let mut n = MessageEnricher::new(harness);
        let mut rows = n.capture(session, m);
        rows.extend(n.finish(session));
        rows.pop()
    }

    fn assistant(uuid: &str, msg_id: &str, output: u64, extra: &serde_json::Value) -> AnyMessage {
        let mut raw = serde_json::json!({
            "type": "assistant", "uuid": uuid, "sessionId": "s1", "requestId": format!("req_{msg_id}"),
            "timestamp": "2026-09-23T22:41:00Z",
            "message": {"role": "assistant", "id": msg_id, "model": "claude-opus-5-5",
                "content": [{"type": "text", "text": uuid}],
                "usage": {"input_tokens": 2, "output_tokens": output,
                    "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 10}},
        });
        raw.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        ccode(&raw)
    }

    #[rstest]
    fn forked_session_rows_link_to_their_origin() {
        let copy = SessionId::from("new".to_owned());
        let row = capture(
            HarnessKind::ClaudeCode,
            &copy,
            &assistant(
                "u1",
                "msg_A",
                100,
                &serde_json::json!({"sessionId": "new",
                    "forkedFrom": {"sessionId": "orig", "messageUuid": "u1"}}),
            ),
        )
        .unwrap();
        assert_eq!(row.parent.map(|p| p.session), Some(NativeSessionId::from("orig".to_owned())));
    }

    /// A legacy `summary` line is a row carrying the session title.
    #[rstest]
    fn summary_line_sets_the_session_title() {
        let m = ccode(&serde_json::json!({
            "type": "summary", "summary": "Fix the flaky sync test", "leafUuid": "u9",
        }));
        let row = capture(HarnessKind::ClaudeCode, &session(), &m);
        assert_eq!(row.and_then(|r| r.session_title).as_deref(), Some("Fix the flaky sync test"));
    }

    fn session() -> SessionId {
        SessionId::from("s1".to_owned())
    }
    // ---- Pi ----

    fn pi(raw: &serde_json::Value) -> AnyMessage {
        AnyMessage::Pi(serde_json::from_str::<PiMessage>(&raw.to_string()).unwrap())
    }

    const PARENT: &str = "0199aaaa-0000-7000-8000-000000000001";
    const FORK: &str = "0199bbbb-0000-7000-8000-000000000002";

    fn fork_header() -> AnyMessage {
        // pi-mono session-manager.ts:1851 (`forkFrom`) / :1674 (`createBranchedSession`) write the
        // parent's resolved file path here.
        pi(&serde_json::json!({
            "type": "session", "version": 3, "id": FORK, "timestamp": "2026-09-18T11:00:00Z",
            "cwd": "/w",
            "parentSession": format!(
                "/home/u/.pi/agent/sessions/--w--/2026-09-18T10-00-00-000Z_{PARENT}.jsonl"),
        }))
    }

    /// A fork's rows point at the parent session row, which is keyed by the parent's id.
    #[rstest]
    fn pi_fork_parent_is_the_parent_session_id() {
        let fork = SessionId::from(FORK.to_owned());
        let msg = capture(HarnessKind::Pi, &fork, &fork_header()).unwrap();
        assert_eq!(msg.parent.map(|p| p.session), Some(NativeSessionId::from(PARENT.to_owned())));
    }

    /// pi migrates v1/v2 files in place when it opens them (session-manager.ts:1092-1093
    /// `_rewriteFile`), assigning fresh ids to lines that had none (session-manager.ts:287
    /// `migrateV1ToV2`). A line captured before the rewrite got a content-addressed id; the same
    /// line after it gets a new native id; both must name one row, or a re-read would capture
    /// it (and its usage) twice.
    #[rstest]
    fn pi_migrated_line_keeps_its_source_id() {
        let before = serde_json::json!({
            "type": "message", "timestamp": "2026-01-01T00:00:00Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "hi"}],
                "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0}},
        });
        let mut after = before.clone();
        after["id"] = serde_json::json!("1a2b3c4d");
        after["parentId"] = serde_json::Value::Null;
        let s = session();
        assert_eq!(
            MessageEnricher::source_id(&s, &pi(&before)),
            MessageEnricher::source_id(&s, &pi(&after))
        );
    }

    // ---- Continuations (`atuin threads resume --in`) ----

    const ORIGINAL: &str = "019a0d14-f276-77d3-b955-89d5b0151306";

    fn marker() -> String {
        use atuin_common::harnesstools::AnyHarness;
        continuation::marker_text(
            AnyHarness::from_name("codex").unwrap(),
            ORIGINAL,
            Some("019a0d14f27677d3b95589d5b0151306"),
        )
    }

    /// The marker line each target's writer puts first (see `harnesstools::continuation`), then
    /// a prompt. opencode's (a `synthetic` part) is read back the same way by atuin-common's
    /// round-trip tests.
    fn continued(harness: HarnessKind, prompt: &str) -> Vec<AnyMessage> {
        let marker = marker();
        match harness {
            HarnessKind::ClaudeCode => vec![
                ccode(&serde_json::json!({"type": "user", "uuid": "u0", "parentUuid": null,
                    "sessionId": "new", "isMeta": true, "timestamp": "2026-09-27T10:00:00Z",
                    "message": {"role": "user", "content": marker}})),
                ccode(&serde_json::json!({"type": "user", "uuid": "u1", "parentUuid": "u0",
                    "sessionId": "new", "timestamp": "2026-09-27T10:00:01Z",
                    "message": {"role": "user", "content": prompt}})),
            ],
            HarnessKind::Pi => vec![
                pi(&serde_json::json!({"type": "session", "version": 3, "id": "new",
                    "timestamp": "2026-09-27T10:00:00Z", "cwd": "/w"})),
                // pi's marker is the first block of the first prompt.
                pi(&serde_json::json!({"type": "message", "id": "a1", "parentId": null,
                    "timestamp": "2026-09-27T10:00:01Z",
                    "message": {"role": "user", "content": [
                        {"type": "text", "text": marker}, {"type": "text", "text": prompt}]}})),
                pi(&serde_json::json!({"type": "message", "id": "a2", "parentId": "a1",
                    "timestamp": "2026-09-27T10:00:02Z",
                    "message": {"role": "user", "content": [{"type": "text", "text": prompt}]}})),
            ],
            _ => unreachable!("no other harness in these tests"),
        }
    }

    /// A continuation's rows name the session it continues as their parent, of the harness it
    /// was recorded in, and say they continue it; a marker the user typed is only text.
    #[rstest]
    #[case::claude(HarnessKind::ClaudeCode)]
    #[case::pi(HarnessKind::Pi)]
    fn a_continuation_names_the_session_it_continues(#[case] harness: HarnessKind) {
        let new = SessionId::from("new".to_owned());
        let mut n = MessageEnricher::new(harness);
        let rows: Vec<Message> =
            continued(harness, "go on").iter().flat_map(|m| n.capture(&new, m)).collect();
        let parent = HarnessSession {
            harness: HarnessKind::Codex,
            session: NativeSessionId::from(ORIGINAL.to_owned()),
        };
        let prompt = rows.last().unwrap();
        assert_eq!(prompt.role, Role::User);
        assert_eq!(prompt.parent, Some(parent));
        assert_eq!(prompt.parent_kind, Some(ParentKind::Continuation));

        let mut n = MessageEnricher::new(harness);
        let typed: Vec<Message> = continued(harness, &marker())
            .iter()
            .skip(harness_skip(harness))
            .flat_map(|m| n.capture(&new, m))
            .collect();
        assert!(typed.iter().all(|m| m.parent.is_none()), "{typed:?}");
    }

    /// A fork of a continuation copies its marker along with the rest. The harness names the
    /// continuation it forked as its parent, and that parent stands: the fork is not a
    /// continuation of the session the marker names.
    #[rstest]
    #[case::claude(HarnessKind::ClaudeCode)]
    #[case::codex(HarnessKind::Codex)]
    #[case::pi(HarnessKind::Pi)]
    fn a_fork_of_a_continuation_keeps_its_own_parent(#[case] harness: HarnessKind) {
        const CONTINUATION: &str = "0199cccc-0000-7000-8000-000000000003";
        fn codex(raw: &serde_json::Value) -> AnyMessage {
            use atuin_common::harnesstools::codex::session::CodexMessage;
            AnyMessage::Codex(serde_json::from_str::<CodexMessage>(&raw.to_string()).unwrap())
        }
        let marker = marker();
        let lines = match harness {
            // Every copied line names the session it was forked from.
            HarnessKind::ClaudeCode => {
                let forked = serde_json::json!({"sessionId": CONTINUATION, "messageUuid": "u0"});
                vec![
                    ccode(&serde_json::json!({"type": "user", "uuid": "u0", "parentUuid": null,
                        "sessionId": "fork", "isMeta": true, "timestamp": "2026-09-27T10:00:00Z",
                        "forkedFrom": forked, "message": {"role": "user", "content": marker}})),
                    ccode(&serde_json::json!({"type": "user", "uuid": "u1", "parentUuid": "u0",
                        "sessionId": "fork", "timestamp": "2026-09-27T10:00:01Z",
                        "forkedFrom": forked, "message": {"role": "user", "content": "go on"}})),
                ]
            }
            HarnessKind::Codex => vec![
                codex(&serde_json::json!({"type": "session_meta",
                    "timestamp": "2026-09-27T10:00:00Z",
                    "payload": {"id": "fork", "forked_from_id": CONTINUATION}})),
                codex(&serde_json::json!({"type": "response_item",
                    "timestamp": "2026-09-27T10:00:00Z",
                    "payload": {"type": "message", "role": "developer",
                        "content": [{"type": "input_text", "text": marker}]}})),
                codex(&serde_json::json!({"type": "response_item",
                    "timestamp": "2026-09-27T10:00:01Z",
                    "payload": {"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "go on"}]}})),
            ],
            HarnessKind::Pi => vec![
                pi(&serde_json::json!({"type": "session", "version": 3, "id": "fork",
                    "timestamp": "2026-09-27T10:00:00Z", "cwd": "/w",
                    "parentSession": format!(
                        "/home/u/.pi/agent/sessions/--w--/2026-09-27T09-00-00-000Z_{CONTINUATION}.jsonl")})),
                pi(&serde_json::json!({"type": "message", "id": "a1", "parentId": null,
                    "timestamp": "2026-09-27T10:00:01Z",
                    "message": {"role": "user", "content": [
                        {"type": "text", "text": marker}, {"type": "text", "text": "go on"}]}})),
            ],
            _ => unreachable!("no other harness in these tests"),
        };
        let fork = SessionId::from("fork".to_owned());
        let mut n = MessageEnricher::new(harness);
        let rows: Vec<Message> = lines.iter().flat_map(|m| n.capture(&fork, m)).collect();
        let parent = HarnessSession {
            harness,
            session: NativeSessionId::from(CONTINUATION.to_owned()),
        };
        assert!(!rows.is_empty());
        for row in &rows {
            assert_eq!(row.parent.as_ref(), Some(&parent), "{row:?}");
            assert_eq!(row.parent_kind, Some(ParentKind::Fork), "{row:?}");
        }
    }

    /// An opencode fork (`atuin threads resume --fork`) names its original in a fork marker, in text
    /// opencode wrote itself (here a Claude Code `isMeta` line, read the same way): its rows are a
    /// fork of the original, and a continuation's marker copied in after it doesn't move them.
    #[rstest]
    fn a_fork_marker_names_the_original_as_a_harness_would() {
        use atuin_common::harnesstools::AnyHarness;
        let opencode = AnyHarness::from_name("opencode").unwrap();
        let forked = continuation::fork_marker_text(opencode, "ses_original", Some("01a0"));
        let line = |uuid: &str, meta: bool, text: &str| {
            ccode(&serde_json::json!({"type": "user", "uuid": uuid, "parentUuid": null,
                "sessionId": "fork", "isMeta": meta, "timestamp": "2026-09-27T10:00:00Z",
                "message": {"role": "user", "content": text}}))
        };
        let lines =
            [line("u0", true, &forked), line("u1", true, &marker()), line("u2", false, "go")];
        let fork = SessionId::from("fork".to_owned());
        let mut n = MessageEnricher::new(HarnessKind::ClaudeCode);
        let rows: Vec<Message> = lines.iter().flat_map(|m| n.capture(&fork, m)).collect();
        let parent = HarnessSession {
            harness: HarnessKind::Opencode,
            session: NativeSessionId::from("ses_original".to_owned()),
        };
        assert_eq!(rows.len(), 3);
        for row in &rows {
            assert_eq!(row.parent.as_ref(), Some(&parent), "{row:?}");
            assert_eq!(row.parent_kind, Some(ParentKind::Fork), "{row:?}");
        }
    }

    /// A pi fork as a restore without its link writes it: a header naming no parent, then the
    /// first prompt it copied, opening with the marker of the continuation it was forked from.
    /// With `parent_session`, the header names that session's file as pi's `/fork` does.
    fn restored_pi_fork(parent_session: Option<&str>) -> Vec<AnyMessage> {
        let mut header = serde_json::json!({"type": "session", "version": 3, "id": "fork",
            "timestamp": "2026-09-27T10:00:00Z", "cwd": "/w"});
        if let Some(parent) = parent_session {
            header["parentSession"] = serde_json::json!(format!(
                "/home/u/.pi/agent/sessions/--w--/2026-09-27T09-00-00-000Z_{parent}.jsonl"
            ));
        }
        vec![
            pi(&header),
            pi(&serde_json::json!({"type": "message", "id": "a1", "parentId": null,
                "timestamp": "2026-09-27T10:00:01Z",
                "message": {"role": "user", "content": [
                    {"type": "text", "text": marker()}, {"type": "text", "text": "go on"}]}})),
        ]
    }

    /// A transcript read from its start keeps the parent stored for its session, as one the
    /// harness named: the marker its first prompt carries doesn't replace it, so a fork restored
    /// from sync stays the fork it was, and a continuation read again stays one. A parent the
    /// lines name replaces it. With no stored row, or one naming no parent (a continuation's first
    /// read), the marker links the session.
    #[rstest]
    #[case::restored_fork(Some(("0199cccc", ParentKind::Fork)), None, Some(("0199cccc", ParentKind::Fork)))]
    #[case::continuation_read_again(
        Some((ORIGINAL, ParentKind::Continuation)),
        None,
        Some((ORIGINAL, ParentKind::Continuation)),
    )]
    #[case::no_stored_row(None, None, Some((ORIGINAL, ParentKind::Continuation)))]
    #[case::stored_without_a_parent(Some(("", ParentKind::Fork)), None, Some((ORIGINAL, ParentKind::Continuation)))]
    #[case::the_lines_name_another(
        Some(("0199cccc", ParentKind::Fork)),
        Some("0199dddd"),
        Some(("0199dddd", ParentKind::Fork)),
    )]
    fn a_read_from_the_start_keeps_the_stored_parent(
        #[case] stored: Option<(&str, ParentKind)>,
        #[case] named: Option<&str>,
        #[case] want: Option<(&str, ParentKind)>,
    ) {
        let fork = SessionId::from("fork".to_owned());
        let mut n = MessageEnricher::new(HarnessKind::Pi);
        let ts = Timestamp::from_second(1_700_000_000).unwrap();
        let harness_of = |id: &str| {
            if id == ORIGINAL {
                HarnessKind::Codex
            } else {
                HarnessKind::Pi
            }
        };
        let row = stored.map(|(parent, kind)| {
            Session::builder()
                .handle(n.handle(&fork))
                .parent((!parent.is_empty()).then(|| HarnessSession {
                    harness: harness_of(parent),
                    session: NativeSessionId::from(parent.to_owned()),
                }))
                .parent_kind((!parent.is_empty()).then_some(kind))
                .started_at(ts)
                .updated_at(ts)
                .usage(atuin_common::harnesstools::session::Usage::default())
                .build()
        });
        n.begin(&fork, row.as_ref());

        let rows: Vec<Message> =
            restored_pi_fork(named).iter().flat_map(|m| n.capture(&fork, m)).collect();
        let prompt = rows.last().unwrap();
        assert_eq!(prompt.role, Role::User);
        let want = want.map(|(parent, kind)| {
            let parent = HarnessSession {
                harness: harness_of(parent),
                session: NativeSessionId::from(parent.to_owned()),
            };
            (parent, kind)
        });
        assert_eq!(prompt.parent.clone().zip(prompt.parent_kind), want);
    }

    /// How many lines lead up to the marker (Pi's header).
    fn harness_skip(harness: HarnessKind) -> usize {
        match harness {
            HarnessKind::Pi => 2,
            _ => 1,
        }
    }

    #[rstest]
    #[tokio::test]
    async fn grok_rows_chain_across_checkpoint_and_hang_titles_beside_chain() {
        use std::num::NonZeroUsize;

        use atuin_common::harnesstools::grok::session::GrokSession;
        use atuin_common::harnesstools::session::Session as _;
        use atuin_common::path::PathBufExt as _;
        use atuin_common::sync::BlockingPool;
        use futures::TryStreamExt;

        let dir = tempfile::tempdir().unwrap();
        let sid = "01a18221-a7b8-75e0-b6ef-b2a5cc95d2c9";
        let sdir = dir.path().join("%2Fwork").joined(sid);
        std::fs::create_dir_all(&sdir).unwrap();

        let summary_path = sdir.join("summary.json");
        std::fs::write(
            &summary_path,
            serde_json::json!({
                "info": {"id": sid, "cwd": "/work"},
                "generated_title": "Initial title",
                "created_at": "2026-10-28T10:00:00Z",
                "updated_at": "2026-10-28T10:00:05Z",
            })
            .to_string(),
        )
        .unwrap();

        let path = sdir.join("chat_history.jsonl");
        let turn1 = format!(
            "{}\n{}\n{}\n",
            serde_json::json!({"type": "system", "content": "You are Grok."}),
            serde_json::json!({"type": "user", "content": [{"type": "text", "text": "<user_query>\nhi\n</user_query>"}], "prompt_index": 0}),
            serde_json::json!({"type": "assistant", "content": "hello"}),
        );
        std::fs::write(&path, &turn1).unwrap();

        let pool = BlockingPool::new(NonZeroUsize::MIN);
        let session_id = SessionId::from(sid.to_owned());
        let gs = GrokSession::open(session_id.clone(), path.clone(), pool);
        let batch1: Vec<_> = gs.clone().messages_from(None).try_collect().await.unwrap();
        let checkpoint = batch1.last().unwrap().0;

        let mut enricher = MessageEnricher::new(HarnessKind::Grok);
        let rows1: Vec<Message> = batch1
            .into_iter()
            .flat_map(|(_, m)| enricher.capture(&session_id, &AnyMessage::Grok(m)))
            .collect();
        // meta + title + user + assistant = 4 rows; system prompt produces no row.
        assert_eq!(rows1.len(), 4);
        assert_eq!(rows1[0].source_id.as_ref(), format!("atuin-meta-{sid}"));
        assert_eq!(rows1[0].parent_source_id, None);
        assert!(rows1[1].source_id.as_ref().starts_with("atuin-title-"));
        assert_eq!(rows1[1].parent_source_id, Some(rows1[0].source_id.clone()));
        assert_eq!(rows1[2].parent_source_id, Some(rows1[0].source_id.clone()));
        assert_eq!(rows1[3].parent_source_id, Some(rows1[2].source_id.clone()));

        // Simulate daemon restart + checkpointed resume onto a second turn.
        let turn2 = format!(
            "{turn1}{}\n",
            serde_json::json!({"type": "user", "content": [{"type": "text", "text": "<user_query>\nnext\n</user_query>"}], "prompt_index": 1}),
        );
        std::fs::write(&path, turn2).unwrap();

        let batch2: Vec<_> = gs.messages_from(Some(checkpoint)).try_collect().await.unwrap();
        let mut resumed_enricher = MessageEnricher::new(HarnessKind::Grok);
        resumed_enricher.resume(&session_id, None, &[], rows1.last(), &[]);
        let rows2: Vec<Message> = batch2
            .into_iter()
            .flat_map(|(_, m)| resumed_enricher.capture(&session_id, &AnyMessage::Grok(m)))
            .collect();
        // Checkpointed restart re-emits the current title idempotently (hanging off session meta)
        // and chains the new user prompt directly onto `rows1[3]`.
        assert_eq!(rows2.len(), 2);
        assert_eq!(rows2[0].source_id, rows1[1].source_id);
        assert_eq!(rows2[0].parent_source_id, Some(rows1[0].source_id.clone()));
        assert_eq!(rows2[1].parent_source_id, Some(rows1[3].source_id.clone()));
    }

    /// A session compacted while capture was stopped goes on from where its conversation was,
    /// not from its first line, which the compaction's `<user_info>` repeats the same day.
    #[rstest]
    #[tokio::test]
    async fn grok_rows_go_on_from_a_compaction_made_while_capture_was_stopped() {
        use std::num::NonZeroUsize;

        use atuin_common::harnesstools::grok::session::GrokSession;
        use atuin_common::harnesstools::session::Session as _;
        use atuin_common::path::PathBufExt as _;
        use atuin_common::sync::BlockingPool;
        use futures::TryStreamExt;
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let sid = "01a18221-a7b8-75e0-b6ef-b2a5cc95d2c9";
        let sdir = dir.path().join("%2Fwork").joined(sid);
        std::fs::create_dir_all(sdir.join("compaction_requests")).unwrap();
        std::fs::write(
            sdir.join("summary.json"),
            json!({"info": {"id": sid, "cwd": "/work"}, "created_at": "2026-10-28T10:00:00Z"})
                .to_string(),
        )
        .unwrap();
        let info = "<user_info>\nWorkspace Path: /work\n</user_info>";
        let user =
            |text: &str| json!({"type": "user", "content": [{"type": "text", "text": text}]});
        let before = [
            json!({"type": "system", "content": "You are Grok."}),
            user(info),
            json!({"type": "user", "content": [{"type": "text", "text": "<user_query>\nhi\n</user_query>"}], "prompt_index": 0}),
            json!({"type": "assistant", "content": "hello"}),
        ];
        let lines = |lines: &[serde_json::Value]| -> String {
            lines.iter().map(|l| format!("{l}\n")).collect()
        };
        let path = sdir.join("chat_history.jsonl");
        std::fs::write(&path, lines(&before)).unwrap();

        let pool = BlockingPool::new(NonZeroUsize::MIN);
        let session_id = SessionId::from(sid.to_owned());
        let gs = GrokSession::open(session_id.clone(), path.clone(), pool);
        let batch1: Vec<_> = gs.clone().messages_from(None).try_collect().await.unwrap();
        let checkpoint = batch1.last().unwrap().0;
        let mut enricher = MessageEnricher::new(HarnessKind::Grok);
        let rows1: Vec<Message> = batch1
            .into_iter()
            .flat_map(|(_, m)| enricher.capture(&session_id, &AnyMessage::Grok(m)))
            .collect();

        // `/compact`: the transcript is replaced, and what it held kept in the request.
        let mut request = before.to_vec();
        request.push(user("Your task is to produce a faithful, concise summary"));
        std::fs::write(
            sdir.join("compaction_requests").joined("r1.json"),
            json!({"created_at": "2026-10-28T10:05:00Z", "chat_history": request}).to_string(),
        )
        .unwrap();
        let meta = |text: &str| {
            let mut line = user(text);
            line["synthetic_reason"] = json!("compaction_meta");
            line
        };
        let after = [
            json!({"type": "system", "content": "You are Grok."}),
            meta(info),
            json!({"type": "user", "content": [{"type": "text", "text": "<user_query>\nhi\n</user_query>"}]}),
            meta("This session is being continued from a previous conversation."),
            json!({"type": "user", "content": [{"type": "text", "text": "<user_query>\nnext\n</user_query>"}], "prompt_index": 1}),
        ];
        std::fs::write(&path, lines(&after)).unwrap();

        let batch2: Vec<_> =
            gs.clone().messages_from(Some(checkpoint)).try_collect().await.unwrap();
        let mut resumed = MessageEnricher::new(HarnessKind::Grok);
        resumed.resume(&session_id, None, &[], rows1.last(), &[]);
        let stored: std::collections::HashSet<_> =
            rows1.iter().map(|r| r.source_id.clone()).collect();
        let new: Vec<Message> = batch2
            .into_iter()
            .flat_map(|(_, m)| resumed.capture(&session_id, &AnyMessage::Grok(m)))
            .filter(|r| !stored.contains(&r.source_id))
            .collect();
        // The repeated prompt, the summary and the next prompt, in a line from the reply.
        assert_eq!(new.len(), 3, "{new:#?}");
        assert_eq!(new[0].parent_source_id, Some(rows1.last().unwrap().source_id.clone()));
        assert_eq!(new[1].parent_source_id, Some(new[0].source_id.clone()));
        assert_eq!(new[2].parent_source_id, Some(new[1].source_id.clone()));

        // Compacted again before another prompt: the same `<user_info>` and prompt are repeated,
        // and the second summary goes on from the first's line, not from the prompt before it.
        let after_first = &after[..4];
        std::fs::write(&path, lines(after_first)).unwrap();
        // Captured from where it was, which the file no longer has.
        let second_checkpoint = atuin_common::harnesstools::session::Checkpoint::new(1, b"");
        let mut request = after_first.to_vec();
        request.push(user("Your task is to produce a faithful, concise summary"));
        std::fs::write(
            sdir.join("compaction_requests").joined("r2.json"),
            json!({"created_at": "2026-10-28T10:10:00Z", "chat_history": request}).to_string(),
        )
        .unwrap();
        let mut again = after_first.to_vec();
        again[3] = meta("This session is being continued, a second time.");
        std::fs::write(&path, lines(&again)).unwrap();
        let batch3: Vec<_> = gs.messages_from(Some(second_checkpoint)).try_collect().await.unwrap();
        let mut third = MessageEnricher::new(HarnessKind::Grok);
        third.resume(&session_id, None, &[], Some(&new[1]), &[]);
        let stored: std::collections::HashSet<_> =
            rows1.iter().chain(&new).map(|r| r.source_id.clone()).collect();
        let newer: Vec<Message> = batch3
            .into_iter()
            .flat_map(|(_, m)| third.capture(&session_id, &AnyMessage::Grok(m)))
            .filter(|r| !stored.contains(&r.source_id))
            .collect();
        assert_eq!(newer.len(), 1, "{newer:#?}");
        assert_eq!(newer[0].parent_source_id, Some(new[1].source_id.clone()));
    }
}
