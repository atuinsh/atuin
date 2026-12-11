use std::borrow::Cow;
use std::fmt;
use std::path::PathBuf;

use atuin_common::harnesstools::AnyHarness;
use atuin_common::harnesstools::pi::Flavour;
use atuin_common::harnesstools::rehydrate::{RehydrateMessage, RehydrateSession, parent_order};
use atuin_common::harnesstools::session::synthetic::SYNTHETIC;
use atuin_common::harnesstools::session::{
    Content, ParentKind, Role, StopReason, TitleChange, TitleSource, ToolCallId, ToolUse, Usage,
    is_tool_output,
};
use atuin_common::string::highlighted::HighlightedString;
use atuin_common::time::OffsetDateTimeTuple;
use atuin_domain::record::{HostId, RecordId};
use derive_more::{AsRef, Display, From, Into};
use jiff::Timestamp;
use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use typed_builder::TypedBuilder;
use uuid::{Builder, Uuid};

/// Records name the harness (the variant's name), and a name this build doesn't know reads as
/// [`Self::Unknown`]. A new variant needs no new record version. It does need a sidecar migration,
/// because sessions that older builds stored before they knew the harness are still labeled
/// [`Self::Unknown`]. The migration has to relabel those sessions with the new variant.
//
// Don't copy migrations 5 through 8 (`0008_reproject_for_antigravity.sql` and the ones before it)
// for this. They empty the whole projection, so every user waits for a full rebuild of threads.db
// just to relabel the few sessions whose harness was `Unknown` (stored as 0). A new harness should
// instead delete only the rows of `Unknown` sessions (their messages, calls, FTS entries, and
// `regrouped` rows, then the sessions), and replay only the records of those sessions. That is
// far faster. A replay never rewrites a row that it already has, so the targeted replay must still
// reach those records without clearing every series' watermark. A targeted version was written
// once and held back only because it was too risky right before a release.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "proto", derive(prost::Enumeration))]
pub enum HarnessKind {
    ClaudeCode = 1,
    Codex = 2,
    Copilot = 3,
    Opencode = 4,
    Pi = 5,
    Omp = 6,
    Grok = 7,
    Amp = 8,
    Kiro = 9,
    Hermes = 10,
    Vibe = 11,
    Antigravity = 12,
    /// No harness atuin knows: unstated, or one a newer atuin added, whose records name it.
    #[serde(other)]
    Unknown = 0,
}

impl From<&AnyHarness> for HarnessKind {
    fn from(value: &AnyHarness) -> Self {
        match value {
            AnyHarness::Amp(_) => Self::Amp,
            AnyHarness::Antigravity(_) => Self::Antigravity,
            AnyHarness::ClaudeCode(_) => Self::ClaudeCode,
            AnyHarness::Codex(_) => Self::Codex,
            AnyHarness::Copilot(_) => Self::Copilot,
            AnyHarness::Grok(_) => Self::Grok,
            AnyHarness::Hermes(_) => Self::Hermes,
            AnyHarness::Kiro(_) => Self::Kiro,
            AnyHarness::Opencode(_) => Self::Opencode,
            AnyHarness::Vibe(_) => Self::Vibe,
            AnyHarness::Pi(pi) => match pi.flavour() {
                Flavour::Pi => Self::Pi,
                Flavour::Omp => Self::Omp,
            },
        }
    }
}

impl HarnessKind {
    /// The harness tools for this kind. `None` for a kind atuin has none for (sessions of no
    /// known harness), whose sessions can be viewed but not resumed.
    #[must_use]
    pub fn harness(self) -> Option<AnyHarness> {
        use atuin_common::harnesstools::{
            amp, antigravity, ccode, codex, copilot, grok, hermes, kiro, opencode, pi, vibe,
        };
        match self {
            Self::Amp => Some(AnyHarness::Amp(amp::Amp)),
            Self::Antigravity => Some(AnyHarness::Antigravity(antigravity::Antigravity)),
            Self::ClaudeCode => Some(AnyHarness::ClaudeCode(ccode::Ccode)),
            Self::Codex => Some(AnyHarness::Codex(codex::Codex)),
            Self::Copilot => Some(AnyHarness::Copilot(copilot::Copilot)),
            Self::Grok => Some(AnyHarness::Grok(grok::Grok)),
            Self::Hermes => Some(AnyHarness::Hermes(hermes::Hermes)),
            Self::Kiro => Some(AnyHarness::Kiro(kiro::Kiro)),
            Self::Opencode => Some(AnyHarness::Opencode(opencode::Opencode)),
            Self::Pi => Some(AnyHarness::Pi(pi::Pi::PI)),
            Self::Omp => Some(AnyHarness::Pi(pi::Pi::OMP)),
            Self::Vibe => Some(AnyHarness::Vibe(vibe::Vibe)),
            Self::Unknown => None,
        }
    }

    /// Whether capture links each of the harness's rows to the row captured before it, because
    /// its lines name no parent.
    #[must_use]
    pub const fn chains_rows(self) -> bool {
        matches!(self, Self::Codex | Self::Grok)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, From, Into, AsRef, Display)]
#[as_ref(str)]
pub struct NativeSessionId(String);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, From, Into, AsRef, Display)]
#[as_ref(str)]
pub struct SourceId(String);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HarnessSession {
    pub harness: HarnessKind,
    pub session: NativeSessionId,
}

/// Atuin's id for an AI session, the same across harnesses and hosts.
//
// Displays as simple hex, like `HistoryId`.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Display,
    From,
    Into,
)]
#[display("{}", _0.as_simple())]
#[serde(transparent)]
pub struct AtuinSessionId(Uuid);

impl AtuinSessionId {
    /// A random UUIDv7 at `started_at`.
    #[must_use]
    pub fn mint(started_at: Timestamp) -> Self {
        let millis = u64::try_from(started_at.as_millisecond()).unwrap_or(0);
        Self(Builder::from_unix_timestamp_millis(millis, &rand::random()).into_uuid())
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        self.0.as_bytes()
    }

    /// The inclusive range of ids whose displayed form starts with `prefix`; `None` when it isn't
    /// hex or is too long.
    #[must_use]
    pub fn prefix_range(prefix: &str) -> Option<(Self, Self)> {
        if prefix.len() > 32 || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }

        let bound = |pad: char| {
            let hex: String = prefix.chars().chain(std::iter::repeat(pad)).take(32).collect();
            u128::from_str_radix(&hex, 16).ok().map(|n| Self(Uuid::from_u128(n)))
        };
        Some((bound('0')?, bound('f')?))
    }

    #[must_use]
    pub fn has_prefix(&self, prefix: &str) -> bool {
        Self::prefix_range(prefix).is_some_and(|(low, high)| (low..=high).contains(self))
    }

    /// The id as the UI shows it: its last [`Self::SHORT_LEN`] hex digits. The leading digits
    /// are the start time, shared by every session started around then; these are random.
    #[must_use]
    pub fn short(&self) -> String {
        let hex = self.to_string();
        hex[hex.len() - Self::SHORT_LEN..].to_owned()
    }

    pub const SHORT_LEN: usize = 8;

    /// The fewest hex digits a suffix takes to name an id, so a short word doesn't match one by
    /// chance.
    pub const MIN_SUFFIX_LEN: usize = 6;

    /// Whether the id's displayed form ends with `suffix`, of at least [`Self::MIN_SUFFIX_LEN`]
    /// hex digits.
    #[must_use]
    pub fn has_suffix(&self, suffix: &str) -> bool {
        Self::is_suffix(suffix) && self.to_string().ends_with(&suffix.to_ascii_lowercase())
    }

    /// Whether `suffix` is one [`Self::has_suffix`] can match.
    #[must_use]
    pub fn is_suffix(suffix: &str) -> bool {
        (Self::MIN_SUFFIX_LEN..=32).contains(&suffix.len())
            && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

impl std::str::FromStr for AtuinSessionId {
    type Err = uuid::Error;

    /// Accepts the simple or hyphenated form.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(Uuid::parse_str(s)?))
    }
}

/// Records encode these fields by position: adding, removing or reordering one needs a new
/// [record version](super::AiSessionRecord::VERSION).
#[serde_as]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TypedBuilder)]
pub struct Message {
    pub id: RecordId,
    pub session: HarnessSession,
    pub source_id: SourceId,
    #[builder(default)]
    pub parent: Option<HarnessSession>,
    /// How this session relates to [`Self::parent`]. Absent whenever the harness did not say. A
    /// kind this build does not know (a newer build's) reads as absent, rather than failing the
    /// whole record.
    #[builder(default)]
    #[serde(deserialize_with = "known_parent_kind")]
    pub parent_kind: Option<ParentKind>,
    #[builder(default)]
    pub parent_source_id: Option<SourceId>,
    #[serde_as(as = "OffsetDateTimeTuple")]
    pub timestamp: Timestamp,
    pub role: Role,
    pub content: Vec<Content>,
    #[builder(default)]
    pub cwd: Option<PathBuf>,
    #[builder(default)]
    pub git_branch: Option<String>,
    #[builder(default)]
    pub model: Option<String>,
    /// The usage this row reported, exactly as the harness reported it. Every row of one model
    /// call (see `turn_id`) may repeat or grow the same figures, and copies of a call in forked
    /// sessions repeat them again, so rows are never summed: [`Session::usage`] counts each call
    /// once.
    #[builder(default)]
    pub usage: Option<Usage>,
    #[builder(default)]
    pub stop_reason: Option<StopReason>,
    /// The session's title at capture time, denormalised onto the message so session-level metadata
    /// survives a reproject from the synced record store (records carry messages only, not the
    /// separate `Started` metadata). `None` once a title is cleared: the newest row decides.
    #[builder(default)]
    pub session_title: Option<String>,
    /// Where [`Self::session_title`] came from, so a resumed capture keeps ranking it.
    #[builder(default)]
    pub session_title_source: Option<TitleSource>,
    /// The title this row's own line set or cleared. Replayed on resume, so every source's
    /// title is known again and a cleared one can fall back to the next.
    #[builder(default)]
    pub title_change: Option<TitleChange>,
    /// The model call this row came from, unique within the harness and the same in every
    /// session a harness copies the row into. Groups the rows one response is split into, so
    /// their usage counts once.
    #[builder(default)]
    pub turn_id: Option<String>,
    /// The session's id. `None` until capture sets it, which it does before storing the row,
    /// and in rows read back from the sidecar or over the daemon's API, which keep it on the
    /// session.
    #[builder(default)]
    pub atuin_id: Option<AtuinSessionId>,
    /// The host that captured this row. Never part of the record body: the record envelope
    /// already carries it, so a reproject takes it from there and live capture from the local
    /// host. `None` for a row stored before hosts were tracked, until a reproject fills it in.
    #[builder(default)]
    #[serde(skip)]
    pub host: Option<HostId>,
    /// Who served [`Self::model`] (`openai-codex`, say), for the harnesses that reopen a session
    /// on a model by provider and model (pi, omp, opencode). Last, and left out when `None`, so a
    /// record without one is still the v2 layout; one with it is v3 (see
    /// [`AiSessionRecord::version`]).
    ///
    /// [`AiSessionRecord::version`]: super::AiSessionRecord::version
    #[builder(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

impl Message {
    /// The earliest and latest [`Self::timestamp`] stored: a day inside the years
    /// [`Timestamp`] can name, so either is still a date in any offset. A harness line can
    /// name an instant just past them (`9999-12-30T23:00:00Z` is past [`Self::LATEST`]), which
    /// capture and the sidecar hold to these.
    pub const EARLIEST: Timestamp = Timestamp::constant(Self::EARLIEST_SECOND, 0);
    pub const LATEST: Timestamp = Timestamp::constant(Self::LATEST_SECOND, 0);
    /// `-009999-01-03T00:00:00Z`, [`Self::EARLIEST`] in seconds since the Unix epoch.
    pub(crate) const EARLIEST_SECOND: i64 = -377_704_944_000;
    /// `9999-12-30T00:00:00Z`, [`Self::LATEST`] in seconds since the Unix epoch.
    pub(crate) const LATEST_SECOND: i64 = 253_402_128_000;

    /// The message's text blocks, joined with newlines.
    #[must_use]
    pub fn text(&self) -> Cow<'_, str> {
        let mut texts = self.content.iter().filter_map(|content| match content {
            Content::Text(text) => Some(text.as_str()),
            _ => None,
        });
        let Some(first) = texts.next() else {
            return Cow::Borrowed("");
        };
        let mut rest = texts.peekable();
        if rest.peek().is_none() {
            return Cow::Borrowed(first);
        }
        let mut joined = first.to_owned();
        for text in rest {
            joined.push('\n');
            joined.push_str(text);
        }
        Cow::Owned(joined)
    }

    /// Whether the row only sets or clears its session's title, from a line its harness gave no
    /// id. Capture and the sidecar keep no such row when the title it sets is the one its source
    /// already has.
    ///
    /// Never true of a row whose harness chains its rows (see [`HarnessKind::chains_rows`]), since
    /// the next row names it as its parent.
    #[must_use]
    pub fn is_bare_title(&self) -> bool {
        self.title_change.is_some()
            && self.source_id.as_ref().starts_with(SYNTHETIC)
            && !self.session.harness.chains_rows()
            && self.content.is_empty()
            && self.parent_source_id.is_none()
            && self.turn_id.is_none()
            && self.usage.is_none()
            && self.stop_reason.is_none()
            && self.model.is_none()
            && self.provider.is_none()
            && self.cwd.is_none()
            && self.git_branch.is_none()
    }
}

/// [`Message::parent_kind`] as a record holds it: `None` for a kind this build does not know,
/// so a newer build can add kinds without its records failing to decode here.
fn known_parent_kind<'de, D>(deserializer: D) -> Result<Option<ParentKind>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::IntoDeserializer;
    use serde::de::value::{Error, StringDeserializer};

    // Parse the name with `ParentKind`'s own `Deserialize`, so a new variant is known here
    // without listing it twice.
    Ok(Option::<String>::deserialize(deserializer)?.and_then(|name| {
        let name: StringDeserializer<Error> = name.into_deserializer();
        ParentKind::deserialize(name).ok()
    }))
}

impl From<Message> for RehydrateMessage {
    fn from(m: Message) -> Self {
        Self {
            source_id: m.source_id.into(),
            parent_source_id: m.parent_source_id.map(Into::into),
            timestamp: m.timestamp,
            role: m.role,
            content: m.content,
            model: m.model,
            provider: m.provider,
            usage: m.usage,
            stop_reason: m.stop_reason,
            turn_id: m.turn_id,
            cwd: m.cwd,
            git_branch: m.git_branch,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TypedBuilder)]
pub struct Session {
    pub handle: HarnessSession,
    #[builder(default)]
    pub parent: Option<HarnessSession>,
    /// How this session relates to [`Self::parent`], when known.
    #[builder(default)]
    pub parent_kind: Option<ParentKind>,
    #[builder(default)]
    pub cwd: Option<PathBuf>,
    #[builder(default)]
    pub git_branch: Option<String>,
    #[builder(default)]
    pub model: Option<String>,
    pub started_at: Timestamp,
    pub updated_at: Timestamp,
    #[builder(default)]
    pub message_count: u64,
    /// Usage attributed to this session: each model call counted once across every session
    /// holding a copy of it, at the most its rows reported, and owned by the earliest-started
    /// session holding it that does not descend from another. A call whose id capture derived
    /// from content, not one its harness gave it, is only shared within a group (the sessions
    /// under one [`Self::root`]): sessions in different groups holding the same such id each
    /// count their own.
    pub usage: Usage,
    #[builder(default)]
    pub title: Option<String>,
    /// Where [`Self::title`] came from.
    #[builder(default)]
    pub title_source: Option<TitleSource>,
    #[builder(default)]
    pub preview: Option<String>,
    /// The session's most recent assistant reply, clipped: how it ended, or where it is now.
    #[builder(default)]
    pub last_reply: Option<String>,
    /// The host that captured the session (its first row's). `None` until known.
    #[builder(default)]
    pub host: Option<HostId>,
    /// The top-most stored ancestor this session is grouped under, following parent links (else
    /// [`Self::copy_of`]); `None` when it is a root itself. A session whose parent is not stored
    /// is a root until the parent arrives.
    #[builder(default)]
    pub root: Option<HarnessSession>,
    /// For a session with no parent, the session it was copied from, inferred from the model
    /// calls they share: the harness named none (a Claude Code `--fork-session`, or a `--resume`
    /// it turned into a fork). Always of the same harness.
    #[builder(default)]
    #[serde(default)]
    pub copy_of: Option<HarnessSession>,
    /// How many sessions are grouped under this one. Only counted by roots-only queries (see
    /// [`SessionFilter::roots_only`]); 0 elsewhere.
    #[builder(default)]
    pub child_count: u64,
    /// The newest `updated_at` across this session and the sessions grouped under it, which is
    /// what roots-only queries order by. Only set by roots-only queries.
    #[builder(default)]
    pub group_updated_at: Option<Timestamp>,
    #[builder(default)]
    pub atuin_id: AtuinSessionId,
    /// The atuin id of [`Self::parent`], resolved when read: `None` while the parent is not
    /// stored. Links are stored as the harness gave them, so this is never recorded.
    #[builder(default)]
    #[serde(default)]
    pub parent_atuin_id: Option<AtuinSessionId>,
    /// The atuin id of [`Self::root`], resolved when read like [`Self::parent_atuin_id`].
    #[builder(default)]
    #[serde(default)]
    pub root_atuin_id: Option<AtuinSessionId>,
    /// The atuin ids of the stored sessions naming this one their [`Self::parent`], resolved
    /// when read, oldest first.
    #[builder(default)]
    #[serde(default)]
    pub child_atuin_ids: Vec<AtuinSessionId>,
}

impl Session {
    #[must_use]
    pub fn sharing(&self) -> &HarnessSession {
        // A subagent has no share of its own: its parent's decides who can open it.
        match (&self.parent, self.parent_kind) {
            (Some(parent), Some(ParentKind::Subagent)) => parent,
            _ => &self.handle,
        }
    }

    /// This session and its `messages` (in transcript order), as its harness can write them back
    /// out to be resumed in `cwd` (see [`atuin_common::harnesstools::Harness::rehydrate`]).
    #[must_use]
    pub fn rehydrate(
        &self,
        messages: impl IntoIterator<Item = Message>,
        cwd: PathBuf,
    ) -> RehydrateSession {
        RehydrateSession {
            id: self.handle.session.to_string(),
            title: self.title.clone(),
            cwd,
            original_cwd: self.cwd.clone(),
            git_branch: self.git_branch.clone(),
            model: self.model.clone(),
            started_at: self.started_at,
            messages: parent_order(messages.into_iter().map(RehydrateMessage::from).collect()),
            fork_of: None,
        }
    }

    /// Whether this session is a root: no stored ancestor.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.root.is_none()
    }

    /// The session this one is grouped under: its [root](Self::root), else itself.
    #[must_use]
    pub fn group(&self) -> &HarnessSession {
        self.root.as_ref().unwrap_or(&self.handle)
    }

    /// How this session relates to its parent: the [`Self::parent_kind`] capture recorded. A
    /// parentless copy of another session ([`Self::copy_of`]) is a [fork](ParentKind::Fork) of
    /// it.
    ///
    /// `None` for a session with no parent (and not a copy), and for a child of a kind this build
    /// does not know (a newer build's). Only forks and continuations count toward a group's
    /// [`Self::child_count`]: subagents are fragments of their parent's work, and so are taken to
    /// be the children of unknown kind.
    #[must_use]
    pub fn inferred_parent_kind(&self) -> Option<ParentKind> {
        match &self.parent {
            Some(_) => self.parent_kind,
            None => self.copy_of.as_ref().map(|_| ParentKind::Fork),
        }
    }
}

/// What the person typed to an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserPrompt {
    pub timestamp: Timestamp,
    /// The text blocks of the prompt, one per line.
    pub text: String,
    /// Whether the prompt is initial: no assistant message comes before it in its session. A fork's
    /// first new prompt follows the assistant messages that the fork copied, so it isn't initial.
    pub initial: bool,
}

/// The tool calls and results of a message, read without the rest of its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolTraffic {
    pub session: HarnessSession,
    pub timestamp: Timestamp,
    /// The directory that the message was written in.
    pub cwd: Option<String>,
    pub blocks: Vec<ToolBlock>,
}

/// A tool call or the outcome of one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolBlock {
    Use(ToolUse),
    /// A tool result that reports an error, without its output.
    Result(ToolOutcome),
}

/// Whether a tool call failed.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ToolOutcome {
    pub call: ToolCallId,
    pub error: bool,
}

/// A content block that [`ToolBlock`] keeps, or nothing for any other block.
pub(super) struct MaybeToolBlock(pub Option<ToolBlock>);

impl<'de> Deserialize<'de> for MaybeToolBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BlockVisitor;

        impl<'de> Visitor<'de> for BlockVisitor {
            type Value = MaybeToolBlock;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a content block")
            }

            fn visit_str<E: de::Error>(self, _kind: &str) -> Result<MaybeToolBlock, E> {
                Ok(MaybeToolBlock(None))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<MaybeToolBlock, A::Error> {
                let Some(kind) = map.next_key::<std::borrow::Cow<str>>()? else {
                    return Ok(MaybeToolBlock(None));
                };
                let block = match &*kind {
                    "ToolUse" => Some(ToolBlock::Use(map.next_value()?)),
                    "ToolResult" => Some(ToolBlock::Result(map.next_value()?)),
                    _ => {
                        map.next_value::<de::IgnoredAny>()?;
                        None
                    }
                };
                map.next_key::<de::IgnoredAny>()?;
                Ok(MaybeToolBlock(block))
            }
        }

        deserializer.deserialize_any(BlockVisitor)
    }
}

/// Who a message is from, as a search's [`SessionFilter::roles`] tells them apart: tool output
/// is [`Self::Tool`] whatever its envelope role, and whatever is neither the person, the model
/// nor a tool was written by the harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MessageRole {
    User,
    Assistant,
    Tool,
    Harness,
}

impl MessageRole {
    #[must_use]
    pub fn of(role: &Role, content: &[Content]) -> Self {
        if is_tool_output(content) {
            return Self::Tool;
        }
        match role {
            Role::User => Self::User,
            Role::Assistant => Self::Assistant,
            Role::Tool => Self::Tool,
            Role::System | Role::Other(_) => Self::Harness,
        }
    }
}

/// The kinds of content block a message holds, as a bit set: stored with each message so queries
/// can classify it (see [`MessageRole`]) without decoding its content.
///
/// The bits are stored, so never renumber or reuse one: a new kind of block takes the next free
/// bit (there are 63), and needs a sidecar migration that rebuilds the projection, as
/// `0002_message_blocks.sql` does, so rows stored before it get the bit too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, From, Into)]
pub struct ContentBlocks(pub i64);

impl ContentBlocks {
    pub const TEXT: i64 = 1;
    pub const REASONING: i64 = 1 << 1;
    pub const TOOL_USE: i64 = 1 << 2;
    pub const TOOL_RESULT: i64 = 1 << 3;
    /// A tool result that reported an error; always with [`Self::TOOL_RESULT`].
    pub const TOOL_ERROR: i64 = 1 << 4;
    pub const PATCH: i64 = 1 << 5;
    pub const SUMMARY: i64 = 1 << 6;
    pub const ERROR: i64 = 1 << 7;
    pub const OTHER: i64 = 1 << 8;
    pub const REASONING_SUMMARY: i64 = 1 << 9;
    /// A block of a kind that this build doesn't know, which is a [`Content::Unknown`]. No
    /// migration gave this bit to rows stored before it. None of those rows could hold such a
    /// block, because older builds skipped the whole record.
    pub const UNKNOWN: i64 = 1 << 10;
    /// What tool output holds: anything else makes a message more than tool output.
    pub const TOOL_OUTPUT: i64 = Self::TOOL_RESULT | Self::TOOL_ERROR | Self::PATCH;

    #[must_use]
    pub fn of(content: &[Content]) -> Self {
        Self(content.iter().fold(0, |bits, block| {
            bits | match block {
                Content::Text(_) => Self::TEXT,
                Content::Reasoning(_) => Self::REASONING,
                Content::ToolUse(_) => Self::TOOL_USE,
                Content::ToolResult(result) if result.error => Self::TOOL_RESULT | Self::TOOL_ERROR,
                Content::ToolResult(_) => Self::TOOL_RESULT,
                Content::Patch(_) => Self::PATCH,
                Content::Summary(_) => Self::SUMMARY,
                Content::Error(_) => Self::ERROR,
                Content::Other(_) => Self::OTHER,
                Content::ReasoningSummary { .. } => Self::REASONING_SUMMARY,
                Content::Unknown(_) => Self::UNKNOWN,
            }
        }))
    }

    /// [`is_tool_output`], from the blocks alone.
    #[must_use]
    pub const fn is_tool_output(self) -> bool {
        self.0 != 0 && self.0 & !Self::TOOL_OUTPUT == 0
    }
}

/// Which sessions a listing or search returns. An absent field is not a filter; every present
/// one must hold.
///
/// Filters apply to each session on its own. With [`Self::roots_only`], a group is returned
/// (as its root) when any of its sessions passes, so a subagent's model or a fork's branch still
/// finds the group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionFilter {
    /// Captured on this host.
    pub host: Option<HostId>,
    /// With [`Self::host`], also keep sessions with no recorded host, captured before hosts were
    /// tracked and not yet backfilled. Those can only be this host's, so set it when `host` is
    /// this one.
    pub or_unrecorded: bool,
    /// Working directory at or under this path (a workspace or git root).
    pub workspace: Option<PathBuf>,
    /// Working directory exactly this path.
    pub directory: Option<PathBuf>,
    /// On this git branch, exactly.
    pub branch: Option<String>,
    pub harness: Option<HarnessKind>,
    /// Model name containing this, ignoring ASCII case (`opus` finds `claude-opus-4-5`).
    pub model: Option<String>,
    /// Return only roots, each carrying its [`Session::child_count`], with the sessions grouped
    /// under it counting toward it: in a search, a child's match is its root's.
    pub roots_only: bool,
    /// Leave out subagents (and children of unknown kind, read as subagents): with
    /// [`Self::roots_only`], their matches no longer count toward their root.
    pub exclude_subagents: bool,
    /// Only sessions with a message from one of these roles (any, when empty); in a search, only
    /// such messages match.
    pub roles: Vec<MessageRole>,
    /// Active at or after this time (its `updated_at`).
    pub updated_since: Option<Timestamp>,
}

/// What a search looks for, and how it matches a message.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SearchTerms {
    /// Every term, each as whole words (`app` finds `app`, not `apple`). A term of several words
    /// is a phrase: they must appear together, in that order.
    All(Vec<String>),
    /// A line being typed (search as you type): [`Self::All`] over its whitespace-separated
    /// words, the last also matching as a prefix unless the line ends in whitespace (see
    /// [`atuin_common::db::sqlite::fts::prefix_match_expression`]).
    Typed(String),
    /// Any term, each as a prefix: the fallback when no message holds every term (see
    /// [`atuin_common::db::sqlite::fts::match_any_expression`]).
    Any(Vec<String>),
}

/// What a session's preview shows, read without the content of every message (see
/// [`crate::ai_session::AiSessionDatabase::preview_parts`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewParts {
    /// The content of the first user message.
    pub first_user: Option<Vec<Content>>,
    /// The content of the last assistant message with conversation text (text or a summary),
    /// skipping those holding only tool calls or reasoning.
    pub last_assistant: Option<Vec<Content>>,
}

#[derive(Clone, Debug)]
pub struct SessionMatch {
    pub session: Session,
    /// `session`'s title, with the query's matches highlighted when the best-matching message is
    /// `session`'s own; plain when it is in [`Self::matched`].
    pub title: HighlightedString,
    /// A snippet of the best-matching message, with the query's matches highlighted.
    pub preview: HighlightedString,
    /// Position of the best-matching message within the session holding it (`session`, or
    /// [`Self::matched`]), in transcript order.
    pub message_index: u64,
    /// The session holding the best-matching message, when it is not `session`: with
    /// [`SessionFilter::roots_only`], a session grouped under the root returned.
    pub matched: Option<MatchedSession>,
    pub score: f64,
}

/// The session in a group that holds a [`SessionMatch`]'s best-matching message, when that is not
/// the group's root.
#[derive(Clone, Debug)]
pub struct MatchedSession {
    pub handle: HarnessSession,
    /// Its title, with the query's matches highlighted.
    pub title: HighlightedString,
}

#[cfg(test)]
mod tests {
    use atuin_common::harnesstools::session::UnknownBlock;
    use atuin_domain::record::RecordVersion;
    use rstest::rstest;

    use super::*;
    use crate::ai_session::{AiSessionRecord, DecodeError};

    /// Every kind with harness tools maps back to itself; the rest have none to resume with.
    #[rstest]
    #[case::claude(HarnessKind::ClaudeCode, true)]
    #[case::codex(HarnessKind::Codex, true)]
    #[case::opencode(HarnessKind::Opencode, true)]
    #[case::pi(HarnessKind::Pi, true)]
    #[case::copilot(HarnessKind::Copilot, true)]
    #[case::kiro(HarnessKind::Kiro, true)]
    #[case::hermes(HarnessKind::Hermes, true)]
    #[case::vibe(HarnessKind::Vibe, true)]
    #[case::antigravity(HarnessKind::Antigravity, true)]
    #[case::unknown(HarnessKind::Unknown, false)]
    fn a_kind_has_harness_tools_only_when_atuin_knows_the_harness(
        #[case] kind: HarnessKind,
        #[case] resumable: bool,
    ) {
        let harness = kind.harness();
        assert_eq!(harness.is_some(), resumable);
        if let Some(harness) = harness {
            assert_eq!(HarnessKind::from(&harness), kind);
        }
    }

    fn record_message() -> Message {
        Message::builder()
            .id(RecordId(Uuid::from_u128(1)))
            .session(HarnessSession {
                harness: HarnessKind::ClaudeCode,
                session: NativeSessionId::from("s".to_owned()),
            })
            .source_id(SourceId::from("x".to_owned()))
            .timestamp(Timestamp::UNIX_EPOCH)
            .role(Role::User)
            .content(vec![Content::Text("hi".to_owned())])
            .turn_id(Some("t".to_owned()))
            .atuin_id(Some(AtuinSessionId::from(Uuid::from_u128(2))))
            .build()
    }

    /// A message's text joins its text blocks with newlines, and borrows a single block.
    #[rstest]
    #[case::one_block(vec![Content::Text("hi".to_owned())], Cow::Borrowed("hi"))]
    #[case::two_blocks(
        vec![Content::Text("first".to_owned()), Content::Text("second".to_owned())],
        Cow::Owned("first\nsecond".to_owned())
    )]
    #[case::other_blocks_left_out(
        vec![
            Content::Reasoning("hmm".to_owned()),
            Content::Text("asked".to_owned()),
            Content::Summary("summed up".to_owned()),
        ],
        Cow::Borrowed("asked")
    )]
    #[case::no_text(vec![Content::Reasoning("hmm".to_owned())], Cow::Borrowed(""))]
    fn text_joins_the_text_blocks(
        #[case] content: Vec<Content>,
        #[case] expected: Cow<'static, str>,
    ) {
        let message = Message {
            content,
            ..record_message()
        };
        let text = message.text();
        assert_eq!(text, expected);
        assert_eq!(matches!(text, Cow::Borrowed(_)), matches!(expected, Cow::Borrowed(_)));
    }

    /// Changing `Message`'s fields breaks v1 and v2 records: bump the record version instead.
    #[rstest]
    fn the_v2_layout_is_pinned() {
        let record = AiSessionRecord::Message(record_message()).serialize();
        let (kind, body) = record.split_first().unwrap();
        let mut body = zstd::stream::decode_all(body).unwrap();
        body.insert(0, *kind);
        assert_eq!(hex(&body), V1_LAYOUT);
    }

    /// A record written before [`Message::provider`] reads back without one.
    #[rstest]
    fn a_v2_record_reads_without_a_provider() {
        let bytes: Vec<u8> = (0..V1_LAYOUT.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&V1_LAYOUT[i..i + 2], 16).unwrap())
            .collect();
        let (kind, body) = bytes.split_first().unwrap();
        let mut record = vec![*kind];
        record.extend(zstd::bulk::compress(body, 0).unwrap());

        let AiSessionRecord::Message(read) =
            AiSessionRecord::deserialize(&record, &RecordVersion::V2).unwrap();
        assert_eq!(read, record_message());
    }

    #[rstest]
    fn a_v0_record_is_no_longer_read() {
        let record = AiSessionRecord::Message(record_message()).serialize();
        let err = AiSessionRecord::deserialize(&record, &RecordVersion::V0).unwrap_err();
        assert!(matches!(err, DecodeError::Retired(RecordVersion::V0)));
    }

    /// A message v2 readers can't decode (naming omp, or with a provider) is written as v3, one v3
    /// readers can't (naming Grok) as v4, one v4 readers can't (naming Amp, Kiro or Hermes) as v5, and
    /// each reads back.
    #[rstest]
    #[case::pi(HarnessKind::Pi, None, None, RecordVersion::V2)]
    #[case::omp(HarnessKind::Omp, None, None, RecordVersion::V3)]
    #[case::continued_from_omp(HarnessKind::Pi, Some(HarnessKind::Omp), None, RecordVersion::V3)]
    #[case::with_a_provider(HarnessKind::Omp, None, Some("openai-codex"), RecordVersion::V3)]
    #[case::grok(HarnessKind::Grok, None, None, RecordVersion::V4)]
    #[case::continued_from_grok(HarnessKind::Pi, Some(HarnessKind::Grok), None, RecordVersion::V4)]
    #[case::amp(HarnessKind::Amp, None, None, RecordVersion::V5)]
    #[case::continued_from_amp(HarnessKind::Pi, Some(HarnessKind::Amp), None, RecordVersion::V5)]
    #[case::kiro(HarnessKind::Kiro, None, None, RecordVersion::V5)]
    #[case::continued_from_kiro(HarnessKind::Pi, Some(HarnessKind::Kiro), None, RecordVersion::V5)]
    #[case::hermes(HarnessKind::Hermes, None, None, RecordVersion::V5)]
    #[case::grok_continued_from_amp(
        HarnessKind::Grok,
        Some(HarnessKind::Amp),
        None,
        RecordVersion::V5
    )]
    fn newer_harnesses_have_newer_versions(
        #[case] harness: HarnessKind,
        #[case] parent: Option<HarnessKind>,
        #[case] provider: Option<&str>,
        #[case] want: RecordVersion,
    ) {
        let handle = |harness| HarnessSession {
            harness,
            session: NativeSessionId::from("s".to_owned()),
        };
        let mut msg = record_message();
        msg.session = handle(harness);
        msg.parent = parent.map(handle);
        msg.provider = provider.map(str::to_owned);
        let record = AiSessionRecord::Message(msg.clone());

        assert_eq!(record.version(), want);
        let AiSessionRecord::Message(read) =
            AiSessionRecord::deserialize(&record.serialize(), &want).unwrap();
        assert_eq!(read, msg);
    }

    /// A record naming a harness this build doesn't know (one a newer build added) reads as
    /// [`HarnessKind::Unknown`], rather than failing to decode and being skipped for good.
    #[rstest]
    fn an_unknown_harness_reads_as_unknown() {
        let mut msg = record_message();
        msg.session.harness = HarnessKind::Amp;
        let body = rmp_serde::to_vec(&msg).unwrap();
        // The harness's name, as msgpack writes a short string.
        let (amp, zed) = (b"\xa3Amp".as_slice(), b"\xa3Zed".as_slice());
        let at = body.windows(amp.len()).position(|w| w == amp).unwrap();
        let renamed = [&body[..at], zed, &body[at + amp.len()..]].concat();
        let read: Message = rmp_serde::from_slice(&renamed).unwrap();
        assert_eq!(read.session.harness, HarnessKind::Unknown);
    }

    /// A newer build's v6 record can hold a block of a kind that this build doesn't know. The
    /// record reads with that block as [`Content::Unknown`], beside the blocks that this build
    /// knows. Before v6, the record failed to decode and was skipped for good.
    #[rstest]
    fn a_block_of_an_unknown_kind_reads_as_unknown() {
        let mut msg = record_message();
        msg.content.push(Content::Summary("so far".to_owned()));
        let body = rmp_serde::to_vec(&msg).unwrap();
        // The block's kind as msgpack writes a short string. The new name is a kind that this
        // build doesn't know.
        let (known, newer) = (b"\xa7Summary".as_slice(), b"\xa7Shelved".as_slice());
        let at = body.windows(known.len()).position(|w| w == known).unwrap();
        let renamed = [&body[..at], newer, &body[at + known.len()..]].concat();
        let mut record = vec![0];
        record.extend(zstd::bulk::compress(&renamed, 3).unwrap());

        let AiSessionRecord::Message(read) =
            AiSessionRecord::deserialize(&record, &RecordVersion::V6).unwrap();

        assert_eq!(read.content[..read.content.len() - 1], msg.content[..msg.content.len() - 1]);
        assert_eq!(
            read.content.last(),
            Some(&Content::Unknown(UnknownBlock {
                kind: "Shelved".to_owned(),
                value: Some(serde_json::json!("so far")),
            }))
        );
    }

    #[rstest]
    fn an_unknown_version_is_refused() {
        let record = AiSessionRecord::Message(record_message()).serialize();
        let version = RecordVersion::Other("v7".to_owned());
        let err = AiSessionRecord::deserialize(&record, &version).unwrap_err();
        assert!(matches!(err, DecodeError::UnknownVersion(v) if v == version));
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    const V1_LAYOUT: &str = "00dc0013c4100000000000000000000000000000000192aa436c61756465436f6465a173a178\
                             c0c0c099cd07b20100000000000000a4557365729181a454657874a26869c0c0c0c0c0c0c0\
                             c0a174c41000000000000000000000000000000002";

    fn kinded(kind: Option<ParentKind>) -> Message {
        let session = HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from("s".to_owned()),
        };
        Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(session.clone())
            .source_id(SourceId::from("x".to_owned()))
            .parent(Some(session))
            .parent_kind(kind)
            .timestamp(Timestamp::UNIX_EPOCH)
            .role(Role::User)
            .content(vec![])
            .build()
    }

    /// Every kind round-trips through a record.
    #[rstest]
    #[case::none(None)]
    #[case::subagent(Some(ParentKind::Subagent))]
    #[case::fork(Some(ParentKind::Fork))]
    #[case::continuation(Some(ParentKind::Continuation))]
    fn a_parent_kind_round_trips(#[case] kind: Option<ParentKind>) {
        let record = crate::ai_session::AiSessionRecord::Message(kinded(kind)).serialize();
        let crate::ai_session::AiSessionRecord::Message(back) =
            crate::ai_session::AiSessionRecord::deserialize(&record, &AiSessionRecord::VERSION)
                .unwrap();
        assert_eq!(back.parent_kind, kind);
    }

    /// A kind this build does not know (a newer build's) reads as no kind: the rest of the record
    /// still decodes.
    #[rstest]
    fn an_unknown_parent_kind_reads_as_none() {
        let msg = kinded(Some(ParentKind::Fork));
        let body = rmp_serde::to_vec(&msg).unwrap();
        let (known, newer) =
            (rmp_serde::to_vec("Fork").unwrap(), rmp_serde::to_vec("Handoff").unwrap());
        let at = body.windows(known.len()).position(|w| w == known).unwrap();
        let written = [&body[..at], &newer, &body[at + known.len()..]].concat();

        let back: Message = rmp_serde::from_slice(&written).unwrap();
        assert_eq!(back, Message {
            parent_kind: None,
            ..msg
        });
    }

    /// A recorded kind is the session's kind, whatever its harness and id.
    #[rstest]
    #[case::codex_subagent(HarnessKind::Codex, "s", ParentKind::Subagent)]
    #[case::codex_fork(HarnessKind::Codex, "s", ParentKind::Fork)]
    #[case::opencode_fork(HarnessKind::Opencode, "ses_1", ParentKind::Fork)]
    #[case::claude_fork_named_like_an_agent(HarnessKind::ClaudeCode, "agent-a1", ParentKind::Fork)]
    #[case::pi_continuation(HarnessKind::Pi, "s", ParentKind::Continuation)]
    fn a_recorded_kind_decides(
        #[case] harness: HarnessKind,
        #[case] id: &str,
        #[case] kind: ParentKind,
    ) {
        let handle = |id: &str| HarnessSession {
            harness,
            session: NativeSessionId::from(id.to_owned()),
        };
        let session = Session::builder()
            .handle(handle(id))
            .parent(Some(handle("parent")))
            .parent_kind(Some(kind))
            .started_at(Timestamp::UNIX_EPOCH)
            .updated_at(Timestamp::UNIX_EPOCH)
            .usage(Usage::default())
            .build();
        assert_eq!(session.inferred_parent_kind(), Some(kind));
    }

    /// A parentless session copied from another (a Claude Code `--fork-session`) is its fork.
    #[rstest]
    fn a_copied_session_is_a_fork() {
        let handle = |id: &str| HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from(id.to_owned()),
        };
        let session = Session::builder()
            .handle(handle("copy"))
            .copy_of(Some(handle("original")))
            .started_at(Timestamp::UNIX_EPOCH)
            .updated_at(Timestamp::UNIX_EPOCH)
            .usage(Usage::default())
            .build();
        assert_eq!(session.inferred_parent_kind(), Some(ParentKind::Fork));
    }

    #[rstest]
    fn harness_kind_covers_every_known_harness() {
        for harness in AnyHarness::all() {
            assert_ne!(HarnessKind::from(harness), HarnessKind::Unknown);
        }
    }

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millisecond(millis).unwrap()
    }

    fn millis_of(id: AtuinSessionId) -> i64 {
        i64::try_from(Uuid::from(id).as_u128() >> 80).unwrap()
    }

    #[rstest]
    fn a_minted_id_is_a_fresh_v7_at_the_start() {
        let (a, b) = (AtuinSessionId::mint(at(1_234)), AtuinSessionId::mint(at(1_234)));
        assert_ne!(a, b);
        assert_eq!(millis_of(a), 1_234);
        assert_eq!(Uuid::from(a).get_version(), Some(uuid::Version::SortRand));
        assert_eq!(Uuid::from(a).get_variant(), uuid::Variant::RFC4122);
    }

    #[rstest]
    #[case::empty("", true)]
    #[case::odd_length("01a0d147e", true)]
    #[case::upper("01A0D147E7", true)]
    #[case::whole("01a0d147e7457ae280000123456789ab", true)]
    #[case::other("01a0d148", false)]
    #[case::hyphenated("01a0d147-e7", false)]
    #[case::too_long("01a0d147e7457ae280000123456789ab0", false)]
    fn a_prefix_names_the_ids_it_starts(#[case] prefix: &str, #[case] matches: bool) {
        let id: AtuinSessionId = "01a0d147-e745-7ae2-8000-0123456789ab".parse().unwrap();
        assert_eq!(id.to_string(), "01a0d147e7457ae280000123456789ab");
        assert_eq!(id.has_prefix(prefix), matches);
    }

    #[rstest]
    #[case::short("456789ab", true)]
    #[case::shortest("6789ab", true)]
    #[case::upper("6789AB", true)]
    #[case::whole("01a0d147e7457ae280000123456789ab", true)]
    #[case::too_short("789ab", false)]
    #[case::other("6789ac", false)]
    #[case::not_hex("6789ag", false)]
    fn a_suffix_names_the_ids_it_ends(#[case] suffix: &str, #[case] matches: bool) {
        let id: AtuinSessionId = "01a0d147-e745-7ae2-8000-0123456789ab".parse().unwrap();
        assert_eq!(id.short(), "456789ab");
        assert_eq!(id.has_suffix(suffix), matches);
    }
}
