use std::sync::LazyLock;

use atuin_common::filter::OrFilter;
use atuin_common::rmp::decode::{self, Bytes, DecodeError};
use atuin_common::rmp::encode::{self, ByteBuf, EncodeError};
use atuin_common::secrets::contains_secret;
use atuin_common::string::NonNulStr;
use atuin_common::time::TimestampExt;
use atuin_common::utils::{normalize_optional_string, uuid_v7};
use atuin_domain::record::{CmdOrigin, DecryptedData, RecordVersion, UNKNOWN_USER};
use easy_cast::Conv;
use eyre::Result;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror;
use uuid::Uuid;

use crate::settings::Settings;

pub(crate) mod builder;
pub mod capture;
pub mod live_changes;
pub mod store;

pub use builder::HistoryImported;
pub use capture::CommandCapture;

/// Known AI agent author values. Used by [`History::is_agent`] to guess who ran a command when the
/// entry does not state it, and so when matching against [`AuthorPattern::AllAgent`] and
/// [`AuthorPattern::AllUser`].
pub const KNOWN_AGENTS: &[&str] = &[
    "amp",
    "antigravity",
    "claude-code",
    "codex",
    "copilot",
    "grok",
    "hermes",
    "kiro",
    "omp",
    "opencode",
    "pi",
    "vibe",
];

/// The spelling of [`AuthorPattern::AllUser`] on the command line and in the MCP tool schema.
pub const AUTHOR_FILTER_ALL_USER: &str = "$all-user";

/// The spelling of [`AuthorPattern::AllAgent`] on the command line and in the MCP tool schema.
pub const AUTHOR_FILTER_ALL_AGENT: &str = "$all-agent";

#[must_use]
pub fn is_known_agent(author: &str) -> bool {
    KNOWN_AGENTS.contains(&author)
}

/// Who wrote a history entry, as declared by whatever captured it.
///
/// This is stored as a small integer, both on the wire and in the database, and is optional: an
/// entry captured before this field existed, or by an integration that does not set it, has no
/// kind, and [`History::is_agent`] falls back to inspecting the author name.
///
/// [`History::decode_record`] rejects a kind that this build doesn't recognize, because storing the
/// record without that kind would drop the kind when the record is uploaded again.
#[derive(
    Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, clap::ValueEnum, strum_macros::FromRepr,
)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum AuthorKind {
    /// A human ran this command.
    User = 1,
    /// An AI agent ran this command.
    Agent = 2,
}

impl AuthorKind {
    /// Every recognised kind. The SQL author filter derives its recognised-value list from this,
    /// so it stays in lockstep with [`Self::from_repr`] (a test pins the two together).
    pub const VARIANTS: [Self; 2] = [Self::User, Self::Agent];

    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// The kind stated by the invoking integration's environment (`ATUIN_HISTORY_AUTHOR_KIND`).
    #[must_use]
    pub fn probe_current() -> Option<Self> {
        let value = atuin_common::env::var(HISTORY_AUTHOR_KIND_ENV).ok()?;
        clap::ValueEnum::from_str(&value, true).ok()
    }
}

/// An element of an author filter.
///
/// In addition to a plain string, this type can also be the special pattern `AllUser` or
/// `AllAgent`, which matches agent-run commands or everything that is not one.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum AuthorPattern {
    /// Matches every entry that is not an agent's (see [`History::is_agent`]).
    AllUser,
    /// Matches every entry that is an agent's (see [`History::is_agent`]).
    AllAgent,
    /// Matches exactly one author name.
    Name(String),
}

impl From<String> for AuthorPattern {
    fn from(value: String) -> Self {
        match value.as_str() {
            AUTHOR_FILTER_ALL_USER => Self::AllUser,
            AUTHOR_FILTER_ALL_AGENT => Self::AllAgent,
            _ => Self::Name(value),
        }
    }
}

impl From<&str> for AuthorPattern {
    fn from(value: &str) -> Self {
        match value {
            AUTHOR_FILTER_ALL_USER => Self::AllUser,
            AUTHOR_FILTER_ALL_AGENT => Self::AllAgent,
            _ => Self::Name(value.to_owned()),
        }
    }
}

/// An author filter that only allows non-agent commands (i.e., [`AuthorPattern::AllUser`]).
///
/// This function uses a [`LazyLock`] to avoid building the filter every time.
pub fn all_user_author_filter() -> OrFilter<&'static [AuthorPattern]> {
    static FILTER: LazyLock<OrFilter<Vec<AuthorPattern>>> = LazyLock::new(|| {
        OrFilter::from_list(vec![AuthorPattern::AllUser]).expect("the vector is not empty")
    });
    FILTER.as_slice_filter()
}

/// An author filter that only allows agent commands (i.e., [`AuthorPattern::AllAgent`]).
pub fn all_agent_author_filter() -> OrFilter<&'static [AuthorPattern]> {
    static FILTER: LazyLock<OrFilter<Vec<AuthorPattern>>> = LazyLock::new(|| {
        OrFilter::from_list(vec![AuthorPattern::AllAgent]).expect("the vector is not empty")
    });
    FILTER.as_slice_filter()
}

const HISTORY_AUTHOR_ENV: &str = "ATUIN_HISTORY_AUTHOR";
const HISTORY_AUTHOR_KIND_ENV: &str = "ATUIN_HISTORY_AUTHOR_KIND";
const HISTORY_INTENT_ENV: &str = "ATUIN_HISTORY_INTENT";

/// The author identity exported by the invoking integration (`ATUIN_HISTORY_AUTHOR`).
#[must_use]
pub fn probe_author() -> Option<String> {
    normalize_optional_string(atuin_common::env::var(HISTORY_AUTHOR_ENV).ok())
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, derive_more::Display)]
#[display("{}", self.name())]
#[repr(u16)]
pub enum Version {
    Zero = 0,
    One = 1,
    Two = 2,
}

impl Version {
    pub const VARIANTS: [Self; 3] = [Self::Zero, Self::One, Self::Two];
    pub const LATEST: Self = Self::Two;

    #[must_use]
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "v0" => Some(Self::Zero),
            "v1" => Some(Self::One),
            "v2" => Some(Self::Two),
            _ => None,
        }
    }

    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Zero => "v0",
            Self::One => "v1",
            Self::Two => "v2",
        }
    }

    /// Returns the [`RecordVersion`] that corresponds to this history version.
    #[must_use]
    pub const fn record_version(&self) -> RecordVersion {
        match self {
            Self::Zero => RecordVersion::V0,
            Self::One => RecordVersion::V1,
            Self::Two => RecordVersion::V2,
        }
    }

    #[must_use]
    pub const fn as_int(&self) -> u16 {
        *self as u16
    }

    #[must_use]
    pub fn min_fields(&self) -> u32 {
        match self {
            Self::Zero => 9,
            Self::One => 10,
            Self::Two => 12,
        }
    }

    #[must_use]
    pub fn max_fields(&self) -> Option<u32> {
        match self {
            Self::Zero => Some(9),
            Self::One => Some(11),
            Self::Two => None,
        }
    }
}

/// Number of fields [`History::encode_record`] writes.
///
/// This is deliberately not [`Version::min_fields`]: fields appended to the latest version grow
/// this count, while `min_fields` stays at the 12 fields V2 launched with so that entries written
/// before the new fields existed still decode.
const LATEST_SERIALIZED_FIELDS: u32 = 13;

/// A V2 record contains `author_kind` iff it has at least this many fields.
///
/// Frozen forever at the position `author_kind` was appended at; do not grow it alongside
/// [`LATEST_SERIALIZED_FIELDS`].
const V2_AUTHOR_KIND_FIELD_NUMBER: u32 = 13;

// Because of how our encoding/decoding protocol worked, unlike all other UUID types in Atuin, which
// use hyphenated encoding, this one displays as the simple (hyphen-less) representation. This
// `Display` is the single source of that form — `.to_string()` derives from it.
//
// Be very, very careful changing this.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    derive_more::Display,
    derive_more::From,
)]
#[display("{}", _0.as_simple())]
pub struct HistoryId(uuid::Uuid);

impl std::str::FromStr for HistoryId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(uuid::Uuid::parse_str(s)?))
    }
}

impl Serialize for HistoryId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for HistoryId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl sqlx::Type<sqlx::Sqlite> for HistoryId {
    fn type_info() -> <sqlx::Sqlite as sqlx::Database>::TypeInfo {
        <String as sqlx::Type<sqlx::Sqlite>>::type_info()
    }

    fn compatible(ty: &<sqlx::Sqlite as sqlx::Database>::TypeInfo) -> bool {
        <String as sqlx::Type<sqlx::Sqlite>>::compatible(ty)
    }
}

impl sqlx::Encode<'_, sqlx::Sqlite> for HistoryId {
    fn encode_by_ref(
        &self,
        buf: &mut <sqlx::Sqlite as sqlx::Database>::ArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        <String as sqlx::Encode<sqlx::Sqlite>>::encode(self.to_string(), buf)
    }
}

impl<'r> sqlx::Decode<'r, sqlx::Sqlite> for HistoryId {
    fn decode(
        value: <sqlx::Sqlite as sqlx::Database>::ValueRef<'r>,
    ) -> Result<Self, sqlx::error::BoxDynError> {
        let s = <&str as sqlx::Decode<sqlx::Sqlite>>::decode(value)?;
        Ok(s.parse()?)
    }
}

impl HistoryId {
    #[must_use]
    pub fn new(uuid: Uuid) -> Self {
        Self(uuid)
    }

    #[must_use]
    pub fn into_bytes(self) -> [u8; 16] {
        self.0.into_bytes()
    }

    /// Reconstruct a [`HistoryId`] from the raw 16 bytes of its UUID.
    ///
    /// This is the inverse of [`HistoryId::into_bytes`].
    #[must_use]
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(Uuid::from_bytes(bytes))
    }

    #[must_use]
    pub fn to_string(&self) -> String {
        self.0.as_simple().to_string()
    }
}

/// Writes `ids` to `buf` as a JSON array of strings, in the form that SQLite's `json_each`
/// reads and that the history tables store. Clears `buf` first.
pub(crate) fn encode_history_ids_json(ids: impl IntoIterator<Item = HistoryId>, buf: &mut String) {
    let iter = ids.into_iter();
    let (lower, _) = iter.size_hint();
    buf.clear();
    buf.reserve(lower.saturating_mul(uuid::fmt::Simple::LENGTH + 3) + 2);
    buf.push('[');
    let mut id_buf = [0u8; uuid::fmt::Simple::LENGTH];
    for (idx, id) in iter.enumerate() {
        if idx > 0 {
            buf.push(',');
        }
        buf.push('"');
        buf.push_str(id.0.as_simple().encode_lower(&mut id_buf));
        buf.push('"');
    }
    buf.push(']');
}

/// The ID and start time of a shell [session](History::session).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellSession {
    pub id: Uuid,
    pub start: Timestamp,
}

impl ShellSession {
    /// Parse a UUIDv7 session ID.
    #[must_use]
    pub fn parse(session: &str) -> Option<Self> {
        // A session id is not guaranteed to be one of our UUIDv7s: ATUIN_SESSION comes from the
        // environment, and a stray value whose version nibble reads as v1/v6/v7 can carry a
        // timestamp far outside the unix-nanos range. Treat such a session as having no start time
        // rather than overflowing.
        let id = Uuid::parse_str(session).ok()?;
        let (seconds, nanos) = id.get_timestamp()?.to_unix();
        let start = i64::try_from(seconds)
            .ok()?
            .checked_mul(1_000_000_000)?
            .checked_add(i64::from(nanos))?;

        let start = Timestamp::from_nanosecond(start.into()).ok()?;
        Some(Self { id, start })
    }

    /// The [start](Self::start) time, represented as nanoseconds since the Unix epoch.
    #[must_use]
    pub fn start_unix_nanos(&self) -> i64 {
        i64::conv(self.start.as_nanosecond())
    }
}

/// Client-side history entry.
///
/// Client stores data unencrypted, and only encrypts it before sending to the server.
///
/// To create a new history entry, use one of the builders:
/// - [`History::import()`] to import an entry from the shell history file
/// - [`History::capture()`] to capture an entry via hook
/// - [`History::from_db()`] to create an instance from the database entry
//
// ## Implementation Notes
//
// New fields must be added to `History::{encode_record,decode_record}` in a backwards
// compatible way (sensible defaults and careful `nfields` handling).
//
// The derived `Serialize` is the JSON that `atuin history list --style json` prints, and users'
// scripts parse it. Adding a field is fine; be very, very careful renaming or retyping one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct History {
    /// A client-generated ID, used to identify the entry when syncing.
    ///
    /// Stored as `client_id` in the database.
    pub id: HistoryId,
    /// When the command was run.
    pub timestamp: Timestamp,
    /// How long the command took to run, in nanoseconds, or `-1` while it is running.
    //
    // TODO(markovejnovic): Make this an `Option<Duration>` so a running command is `None` rather
    //                      than `-1`. The JSON from `atuin history list --style json` carries the
    //                      `-1` too.
    #[serde(rename = "duration_ns")]
    pub duration: i64,
    /// The exit code of the command.
    pub exit: i64,
    /// The command that was run.
    pub command: String,
    /// The current working directory when the command was run.
    pub cwd: String,
    /// The session ID, associated with a terminal session.
    pub session: String,
    /// The hostname of the machine the command was run on.
    #[serde(rename = "hostname")]
    pub cmd_origin: CmdOrigin,
    /// Who wrote this command (human user or automation/agent identity).
    pub author: String,
    /// Optional rationale for why the command was executed.
    pub intent: Option<String>,
    /// Timestamp, which is set when the entry is deleted, allowing a soft delete.
    pub deleted_at: Option<Timestamp>,
    /// The shell used to run the command.
    pub shell: Option<String>,
    /// Whether a human or an agent wrote this command, if whatever captured it said so.
    ///
    /// When this is `None`, [`History::is_agent`] guesses from the author name.
    pub author_kind: Option<AuthorKind>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryStats {
    /// How many times has this command been ran?
    pub total: u64,
    pub average_duration: u64,
    pub exits: Vec<(i64, i64)>,
    pub day_of_week: Vec<(String, i64)>,
    pub duration_over_time: Vec<(String, i64)>,
}

/// The first command that an agent ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstAgentCommand {
    pub author: String,
    pub at: Timestamp,
}

/// How often a command ran, and when it first and last did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRuns {
    pub command: String,
    pub runs: u32,
    /// How many of the runs exited non-zero, not counting the `-1` of a run whose exit is unknown.
    pub failures: u32,
    pub first: Timestamp,
    pub last: Timestamp,
    /// A directory the command ran in.
    pub cwd: String,
}

#[derive(Debug, thiserror::Error)]
pub enum HistoryDeserializeError<'a> {
    #[error("invalid version: {0}")]
    InvalidVersion(&'a str),
    #[error("failed to perform rmp decoding: {0}")]
    DecodeError(DecodeError<'a>),
    #[error("expected to decode {expected} record, found v{found}")]
    VersionMismatch {
        expected: Version,
        found: u16,
    },
    #[error("unexpected number of fields ({fields}) for history version {version}")]
    WrongFieldCount {
        fields: u32,
        version: Version,
    },
    #[error("trailing bytes found in encoded history.")]
    TrailingBytes,
    #[error("malformed history id")]
    MalformedHistoryId(#[source] uuid::Error),
    #[error(
        "history version {version} record has {fields} fields, more than the \
         {LATEST_SERIALIZED_FIELDS} that this build knows"
    )]
    UnknownFields {
        fields: u32,
        version: Version,
    },
    #[error("unknown author kind {0}")]
    UnknownAuthorKind(u8),
    /// A timestamp lies beyond the range that the local store can hold, which ends in 2262.
    #[error("timestamp of {0} nanoseconds is out of range")]
    TimestampOutOfRange(u64),
}

impl HistoryDeserializeError<'_> {
    /// Returns whether a newer build of Atuin might decode the record that failed to decode.
    #[must_use]
    pub const fn is_from_newer_format(&self) -> bool {
        matches!(self, Self::UnknownFields { .. } | Self::UnknownAuthorKind(_))
    }
}

impl<'a> From<DecodeError<'a>> for HistoryDeserializeError<'a> {
    fn from(e: DecodeError<'a>) -> Self {
        Self::DecodeError(e)
    }
}

/// Reads a timestamp that a record carries as unsigned nanoseconds.
///
/// The local store keeps timestamps as signed 64-bit nanoseconds, so larger values are rejected.
fn storable_timestamp<'a>(nanos: u64) -> Result<Timestamp, HistoryDeserializeError<'a>> {
    if i64::try_from(nanos).is_err() {
        return Err(HistoryDeserializeError::TimestampOutOfRange(nanos));
    }
    Ok(Timestamp::from_unix_nanos_u64(nanos))
}

impl History {
    #[allow(clippy::too_many_arguments)]
    fn new(
        timestamp: Timestamp,
        command: String,
        cwd: String,
        exit: i64,
        duration: i64,
        session: Option<String>,
        cmd_origin: Option<CmdOrigin>,
        author: Option<String>,
        intent: Option<String>,
        deleted_at: Option<Timestamp>,
        shell: Option<String>,
        author_kind: Option<AuthorKind>,
    ) -> Self {
        let session = session
            .or_else(|| atuin_common::env::var("ATUIN_SESSION").ok())
            .unwrap_or_else(|| uuid_v7().as_simple().to_string());
        let cmd_origin = cmd_origin.unwrap_or_else(CmdOrigin::probe_current);
        let author = normalize_optional_string(author)
            .or_else(|| normalize_optional_string(atuin_common::env::var(HISTORY_AUTHOR_ENV).ok()))
            .unwrap_or_else(|| cmd_origin.user().to_string());
        let intent = normalize_optional_string(intent)
            .or_else(|| normalize_optional_string(atuin_common::env::var(HISTORY_INTENT_ENV).ok()));
        let shell = normalize_optional_string(shell);

        Self {
            id: HistoryId::from(uuid_v7()),
            timestamp,
            command,
            cwd,
            exit,
            duration,
            session,
            cmd_origin,
            author,
            intent,
            deleted_at,
            shell,
            author_kind,
        }
    }

    /// Whether the exit code, duration and directory all have the defaults that an importer gives
    /// a command whose shell history didn't record them.
    #[must_use]
    pub fn has_import_defaults(&self) -> bool {
        self.exit == HistoryImported::DEFAULT_EXIT
            && self.duration == HistoryImported::DEFAULT_DURATION
            && self.cwd == HistoryImported::UNKNOWN_CWD
    }

    /// Whether an AI agent, rather than a human, ran this command.
    ///
    /// [`Self::author_kind`] is authoritative when the integration that captured the entry set it.
    /// Otherwise we guess: a known agent name identifies an agent, unless it is also the username
    /// recorded in the entry's origin, in which case the author is just the default it fell back
    /// to and tells us nothing. That exception is what stops a user called `pi` from looking like
    /// the `pi` agent.
    #[must_use]
    pub fn is_agent(&self) -> bool {
        match self.author_kind {
            Some(kind) => kind == AuthorKind::Agent,
            None => {
                // The username the author would have defaulted to. `CmdOrigin::parse_lenient`
                // maps a legacy colonless hostname to a placeholder user ("unknown-user"), but
                // old writers defaulted the author to the whole hostname there — as does the SQL
                // author filter's user expression — so compare against the host in that case.
                let user = self.cmd_origin.user();
                let defaulted = if user.as_ref() == UNKNOWN_USER {
                    self.cmd_origin.host().into_inner()
                } else {
                    user.into_inner()
                };
                is_known_agent(&self.author) && self.author != defaulted
            }
        }
    }

    /// Serializes this history entry using [`Version::LATEST`].
    pub fn encode_record(&self) -> Result<DecryptedData, EncodeError> {
        self.encode_record_for_version(&Version::LATEST)
    }

    /// Serializes this history entry using the wire layout of `version`.
    ///
    /// Fields that were introduced after `version` are omitted from the output.
    pub fn encode_record_for_version(
        &self,
        version: &Version,
    ) -> Result<DecryptedData, EncodeError> {
        let mut output = ByteBuf::new();

        let field_count = match version {
            Version::Zero => 9,
            Version::One => {
                if self.intent.is_some() {
                    11
                } else {
                    10
                }
            }
            Version::Two => LATEST_SERIALIZED_FIELDS,
        };

        encode::write_u16(&mut output, version.as_int())?;
        encode::write_array_len(&mut output, field_count)?;

        let mut id_buf = [0u8; uuid::fmt::Simple::LENGTH];
        encode::write_str(&mut output, self.id.0.as_simple().encode_lower(&mut id_buf))?;
        encode::write_u64(&mut output, u64::conv(self.timestamp.as_nanosecond()))?;
        encode::write_sint(&mut output, self.duration)?;
        encode::write_sint(&mut output, self.exit)?;
        encode::write_str(&mut output, &self.command)?;
        encode::write_str(&mut output, &self.cwd)?;
        encode::write_str(&mut output, &self.session)?;
        encode::write_str(&mut output, self.cmd_origin.as_str())?;
        encode::write_optional(
            &mut output,
            self.deleted_at.map(|d| u64::conv(d.as_nanosecond())),
            encode::write_u64,
        )?;

        match version {
            Version::Zero => {}
            Version::One => {
                encode::write_str(&mut output, self.author.as_str())?;
                if let Some(intent) = self.intent.as_deref() {
                    encode::write_str(&mut output, intent)?;
                }
            }
            Version::Two => {
                encode::write_str(&mut output, self.author.as_str())?;
                encode::write_optional(&mut output, self.intent.as_deref(), encode::write_str)?;
                encode::write_optional(&mut output, self.shell.as_deref(), encode::write_str)?;
                encode::write_optional(
                    &mut output,
                    self.author_kind.map(AuthorKind::as_u8),
                    |output, kind| encode::write_uint8(output, kind).map(|_marker| ()),
                )?;
            }
        }

        Ok(DecryptedData(output.into_vec()))
    }

    pub fn decode_record<'a>(
        bytes: &'a [u8],
        version: &'a str,
    ) -> std::result::Result<Self, HistoryDeserializeError<'a>> {
        let version =
            Version::from_name(version).ok_or(HistoryDeserializeError::InvalidVersion(version))?;

        let mut bytes = Bytes::new(bytes);

        let real_version = decode::read_u16(&mut bytes)?;
        if real_version != version.as_int() {
            return Err(HistoryDeserializeError::VersionMismatch {
                expected: version,
                found: real_version,
            });
        }

        let nfields = decode::read_array_len(&mut bytes)?;
        let min_fields = version.min_fields();
        if nfields < min_fields || version.max_fields().is_some_and(|max| nfields > max) {
            return Err(HistoryDeserializeError::WrongFieldCount {
                fields: nfields,
                version,
            });
        }
        // Decoding only the known fields of a longer record would drop the rest when the record is
        // stored and uploaded again.
        if version == Version::LATEST && nfields > LATEST_SERIALIZED_FIELDS {
            return Err(HistoryDeserializeError::UnknownFields {
                fields: nfields,
                version,
            });
        }

        let id = decode::read_string(&mut bytes)?;
        let timestamp = decode::read_u64(&mut bytes)?;
        let duration = decode::read_int(&mut bytes)?;
        let exit = decode::read_int(&mut bytes)?;

        let command = decode::read_string(&mut bytes)?;
        let cwd = decode::read_string(&mut bytes)?;
        let session = decode::read_string(&mut bytes)?;
        #[allow(deprecated)]
        let cmd_origin = CmdOrigin::parse_lenient(decode::read_string(&mut bytes)?);
        let deleted_at = decode::read_optional(&mut bytes, decode::read_u64)?;

        let author = if version >= Version::One {
            decode::read_optional(&mut bytes, decode::read_string)?
        } else {
            None
        };

        let intent = if match version {
            Version::Zero => false,
            Version::One => nfields > min_fields,
            Version::Two => true,
        } {
            decode::read_optional(&mut bytes, decode::read_string)?
        } else {
            None
        };

        let shell = if version >= Version::Two {
            decode::read_optional(&mut bytes, decode::read_string)?
        } else {
            None
        };

        let author_kind = if version >= Version::Two && nfields >= V2_AUTHOR_KIND_FIELD_NUMBER {
            decode::read_optional(&mut bytes, decode::read_int::<u8, _>)?
                .map(|kind| {
                    AuthorKind::from_repr(kind)
                        .ok_or(HistoryDeserializeError::UnknownAuthorKind(kind))
                })
                .transpose()?
        } else {
            None
        };

        if version < Version::Two && !bytes.remaining_slice().is_empty() {
            return Err(HistoryDeserializeError::TrailingBytes);
        }

        Ok(Self {
            id: id.parse().map_err(HistoryDeserializeError::MalformedHistoryId)?,
            timestamp: storable_timestamp(timestamp)?,
            duration,
            exit,
            command,
            cwd,
            session,
            author: author.unwrap_or_else(|| cmd_origin.user().to_string()),
            cmd_origin,
            intent,
            deleted_at: deleted_at.map(storable_timestamp).transpose()?,
            shell,
            author_kind,
        })
    }

    /// Builder for a history entry that is imported from shell history.
    ///
    /// The only two required fields are `timestamp` and `command`.
    ///
    /// ## Examples
    /// ```
    /// use atuin_client::history::History;
    ///
    /// let history: History = History::import()
    ///     .timestamp(jiff::Timestamp::now())
    ///     .command("ls -la")
    ///     .build()
    ///     .into();
    /// ```
    ///
    /// If shell history contains more information, it can be added to the builder:
    /// ```
    /// use atuin_client::history::History;
    ///
    /// let history: History = History::import()
    ///     .timestamp(jiff::Timestamp::now())
    ///     .command("ls -la")
    ///     .cwd("/home/user")
    ///     .exit(0)
    ///     .duration(100)
    ///     .build()
    ///     .into();
    /// ```
    ///
    /// Unknown command or command without timestamp cannot be imported, which
    /// is forced at compile time:
    ///
    /// ```compile_fail
    /// use atuin_client::history::History;
    ///
    /// // this will not compile because timestamp is missing
    /// let history: History = History::import()
    ///     .command("ls -la")
    ///     .build()
    ///     .into();
    /// ```
    pub fn import() -> builder::HistoryImportedBuilder {
        builder::HistoryImported::builder()
    }

    /// Builder for a history entry that is captured via hook.
    ///
    /// This builder is used only at the `start` step of the hook,
    /// so it doesn't have any fields which are known only after
    /// the command is finished, such as `exit` or `duration`.
    ///
    /// ## Examples
    /// ```rust
    /// use atuin_client::history::History;
    ///
    /// let history: History = History::capture()
    ///     .timestamp(jiff::Timestamp::now())
    ///     .command("ls -la")
    ///     .cwd("/home/user")
    ///     .build()
    ///     .into();
    /// ```
    ///
    /// Command without any required info cannot be captured, which is forced at compile time:
    ///
    /// ```compile_fail
    /// use atuin_client::history::History;
    ///
    /// // this will not compile because `cwd` is missing
    /// let history: History = History::capture()
    ///     .timestamp(jiff::Timestamp::now())
    ///     .command("ls -la")
    ///     .build()
    ///     .into();
    /// ```
    pub fn capture() -> builder::HistoryCapturedBuilder {
        builder::HistoryCaptured::builder()
    }

    /// Builder for a history entry that is captured via hook, and sent to the daemon.
    ///
    /// This builder is used only at the `start` step of the hook,
    /// so it doesn't have any fields which are known only after
    /// the command is finished, such as `exit` or `duration`.
    ///
    /// It does, however, include information that can usually be inferred.
    ///
    /// This is because the daemon we are sending a request to lacks the context of the command
    ///
    /// ## Examples
    /// ```rust
    /// use atuin_client::history::History;
    ///
    /// let history: History = History::daemon()
    ///     .timestamp(jiff::Timestamp::now())
    ///     .command("ls -la")
    ///     .cwd("/home/user")
    ///     .session("018deb6e8287781f9973ef40e0fde76b")
    ///     .cmd_origin(atuin_domain::record::CmdOrigin::try_from("computer:ellie").unwrap())
    ///     .build()
    ///     .into();
    /// ```
    ///
    /// Command without any required info cannot be captured, which is forced at compile time:
    ///
    /// ```compile_fail
    /// use atuin_client::history::History;
    ///
    /// // this will not compile because `hostname` is missing
    /// let history: History = History::daemon()
    ///     .timestamp(jiff::Timestamp::now())
    ///     .command("ls -la")
    ///     .cwd("/home/user")
    ///     .session("018deb6e8287781f9973ef40e0fde76b")
    ///     .build()
    ///     .into();
    /// ```
    pub fn daemon() -> builder::HistoryDaemonCaptureBuilder {
        builder::HistoryDaemonCapture::builder()
    }

    /// Builder for a history entry that is imported from the database.
    ///
    /// All fields are required, as they are all present in the database.
    ///
    /// ```compile_fail
    /// use atuin_client::history::History;
    ///
    /// // this will not compile because `id` field is missing
    /// let history: History = History::from_db()
    ///     .timestamp(jiff::Timestamp::now())
    ///     .command("ls -la".to_string())
    ///     .cwd("/home/user".to_string())
    ///     .exit(0)
    ///     .duration(100)
    ///     .session("somesession".to_string())
    ///     .hostname("localhost".to_string())
    ///     .author("user".to_string())
    ///     .intent(None)
    ///     .deleted_at(None)
    ///     .shell(None)
    ///     .build()
    ///     .into();
    /// ```
    pub fn from_db() -> builder::HistoryFromDbBuilder {
        builder::HistoryFromDb::builder()
    }

    #[must_use]
    pub fn success(&self) -> bool {
        self.exit == 0 || self.duration == -1
    }

    #[must_use]
    pub fn should_save(&self, settings: &Settings) -> bool {
        self.should_save_with(settings, settings.secrets_filter)
    }

    #[must_use]
    fn should_save_with(&self, settings: &Settings, secrets_filter: bool) -> bool {
        !(self.command.starts_with(' ')
            || self.command.is_empty()
            || settings.history_filter.is_match(&self.command)
            || settings.cwd_filter.is_match(&self.cwd)
            || (secrets_filter && contains_secret(&self.command)))
    }

    /// Normalize `self.command` for storage (per `settings.strip_trailing_whitespace`) and return
    /// whether this entry should be saved according to `settings`.
    ///
    /// Drops commands containing a NUL byte, empty commands, leading-space commands, and anything
    /// excluded by `history_filter`, `cwd_filter`, or `secrets_filter`.
    #[must_use]
    pub fn prepare_for_storage(&mut self, settings: &Settings) -> bool {
        self.prepare_for_storage_with(
            settings,
            settings.secrets_filter,
            settings.strip_trailing_whitespace,
        )
    }

    /// Like [`Self::prepare_for_storage`], with explicit overrides for `secrets_filter` and
    /// `strip_trailing_whitespace` (e.g. from an invoking shell whose environment differs from
    /// the daemon's).
    #[must_use]
    pub fn prepare_for_storage_with(
        &mut self,
        settings: &Settings,
        secrets_filter: bool,
        strip_trailing_whitespace: bool,
    ) -> bool {
        let normalized_len =
            normalize_command_for_storage_with(&self.command, strip_trailing_whitespace).len();
        if normalized_len != self.command.len() {
            self.command.truncate(normalized_len);
        }

        // A command containing a NUL byte could never have been executed by a shell
        // (argv entries are C strings), so it can only come from a broken caller such
        // as an agent hook. Drop it rather than committing garbage to history.
        if let Err(err) = NonNulStr::new(&self.command) {
            tracing::debug!("dropping command containing a NUL byte at index {}", err.index);
            return false;
        }

        self.should_save_with(settings, secrets_filter)
    }
}

/// Strip unescaped trailing spaces and tabs from `command` when `settings.strip_trailing_whitespace`
/// is enabled.
#[must_use]
pub fn normalize_command_for_storage<'a>(command: &'a str, settings: &Settings) -> &'a str {
    normalize_command_for_storage_with(command, settings.strip_trailing_whitespace)
}

#[must_use]
fn normalize_command_for_storage_with(command: &str, strip_trailing_whitespace: bool) -> &str {
    if !strip_trailing_whitespace {
        return command;
    }

    let trimmed = command.trim_end_matches([' ', '\t']);
    if trimmed.len() == command.len() {
        return command;
    }

    let trailing_backslashes =
        trimmed.as_bytes().iter().rev().take_while(|&&byte| byte == b'\\').count();

    if trailing_backslashes % 2 == 1 {
        command
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use atuin_domain::record::CmdOrigin;
    use jiff::Timestamp;
    use regex::RegexSet;
    use rstest::*;

    use super::{AuthorKind, History, ShellSession};
    use crate::history::Version;
    use crate::settings::Settings;

    fn entry(author: &str, origin: &str, author_kind: Option<AuthorKind>) -> History {
        #[allow(deprecated, reason = "the bare-hostname test case has no `:` separator")]
        History::import()
            .timestamp(jiff::Timestamp::now())
            .command("git status")
            .cmd_origin(CmdOrigin::parse_lenient(origin))
            .author(author)
            .author_kind(author_kind)
            .build()
            .into()
    }

    #[fixture]
    fn privacy_settings() -> Settings {
        Settings {
            cwd_filter: RegexSet::new(["^/supasecret"]).unwrap(),
            history_filter: RegexSet::new(["^psql"]).unwrap(),
            ..Settings::utc()
        }
    }

    // Test that we don't save history where necessary
    #[rstest]
    #[case::normal("echo foo", "/", true)]
    #[case::leading_space(" echo bar", "/", false)]
    #[case::empty("", "/", false)]
    #[case::stripe_key("curl foo.com/bar?key=sk_test_1234567890abcdefghijklmnop", "/", false)]
    #[case::secret_dir("echo ohno", "/supasecret", false)]
    #[case::psql("psql", "/supasecret", false)]
    fn should_save_respects_privacy(
        #[from(privacy_settings)] settings: Settings,
        #[case] command: &str,
        #[case] cwd: &str,
        #[case] expected: bool,
    ) {
        let history: History = History::capture()
            .timestamp(jiff::Timestamp::now())
            .command(command)
            .cwd(cwd)
            .build()
            .into();
        assert_eq!(history.should_save(&settings), expected);
    }

    /// The SQL author filter derives its recognised-kind list from [`AuthorKind::VARIANTS`] while
    /// Rust decoding goes through [`AuthorKind::from_repr`]; a value present in one but not the
    /// other would split the two classifiers, so pin them to agree over the whole u8 range.
    #[rstest]
    fn author_kind_variants_and_from_repr_agree() {
        for value in 0..=u8::MAX {
            assert_eq!(
                AuthorKind::from_repr(value),
                AuthorKind::VARIANTS.iter().copied().find(|kind| kind.as_u8() == value),
                "{value}"
            );
        }
    }

    /// The capture path treats an explicitly stated author as an authorship claim: a known agent
    /// name there marks the entry as an agent's — unless it is also the current username, which
    /// is what a human's author defaults to and so says nothing (the same exception
    /// [`History::is_agent`] applies). An explicit kind still wins over the inference.
    #[rstest]
    #[case::known_agent_name("pi", "raspberry:ellie", None, Some(AuthorKind::Agent))]
    #[case::agent_name_is_the_username("pi", "raspberry:pi", None, None)]
    #[case::human_name("ellie", "raspberry:ellie", None, None)]
    #[case::explicit_kind_wins(
        "pi",
        "raspberry:pi",
        Some(AuthorKind::Agent),
        Some(AuthorKind::Agent)
    )]
    fn capture_infers_agent_kind_from_an_explicit_author(
        #[case] author: &str,
        #[case] origin: &str,
        #[case] stated_kind: Option<AuthorKind>,
        #[case] expected: Option<AuthorKind>,
    ) {
        let history: History = History::capture()
            .timestamp(jiff::Timestamp::now())
            .command("git status")
            .cwd("/")
            .author(author)
            .cmd_origin(CmdOrigin::try_from(origin.to_owned()).unwrap())
            .author_kind_opt(stated_kind)
            .build()
            .into();
        assert_eq!(history.author_kind, expected);
    }

    /// An agent name is only evidence of an agent when it is not also the username: a user called
    /// `pi` gets `pi` as their author by default, and is not the `pi` agent.
    #[rstest]
    #[case::agent_name_on_another_users_machine("pi", "raspberry:ellie", None, true)]
    #[case::agent_name_is_the_username("pi", "raspberry:pi", None, false)]
    #[case::plain_user("ellie", "raspberry:ellie", None, false)]
    #[case::hostname_without_a_username("pi", "raspberry", None, true)]
    #[case::colonless_hostname_is_the_agent_name("pi", "pi", None, false)]
    // A stated kind is authoritative, which is the only way to tell the `pi` agent apart from the
    // `pi` user on their own machine.
    #[case::stated_agent("pi", "raspberry:pi", Some(AuthorKind::Agent), true)]
    #[case::stated_user("pi", "raspberry:ellie", Some(AuthorKind::User), false)]
    #[case::stated_agent_with_a_human_name(
        "ellie",
        "raspberry:ellie",
        Some(AuthorKind::Agent),
        true
    )]
    fn is_agent_uses_the_username_when_no_kind_was_stated(
        #[case] author: &str,
        #[case] origin: &str,
        #[case] author_kind: Option<AuthorKind>,
        #[case] expected: bool,
    ) {
        assert_eq!(entry(author, origin, author_kind).is_agent(), expected);
    }

    #[rstest]
    fn disable_secrets() {
        let settings = Settings {
            secrets_filter: false,
            ..Settings::utc()
        };

        let stripe_key: History = History::capture()
            .timestamp(jiff::Timestamp::now())
            .command("curl foo.com/bar?key=sk_test_1234567890abcdefghijklmnop")
            .cwd("/")
            .build()
            .into();

        assert!(stripe_key.should_save(&settings));
    }

    #[rstest]
    #[case::basic(History {
        id: "66d16cbee7cd47538e5c5b8b44e9006e".parse().unwrap(),
        timestamp: "2023-05-28T18:35:40.633872+00:00".parse::<Timestamp>().unwrap(),
        duration: 49_206_000,
        exit: 0,
        command: "git status".to_owned(),
        cwd: "/Users/conrad.ludgate/Documents/code/atuin".to_owned(),
        session: "b97d9a306f274473a203d2eba41f9457".to_owned(),
        cmd_origin: CmdOrigin::try_from("fvfg936c0kpf:conrad.ludgate").unwrap(),
        author: "conrad.ludgate".to_owned(),
        intent: None,
        deleted_at: None,
        shell: None,
        author_kind: None,
    })]
    #[case::deleted(History {
        id: "66d16cbee7cd47538e5c5b8b44e9006e".parse().unwrap(),
        timestamp: "2023-05-28T18:35:40.633872+00:00".parse::<Timestamp>().unwrap(),
        duration: 49_206_000,
        exit: 0,
        command: "git status".to_owned(),
        cwd: "/Users/conrad.ludgate/Documents/code/atuin".to_owned(),
        session: "b97d9a306f274473a203d2eba41f9457".to_owned(),
        cmd_origin: CmdOrigin::try_from("fvfg936c0kpf:conrad.ludgate").unwrap(),
        author: "conrad.ludgate".to_owned(),
        intent: None,
        deleted_at: Some("2023-11-19T20:18:00+00:00".parse::<Timestamp>().unwrap()),
        shell: Some("bash".into()),
        author_kind: Some(AuthorKind::User),
    })]
    #[case::with_author_and_intent(History {
        id: "66d16cbee7cd47538e5c5b8b44e9006e".parse().unwrap(),
        timestamp: "2023-05-28T18:35:40.633872+00:00".parse::<Timestamp>().unwrap(),
        duration: 49_206_000,
        exit: 0,
        command: "git status".to_owned(),
        cwd: "/Users/conrad.ludgate/Documents/code/atuin".to_owned(),
        session: "b97d9a306f274473a203d2eba41f9457".to_owned(),
        cmd_origin: CmdOrigin::try_from("fvfg936c0kpf:conrad.ludgate").unwrap(),
        author: "claude".to_owned(),
        intent: Some("check repository status".to_owned()),
        deleted_at: None,
        shell: Some("fish".into()),
        author_kind: Some(AuthorKind::Agent),
    })]
    fn serialize_deserialize_roundtrip(#[case] history: History) {
        let serialized = history.encode_record().expect("failed to serialize history");
        assert_eq!(&serialized.0[0..3], [205, 0, 2], "should encode as history v2");

        let deserialized = History::decode_record(&serialized.0, Version::LATEST.name())
            .expect("failed to deserialize history");
        assert_eq!(history, deserialized);
    }

    const BYTES_V0: &[u8] = &[
        205, 0, 0, 153, 217, 32, 54, 54, 100, 49, 54, 99, 98, 101, 101, 55, 99, 100, 52, 55, 53,
        51, 56, 101, 53, 99, 53, 98, 56, 98, 52, 52, 101, 57, 48, 48, 54, 101, 207, 23, 99, 98,
        117, 24, 210, 246, 128, 206, 2, 238, 210, 240, 0, 170, 103, 105, 116, 32, 115, 116, 97,
        116, 117, 115, 217, 42, 47, 85, 115, 101, 114, 115, 47, 99, 111, 110, 114, 97, 100, 46,
        108, 117, 100, 103, 97, 116, 101, 47, 68, 111, 99, 117, 109, 101, 110, 116, 115, 47, 99,
        111, 100, 101, 47, 97, 116, 117, 105, 110, 217, 32, 98, 57, 55, 100, 57, 97, 51, 48, 54,
        102, 50, 55, 52, 52, 55, 51, 97, 50, 48, 51, 100, 50, 101, 98, 97, 52, 49, 102, 57, 52, 53,
        55, 187, 102, 118, 102, 103, 57, 51, 54, 99, 48, 107, 112, 102, 58, 99, 111, 110, 114, 97,
        100, 46, 108, 117, 100, 103, 97, 116, 101, 192,
    ];

    const BYTES_V1: &[u8] = &[
        205, 0, 1, 155, 217, 32, 54, 54, 100, 49, 54, 99, 98, 101, 101, 55, 99, 100, 52, 55, 53,
        51, 56, 101, 53, 99, 53, 98, 56, 98, 52, 52, 101, 57, 48, 48, 54, 101, 207, 23, 99, 98,
        117, 24, 210, 246, 128, 206, 2, 238, 210, 240, 0, 170, 103, 105, 116, 32, 115, 116, 97,
        116, 117, 115, 217, 42, 47, 85, 115, 101, 114, 115, 47, 99, 111, 110, 114, 97, 100, 46,
        108, 117, 100, 103, 97, 116, 101, 47, 68, 111, 99, 117, 109, 101, 110, 116, 115, 47, 99,
        111, 100, 101, 47, 97, 116, 117, 105, 110, 217, 32, 98, 57, 55, 100, 57, 97, 51, 48, 54,
        102, 50, 55, 52, 52, 55, 51, 97, 50, 48, 51, 100, 50, 101, 98, 97, 52, 49, 102, 57, 52, 53,
        55, 187, 102, 118, 102, 103, 57, 51, 54, 99, 48, 107, 112, 102, 58, 99, 111, 110, 114, 97,
        100, 46, 108, 117, 100, 103, 97, 116, 101, 207, 24, 194, 83, 235, 108, 206, 10, 0, 174, 99,
        111, 110, 114, 97, 100, 46, 108, 117, 100, 103, 97, 116, 101, 173, 115, 97, 109, 112, 108,
        101, 32, 105, 110, 116, 101, 110, 116,
    ];

    fn expected_v2() -> History {
        History {
            id: "66d16cbee7cd47538e5c5b8b44e9006e".parse().unwrap(),
            timestamp: "2023-05-28T18:35:40.633872+00:00".parse::<Timestamp>().unwrap(),
            duration: 49_206_000,
            exit: 0,
            command: "git status".to_owned(),
            cwd: "/Users/conrad.ludgate/Documents/code/atuin".to_owned(),
            session: "b97d9a306f274473a203d2eba41f9457".to_owned(),
            cmd_origin: CmdOrigin::try_from("fvfg936c0kpf:conrad.ludgate").unwrap(),
            author: "conrad.ludgate".to_owned(),
            intent: Some("sample intent".to_owned()),
            deleted_at: Some(jiff::Timestamp::from_second(1_784_080_673).unwrap()),
            shell: Some("zsh".into()),
            author_kind: None,
        }
    }

    fn expected_v1() -> History {
        History {
            shell: None,
            ..expected_v2()
        }
    }

    fn expected_v0() -> History {
        History {
            intent: None,
            deleted_at: None,
            ..expected_v1()
        }
    }

    /// A V2 record from before `author_kind` was appended: same version, one field short. New
    /// fields are only read when the encoded array is long enough to hold them, so this must still
    /// decode rather than error or misread the missing field.
    #[rstest]
    fn deserialize_v2_written_without_author_kind() {
        let history = History {
            author_kind: Some(AuthorKind::Agent),
            ..expected_v2()
        };
        let mut bytes = history.encode_record().unwrap().0;

        assert_eq!(bytes[3], 0x90 | 13, "v2 should encode 13 fields");
        bytes[3] = 0x90 | 12;
        bytes.pop();

        assert_eq!(History::decode_record(&bytes, Version::Two.name()).unwrap(), History {
            author_kind: None,
            ..history
        });
    }

    #[rstest]
    #[case::from_v0(Version::Zero, BYTES_V0, expected_v0())]
    #[case::from_v1(Version::One, BYTES_V1, expected_v1())]
    #[case::from_v2(Version::Two, &expected_v2().encode_record().unwrap(), expected_v2())]
    fn deserialize_across_versions(
        #[case] source: Version,
        #[case] bytes: &[u8],
        #[case] expected: History,
        #[values(Version::Zero, Version::One, Version::Two)] decode_as: Version,
    ) {
        let got = History::decode_record(bytes, decode_as.name());
        if decode_as == source {
            assert_eq!(got.unwrap(), expected, "{decode_as}");
        } else {
            assert!(got.is_err(), "unexpected success deserializing as {decode_as}");
        }
    }

    /// `ATUIN_SESSION` comes from the environment: a stray value whose version nibble reads as a
    /// timestamped UUID can carry a timestamp far outside the unix-nanos range, which must mean
    /// "no start time" rather than an overflow.
    #[rstest]
    #[case::a_real_v7_session(atuin_common::utils::uuid_v7().to_string(), true)]
    #[case::not_a_uuid("not-a-uuid".to_string(), false)]
    #[case::out_of_range_timestamp("ffffffff-ffff-1fff-bfff-ffffffffffff".to_string(), false)]
    fn shell_session_tolerates_hostile_session_ids(
        #[case] session_id: String,
        #[case] has_start: bool,
    ) {
        assert_eq!(ShellSession::parse(&session_id).is_some(), has_start);
    }

    #[rstest]
    #[case::v0_matches_snapshot(Version::Zero, expected_v0(), BYTES_V0)]
    #[case::v1_matches_snapshot(Version::One, expected_v1(), BYTES_V1)]
    fn serialize_for_version_matches_snapshots(
        #[case] version: Version,
        #[case] history: History,
        #[case] expected_bytes: &[u8],
    ) {
        let encoded = history.encode_record_for_version(&version).unwrap();
        assert_eq!(encoded.0.as_slice(), expected_bytes);
    }

    #[rstest]
    fn history_serialize_for_version_round_trips() {
        use atuin_common::time::TimestampExt as _;
        use proptest::prelude::*;

        prop_compose! {
            fn arb_cmd_origin()(
                host in "[a-zA-Z0-9._-]{1,16}",
                user in "[a-zA-Z0-9._-]{1,16}",
            ) -> CmdOrigin {
                CmdOrigin::try_from(format!("{host}:{user}")).unwrap()
            }
        }
        prop_compose! {
            fn arb_history_core()(
                id_bytes in any::<[u8; 16]>(),
                timestamp_nanos in 0..=i64::MAX.unsigned_abs(),
                duration in any::<i64>(),
                exit in any::<i64>(),
                command in any::<String>(),
                cwd in any::<String>(),
                session in any::<String>(),
                cmd_origin in arb_cmd_origin(),
            ) -> History {
                History {
                    id: super::HistoryId::from_bytes(id_bytes),
                    timestamp: Timestamp::from_unix_nanos_u64(timestamp_nanos),
                    duration,
                    exit,
                    command,
                    cwd,
                    session,
                    cmd_origin,
                    author: String::new(),
                    intent: None,
                    deleted_at: None,
                    shell: None,
                    author_kind: None,
                }
            }
        }
        prop_compose! {
            fn arb_history()(
                mut base in arb_history_core(),
                author in any::<String>(),
                intent in prop::option::of(any::<String>()),
                deleted_at_nanos in prop::option::of(0..=i64::MAX.unsigned_abs()),
                shell in prop::option::of(any::<String>()),
                author_kind in prop::option::of(prop_oneof![
                    Just(AuthorKind::User),
                    Just(AuthorKind::Agent),
                ]),
            ) -> History {
                base.author = author;
                base.intent = intent;
                base.deleted_at = deleted_at_nanos.map(Timestamp::from_unix_nanos_u64);
                base.shell = shell;
                base.author_kind = author_kind;
                base
            }
        }

        proptest!(ProptestConfig::with_cases(48), |(history in arb_history())| {
            let v0_bytes = history.encode_record_for_version(&Version::Zero).unwrap();
            let v0_decoded = History::decode_record(&v0_bytes.0, Version::Zero.name()).unwrap();
            prop_assert_eq!(v0_decoded, History {
                author: history.cmd_origin.user().to_string(),
                intent: None,
                shell: None,
                author_kind: None,
                ..history.clone()
            });

            // Exercise Version::One with `intent: None`, which encodes 10 fields. Also exercise
            // `intent: Some`, which encodes 11 fields.
            let v1_without_intent = History {
                intent: None,
                ..history.clone()
            };
            let v1_none_bytes = v1_without_intent.encode_record_for_version(&Version::One).unwrap();
            prop_assert_eq!(v1_none_bytes.0[3], 0x90 | 10);
            let v1_none_decoded =
                History::decode_record(&v1_none_bytes.0, Version::One.name()).unwrap();
            prop_assert_eq!(v1_none_decoded, History {
                shell: None,
                author_kind: None,
                ..v1_without_intent
            });

            let v1_with_intent = History {
                intent: Some(history.intent.clone().unwrap_or_else(|| "intent".to_owned())),
                ..history.clone()
            };
            let v1_some_bytes = v1_with_intent.encode_record_for_version(&Version::One).unwrap();
            prop_assert_eq!(v1_some_bytes.0[3], 0x90 | 11);
            let v1_some_decoded =
                History::decode_record(&v1_some_bytes.0, Version::One.name()).unwrap();
            prop_assert_eq!(v1_some_decoded, History {
                shell: None,
                author_kind: None,
                ..v1_with_intent
            });

            let v2_bytes = history.encode_record_for_version(&Version::Two).unwrap();
            prop_assert_eq!(&v2_bytes, &history.encode_record().unwrap());
            let v2_decoded = History::decode_record(&v2_bytes.0, Version::Two.name()).unwrap();
            prop_assert_eq!(v2_decoded, history);
        });
    }

    /// The JSON of `atuin history list --style json`, which users' scripts parse.
    #[rstest]
    #[case::finished(
        History { author_kind: Some(AuthorKind::Agent), ..expected_v2() },
        serde_json::json!({
            "id": "66d16cbee7cd47538e5c5b8b44e9006e",
            "timestamp": "2023-05-28T18:35:40.633872Z",
            "duration_ns": 49_206_000,
            "exit": 0,
            "command": "git status",
            "cwd": "/Users/conrad.ludgate/Documents/code/atuin",
            "session": "b97d9a306f274473a203d2eba41f9457",
            "hostname": "fvfg936c0kpf:conrad.ludgate",
            "author": "conrad.ludgate",
            "intent": "sample intent",
            "deleted_at": "2026-07-15T01:57:53Z",
            "shell": "zsh",
            "author_kind": "agent",
        }),
    )]
    #[case::running(
        History {
            duration: -1,
            exit: -1,
            intent: None,
            deleted_at: None,
            shell: None,
            author_kind: None,
            ..expected_v2()
        },
        serde_json::json!({
            "id": "66d16cbee7cd47538e5c5b8b44e9006e",
            "timestamp": "2023-05-28T18:35:40.633872Z",
            "duration_ns": -1,
            "exit": -1,
            "command": "git status",
            "cwd": "/Users/conrad.ludgate/Documents/code/atuin",
            "session": "b97d9a306f274473a203d2eba41f9457",
            "hostname": "fvfg936c0kpf:conrad.ludgate",
            "author": "conrad.ludgate",
            "intent": null,
            "deleted_at": null,
            "shell": null,
            "author_kind": null,
        }),
    )]
    fn serializes_to_json(#[case] history: History, #[case] expected: serde_json::Value) {
        assert_eq!(serde_json::to_value(&history).unwrap(), expected);
    }

    /// A command has the import defaults only if its exit code, duration and directory all have
    /// them.
    #[rstest]
    #[case::imported(-1, -1, "unknown", true)]
    #[case::recorded_exit(0, -1, "unknown", false)]
    #[case::recorded_duration(-1, 5_000_000_000, "unknown", false)]
    #[case::known_directory(-1, -1, "/home/u", false)]
    fn import_defaults(
        #[case] exit: i64,
        #[case] duration: i64,
        #[case] cwd: &str,
        #[case] expected: bool,
    ) {
        let history: History = History::import()
            .timestamp(Timestamp::now())
            .command("ls")
            .cwd(cwd)
            .exit(exit)
            .duration(duration)
            .build()
            .into();
        assert_eq!(history.has_import_defaults(), expected);
    }
}
