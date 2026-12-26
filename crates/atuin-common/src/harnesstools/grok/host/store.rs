//! A Grok Build agent-host session's store: `session.sqlite` in its session directory, the
//! format the Cursor agent keeps its chats in.
//!
//! Two tables, each `(key TEXT UNIQUE, value BLOB)`:
//!
//! - `cursorDiskKV`: the content-addressed blobs, keyed `agentKv:blob:<hex SHA-256 of value>`. A
//!   message is a blob of AI SDK message JSON (`role`, `content`, `providerOptions`); everything
//!   else is protobuf.
//! - `ItemTable`: the session's JSON records, keyed `agentHost:<name>`. The `sessionManifest`
//!   names the latest root blob (`latestRootBlobIdHex`), when the session was created and where
//!   it came from (`origin`); the `listingProjection` carries its title, and the `turnModel` the
//!   model it runs on.
//!
//! The root blob is an `agent.v1.ConversationStateStructure`. What a reader takes from it:
//! field 1, the ids of the message blobs the model sees, in order; field 8, one turn blob per
//! prompt, whose steps carry the times the messages lack; field 9, the workspace as a `file://`
//! URI; and field 26, when the conversation started.
//!
//! Each step of a turn writes a new root and repoints the manifest at it; the old blobs stay.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use sqlx::SqliteConnection;
use sqlx::sqlite::SqliteConnectOptions;

use crate::db::{query_as, query_scalar};

/// A blob's id: the SHA-256 of its data.
pub type BlobId = [u8; 32];

/// The key prefix of a blob in `cursorDiskKV`.
const BLOB_KEY: &str = "agentKv:blob:";

/// `id` as the store writes it: lowercase hex.
#[must_use]
pub fn hex(id: &BlobId) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(64);
    for b in id {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// A blob id written as hex.
pub(crate) fn parse_id(text: &str) -> Option<BlobId> {
    if !text.is_ascii() || text.len() != 64 {
        return None;
    }
    let bytes: Option<Vec<u8>> =
        (0..64).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect();
    bytes?.try_into().ok()
}

/// Why the store could not be read.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlite(#[from] sqlx::Error),
    #[error("blob {0} is missing")]
    Missing(String),
    #[error("blob {0} is not valid protobuf")]
    Wire(String),
}

/// What the session's `ItemTable` records say of it.
#[derive(Debug, Clone, Default)]
pub struct Meta {
    pub root: Option<BlobId>,
    pub created_ms: Option<i64>,
    /// Where the session came from: `host-native`, or `migrated-from-renderer-cas` for one Grok
    /// Build copied from its older transcript when it was resumed.
    pub origin: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
}

impl Meta {
    /// Whether Grok Build copied the session from the transcript it kept before.
    #[must_use]
    pub fn migrated(&self) -> bool {
        self.origin.as_deref().is_some_and(|origin| origin.starts_with("migrated"))
    }
}

/// Protobuf wire format, as far as the store needs it.
pub mod wire {
    /// One field: its number and its value, and its bytes as encoded (key and value).
    pub struct Field<'a> {
        pub number: u32,
        pub value: Value<'a>,
        pub raw: &'a [u8],
    }

    pub enum Value<'a> {
        Varint(u64),
        Bytes(&'a [u8]),
        Fixed,
    }

    fn varint(buf: &[u8], at: &mut usize) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *buf.get(*at)?;
            *at += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    }

    /// The fields of `buf`, or `None` when it is not a protobuf message.
    #[must_use]
    pub fn fields(buf: &[u8]) -> Option<Vec<Field<'_>>> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < buf.len() {
            let start = at;
            let key = varint(buf, &mut at)?;
            let number = u32::try_from(key >> 3).ok().filter(|n| *n > 0)?;
            let value = match key & 7 {
                0 => Value::Varint(varint(buf, &mut at)?),
                1 | 5 => {
                    at += if key & 7 == 1 {
                        8
                    } else {
                        4
                    };
                    Value::Fixed
                }
                2 => {
                    let len = usize::try_from(varint(buf, &mut at)?).ok()?;
                    let end = at.checked_add(len).filter(|end| *end <= buf.len())?;
                    let bytes = &buf[at..end];
                    at = end;
                    Value::Bytes(bytes)
                }
                _ => return None,
            };
            if at > buf.len() {
                return None;
            }
            out.push(Field {
                number,
                value,
                raw: &buf[start..at],
            });
        }
        Some(out)
    }

    /// The first `number` field that is bytes.
    #[must_use]
    pub fn bytes<'a>(fields: &[Field<'a>], number: u32) -> Option<&'a [u8]> {
        fields.iter().find_map(|f| match f.value {
            Value::Bytes(b) if f.number == number => Some(b),
            _ => None,
        })
    }

    /// The first `number` field that is a varint.
    #[must_use]
    pub fn varint_of(fields: &[Field<'_>], number: u32) -> Option<u64> {
        fields.iter().find_map(|f| match f.value {
            Value::Varint(v) if f.number == number => Some(v),
            _ => None,
        })
    }

    /// The first `number` field that is a UTF-8 string.
    #[must_use]
    pub fn string(fields: &[Field<'_>], number: u32) -> Option<String> {
        std::str::from_utf8(bytes(fields, number)?).ok().map(str::to_owned)
    }

    pub fn put_bytes(out: &mut Vec<u8>, number: u32, bytes: &[u8]) {
        put_varint(out, (u64::from(number) << 3) | 2);
        put_varint(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
    }

    pub fn put_uint(out: &mut Vec<u8>, number: u32, value: u64) {
        put_varint(out, u64::from(number) << 3);
        put_varint(out, value);
    }

    pub fn put_double(out: &mut Vec<u8>, number: u32, value: f64) {
        put_varint(out, (u64::from(number) << 3) | 1);
        out.extend_from_slice(&value.to_le_bytes());
    }

    #[allow(clippy::cast_possible_truncation, reason = "each byte is seven bits of it")]
    fn put_varint(out: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            out.push((value as u8) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }
}

/// `ConversationStateStructure` field numbers.
const ROOT_MESSAGES: u32 = 1;
const ROOT_TURNS: u32 = 8;
const ROOT_WORKSPACES: u32 = 9;
const ROOT_STARTED_MS: u32 = 26;

/// What a reader takes from a root blob.
#[derive(Debug, Clone, Default)]
pub struct Root {
    /// The message blobs the model sees, in order.
    pub messages: Vec<BlobId>,
    /// One blob per prompt.
    pub turns: Vec<BlobId>,
    /// The session's workspace, its last `file://` URI.
    pub workspace: Option<PathBuf>,
    pub started_ms: Option<i64>,
}

fn ids(fields: &[wire::Field<'_>], number: u32) -> Vec<BlobId> {
    fields
        .iter()
        .filter(|f| f.number == number)
        .filter_map(|f| match f.value {
            wire::Value::Bytes(b) => BlobId::try_from(b).ok(),
            _ => None,
        })
        .collect()
}

impl Root {
    #[must_use]
    pub fn decode(blob: &[u8]) -> Option<Self> {
        let fields = wire::fields(blob)?;
        let workspace = fields
            .iter()
            .filter(|f| f.number == ROOT_WORKSPACES)
            .filter_map(|f| match f.value {
                wire::Value::Bytes(b) => std::str::from_utf8(b).ok(),
                _ => None,
            })
            .filter_map(|uri| url::Url::parse(uri).ok()?.to_file_path().ok())
            .next_back();
        Some(Self {
            messages: ids(&fields, ROOT_MESSAGES),
            turns: ids(&fields, ROOT_TURNS),
            workspace,
            started_ms: wire::varint_of(&fields, ROOT_STARTED_MS)
                .and_then(|v| i64::try_from(v).ok()),
        })
    }

    /// Root blob `blob` with its message list cut to its first `keep` and `append` after them,
    /// and its turns `turns`, every other field as it was; `None` when it holds fewer than
    /// `keep` messages.
    #[must_use]
    pub fn edit(blob: &[u8], keep: usize, append: &[BlobId], turns: &[BlobId]) -> Option<Vec<u8>> {
        let fields = wire::fields(blob)?;
        let mut out = Vec::with_capacity(blob.len() + (append.len() + turns.len()) * 34);
        let mut kept = Vec::new();
        for field in &fields {
            match field.number {
                ROOT_MESSAGES => kept.push(field.raw),
                ROOT_TURNS => {}
                _ => out.extend_from_slice(field.raw),
            }
        }
        for raw in kept.get(..keep)? {
            out.extend_from_slice(raw);
        }
        for id in append {
            wire::put_bytes(&mut out, ROOT_MESSAGES, id);
        }
        for id in turns {
            wire::put_bytes(&mut out, ROOT_TURNS, id);
        }
        Some(out)
    }

    #[cfg(test)]
    #[must_use]
    pub fn encode(messages: &[BlobId], workspace: Option<&Path>) -> Vec<u8> {
        let mut out = Vec::new();
        for id in messages {
            wire::put_bytes(&mut out, ROOT_MESSAGES, id);
        }
        if let Some(uri) = workspace.and_then(|w| url::Url::from_file_path(w).ok()) {
            wire::put_bytes(&mut out, ROOT_WORKSPACES, uri.as_str().as_bytes());
        }
        out
    }
}

/// When the steps of a session's turns happened, and the thinking they recorded, keyed by what
/// the message blobs name them by: a prompt by its request id, a tool call by its id, assistant
/// text by itself within its turn's request (two turns can say the same). A message blob says
/// none of it.
#[derive(Debug, Clone, Default)]
pub struct Timing {
    /// Request id → when the prompt was sent.
    pub prompts: HashMap<String, i64>,
    /// Tool call id → when it started and finished.
    pub calls: HashMap<String, (Option<i64>, Option<i64>)>,
    /// Assistant text, within its turn → when it started.
    texts: HashMap<String, i64>,
    /// The thinking before a step, by the step's key (`call:<id>` or `text:<text>`) within its
    /// turn, with when it started.
    thinking: HashMap<String, Vec<(String, Option<i64>)>>,
}

/// The key of `key` within the turn of request `request`.
fn scoped(request: &str, key: &str) -> String {
    format!("{request}\n{key}")
}

impl Timing {
    /// When assistant text `text` of the turn of request `request` started.
    #[must_use]
    pub fn text(&self, request: &str, text: &str) -> Option<i64> {
        self.texts.get(&scoped(request, text)).copied()
    }

    /// The thinking before the step `key` of the turn of request `request`.
    pub fn thinking(&self, request: &str, key: &str) -> &[(String, Option<i64>)] {
        self.thinking.get(&scoped(request, key)).map_or(&[], Vec::as_slice)
    }

    fn extend(&mut self, other: &Self) {
        self.prompts.extend(other.prompts.iter().map(|(k, v)| (k.clone(), *v)));
        self.calls.extend(other.calls.iter().map(|(k, v)| (k.clone(), *v)));
        self.texts.extend(other.texts.iter().map(|(k, v)| (k.clone(), *v)));
        self.thinking.extend(other.thinking.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
}

/// `AgentConversationTurnStructure` and the messages it points to.
pub(super) mod turn {
    pub const AGENT_TURN: u32 = 1;
    pub const USER_MESSAGE: u32 = 1;
    pub const STEPS: u32 = 2;
    pub const REQUEST_ID: u32 = 3;
    /// `AgentConversationTurnStructure.turn_id`, and the prompt's copy of it.
    pub const TURN_ID: u32 = 10;
    /// `UserMessage`: what was typed, the turn's id, and when it was sent.
    pub const PROMPT_TEXT: u32 = 1;
    pub const PROMPT_TURN_ID: u32 = 2;
    pub const PROMPT_STARTED: u32 = 25;
    pub const PROMPT_SENT: u32 = 26;
    /// `ConversationStep` cases.
    pub const STEP_ASSISTANT: u32 = 1;
    pub const STEP_TOOL: u32 = 2;
    pub const STEP_THINKING: u32 = 3;
    /// `ToolCall.tool_call_id`, `started_at_ms`, `completed_at_ms`.
    pub const CALL_ID: u32 = 57;
    pub const CALL_STARTED: u32 = 59;
    pub const CALL_DONE: u32 = 60;
}

fn ms(v: Option<u64>) -> Option<i64> {
    v.and_then(|v| i64::try_from(v).ok()).filter(|v| *v > 0)
}

/// What one turn blob points at: its prompt's blob, its steps' blobs, and its request id.
type TurnParts = (Option<BlobId>, Vec<BlobId>, Option<String>);

/// The [`TurnParts`] of one turn's blob.
pub(super) fn turn_parts(blob: &[u8]) -> Option<TurnParts> {
    let outer = wire::fields(blob)?;
    let agent = wire::fields(wire::bytes(&outer, turn::AGENT_TURN)?)?;
    let prompt = wire::bytes(&agent, turn::USER_MESSAGE).and_then(|b| BlobId::try_from(b).ok());
    Some((prompt, ids(&agent, turn::STEPS), wire::string(&agent, turn::REQUEST_ID)))
}

/// The timing of one turn, from its prompt's and steps' blobs.
fn turn_timing(request: Option<&str>, prompt: Option<&[u8]>, steps: &[&[u8]]) -> Timing {
    let mut timing = Timing::default();
    let turn = request.unwrap_or_default();
    if let (Some(request), Some(prompt)) = (request, prompt.and_then(wire::fields))
        && let Some(at) = ms(wire::varint_of(&prompt, turn::PROMPT_STARTED))
    {
        timing.prompts.insert(request.to_owned(), at);
    }
    let mut pending: Vec<(String, Option<i64>)> = Vec::new();
    for step in steps {
        let Some(step) = wire::fields(step) else {
            continue;
        };
        let key = if let Some(text) = wire::bytes(&step, turn::STEP_THINKING) {
            let Some(thinking) = wire::fields(text) else {
                continue;
            };
            let said = wire::string(&thinking, 1).unwrap_or_default();
            if !said.trim().is_empty() {
                pending.push((said, ms(wire::varint_of(&thinking, 3))));
            }
            continue;
        } else if let Some(text) = wire::bytes(&step, turn::STEP_ASSISTANT) {
            let Some(text) = wire::fields(text) else {
                continue;
            };
            let said = wire::string(&text, 1).unwrap_or_default();
            if let Some(at) = ms(wire::varint_of(&text, 2)) {
                timing.texts.entry(scoped(turn, &said)).or_insert(at);
            }
            format!("text:{said}")
        } else if let Some(call) = wire::bytes(&step, turn::STEP_TOOL) {
            let Some(call) = wire::fields(call) else {
                continue;
            };
            let Some(id) = wire::string(&call, turn::CALL_ID) else {
                continue;
            };
            let when = (
                ms(wire::varint_of(&call, turn::CALL_STARTED)),
                ms(wire::varint_of(&call, turn::CALL_DONE)),
            );
            timing.calls.insert(id.clone(), when);
            format!("call:{id}")
        } else {
            continue;
        };
        if !pending.is_empty() {
            timing.thinking.entry(scoped(turn, &key)).or_default().append(&mut pending);
        }
    }
    timing
}

/// The turns a reader has decoded, by blob id: a turn's blob changes with each of its steps, but
/// the steps' own blobs never do, so a live session decodes only what is new.
#[derive(Debug, Default)]
pub struct TurnCache {
    turns: HashMap<BlobId, Timing>,
}

/// Open the store at `path` for reading.
pub async fn connect_read(path: &Path) -> Result<SqliteConnection, sqlx::Error> {
    use sqlx::Connection as _;
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(Duration::from_secs(5));
    SqliteConnection::connect_with(&opts).await
}

/// The `ItemTable` record `agentHost:<name>`, as JSON.
pub async fn item(conn: &mut SqliteConnection, name: &str) -> Result<Option<Value>, StoreError> {
    let value: Option<Vec<u8>> = query_scalar("SELECT value FROM ItemTable WHERE key = ?")
        .bind(format!("agentHost:{name}"))
        .fetch_optional(&mut *conn)
        .await?;
    Ok(value.and_then(|v| serde_json::from_slice(&v).ok()))
}

/// The session's records; a `Meta` with no root before Grok Build has written one.
pub async fn read_meta(conn: &mut SqliteConnection) -> Result<Meta, StoreError> {
    let manifest = item(conn, "sessionManifest").await?.unwrap_or_default();
    let listing = item(conn, "listingProjection").await?.unwrap_or_default();
    let model = item(conn, "turnModel").await?.unwrap_or_default();
    let text = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Ok(Meta {
        root: text(&manifest, "latestRootBlobIdHex").as_deref().and_then(parse_id),
        created_ms: manifest.get("createdAtMs").and_then(Value::as_i64),
        origin: text(&manifest, "origin"),
        title: text(&listing, "title"),
        model: text(&model, "modelId"),
    })
}

/// The blobs of `ids` the store holds.
pub async fn blobs(
    conn: &mut SqliteConnection,
    ids: impl IntoIterator<Item = BlobId>,
) -> Result<HashMap<BlobId, Vec<u8>>, StoreError> {
    let wanted: Vec<String> = ids.into_iter().map(|id| format!("{BLOB_KEY}{}", hex(&id))).collect();
    let mut out = HashMap::with_capacity(wanted.len());
    for chunk in wanted.chunks(500) {
        let marks = vec!["?"; chunk.len()].join(",");
        let sql = format!("SELECT key, value FROM cursorDiskKV WHERE key IN ({marks})");
        let mut q = query_as::<_, (String, Vec<u8>)>(sqlx::AssertSqlSafe(sql));
        for key in chunk {
            q = q.bind(key);
        }
        for (key, data) in q.fetch_all(&mut *conn).await? {
            if let Some(id) = key.strip_prefix(BLOB_KEY).and_then(parse_id) {
                out.insert(id, data);
            }
        }
    }
    Ok(out)
}

/// One blob; [`StoreError::Missing`] when the store doesn't hold it.
pub async fn blob(conn: &mut SqliteConnection, id: BlobId) -> Result<Vec<u8>, StoreError> {
    blobs(conn, [id]).await?.remove(&id).ok_or_else(|| StoreError::Missing(hex(&id)))
}

/// A blob's id: the SHA-256 of `data`.
#[must_use]
pub fn blob_id(data: &[u8]) -> BlobId {
    use sha2::Digest as _;
    sha2::Sha256::digest(data).into()
}

/// Open the store at `path` for writing; it must be there.
pub async fn connect_write(path: &Path) -> Result<SqliteConnection, sqlx::Error> {
    use sqlx::Connection as _;
    let opts = SqliteConnectOptions::new().filename(path).busy_timeout(Duration::from_secs(5));
    SqliteConnection::connect_with(&opts).await
}

/// Store `data` as a blob, returning its id.
pub async fn put_blob(conn: &mut SqliteConnection, data: &[u8]) -> Result<BlobId, StoreError> {
    let id = blob_id(data);
    crate::db::query("INSERT OR IGNORE INTO cursorDiskKV (key, value) VALUES (?, ?)")
        .bind(format!("{BLOB_KEY}{}", hex(&id)))
        .bind(data)
        .execute(&mut *conn)
        .await?;
    Ok(id)
}

/// Write the `ItemTable` record `agentHost:<name>`, as Grok Build does: JSON text.
pub async fn write_item(
    conn: &mut SqliteConnection,
    name: &str,
    value: &Value,
) -> Result<(), StoreError> {
    crate::db::query("INSERT OR REPLACE INTO ItemTable (key, value) VALUES (?, ?)")
        .bind(format!("agentHost:{name}"))
        .bind(value.to_string())
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// A session as it stands: its records and root, the message blobs from `from` on, and the
/// timing of its turns.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub meta: Meta,
    pub root: Root,
    /// The message blobs of `root.messages`, by id (those the store holds).
    pub messages: HashMap<BlobId, Vec<u8>>,
    /// The request id of the last prompt before the messages read, when it was asked for.
    pub request: Option<String>,
    pub timing: Timing,
}

/// Read the session at `conn`, with the message blobs from position `from` of its list on, and
/// the timing of every turn `cache` hasn't decoded yet (merged into it). `None` before Grok
/// Build has written a root.
pub async fn snapshot(
    conn: &mut SqliteConnection,
    from: impl FnOnce(&Root) -> usize,
    want_request: bool,
    cache: &mut TurnCache,
) -> Result<Option<Snapshot>, StoreError> {
    let meta = read_meta(conn).await?;
    let Some(root_id) = meta.root else {
        return Ok(None);
    };
    let root_blob = blob(conn, root_id).await?;
    let root = Root::decode(&root_blob).ok_or_else(|| StoreError::Wire(hex(&root_id)))?;
    let start = from(&root).min(root.messages.len());
    // From the message before: what follows it names it.
    let messages = blobs(conn, root.messages[start.saturating_sub(1)..].iter().copied()).await?;
    let request = if want_request {
        request_before(conn, &root.messages, start).await?
    } else {
        None
    };

    let new: Vec<BlobId> =
        root.turns.iter().copied().filter(|id| !cache.turns.contains_key(id)).collect();
    if !new.is_empty() {
        let turn_blobs = blobs(conn, new.iter().copied()).await?;
        let parts: Vec<(BlobId, TurnParts)> =
            new.iter().filter_map(|id| Some((*id, turn_parts(turn_blobs.get(id)?)?))).collect();
        let inner: Vec<BlobId> = parts
            .iter()
            .flat_map(|(_, (prompt, steps, _))| prompt.iter().chain(steps).copied())
            .collect();
        let inner = blobs(conn, inner).await?;
        for (id, (prompt, steps, request)) in parts {
            let steps: Vec<&[u8]> =
                steps.iter().filter_map(|s| inner.get(s).map(Vec::as_slice)).collect();
            let prompt = prompt.and_then(|p| inner.get(&p)).map(Vec::as_slice);
            cache.turns.insert(id, turn_timing(request.as_deref(), prompt, &steps));
        }
    }
    let mut timing = Timing::default();
    for id in &root.turns {
        if let Some(turn) = cache.turns.get(id) {
            timing.extend(turn);
        }
    }
    cache.turns.retain(|id, _| root.turns.contains(id));
    Ok(Some(Snapshot {
        meta,
        root,
        messages,
        request,
        timing,
    }))
}

/// The request id of the last prompt in `list` before `end`, looked for in growing windows back
/// from it.
async fn request_before(
    conn: &mut SqliteConnection,
    list: &[BlobId],
    end: usize,
) -> Result<Option<String>, StoreError> {
    let (mut stop, mut window) = (end, 32);
    while stop > 0 {
        let start = stop.saturating_sub(window);
        let found = blobs(conn, list[start..stop].iter().copied()).await?;
        let request = list[start..stop].iter().rev().find_map(|id| prompt_request(found.get(id)?));
        if request.is_some() {
            return Ok(request);
        }
        (stop, window) = (start, window * 4);
    }
    Ok(None)
}

/// The request id of message blob `blob` when it is a prompt: only prompts carry one.
pub fn prompt_request(blob: &[u8]) -> Option<String> {
    let json: Value = serde_json::from_slice(blob).ok()?;
    json_request(&json).map(str::to_owned)
}

/// The request id of the turn the prompt `json` starts, as [`prompt_request`].
#[must_use]
pub fn json_request(json: &Value) -> Option<&str> {
    if json["role"] != "user" {
        return None;
    }
    json["providerOptions"]["cursor"]["requestId"].as_str()
}

#[cfg(test)]
pub(crate) mod tests {
    use rstest::rstest;

    use super::*;

    /// A workspace path absolute on this OS, as a `file://` URI needs.
    pub const WORKSPACE: &str = if cfg!(windows) {
        r"C:\w"
    } else {
        "/w"
    };

    pub use super::blob_id;

    /// A turn of request `request`, its prompt sent at `sent`, saying each text at its time: its
    /// blob, and the blobs it points at.
    #[must_use]
    pub fn turn_blob(request: &str, sent: u64, said: &[(&str, u64)]) -> (Vec<u8>, Vec<Vec<u8>>) {
        let mut prompt = Vec::new();
        wire::put_uint(&mut prompt, turn::PROMPT_STARTED, sent);
        let mut agent = Vec::new();
        wire::put_bytes(&mut agent, turn::USER_MESSAGE, &blob_id(&prompt));
        let mut inner = vec![prompt];
        for (text, at) in said {
            let mut assistant = Vec::new();
            wire::put_bytes(&mut assistant, 1, text.as_bytes());
            wire::put_uint(&mut assistant, 2, *at);
            let mut step = Vec::new();
            wire::put_bytes(&mut step, turn::STEP_ASSISTANT, &assistant);
            wire::put_bytes(&mut agent, turn::STEPS, &blob_id(&step));
            inner.push(step);
        }
        wire::put_bytes(&mut agent, turn::REQUEST_ID, request.as_bytes());
        let mut outer = Vec::new();
        wire::put_bytes(&mut outer, turn::AGENT_TURN, &agent);
        (outer, inner)
    }

    /// `root` listing `turns` as its turns too.
    pub fn with_turns(mut root: Vec<u8>, turns: &[BlobId]) -> Vec<u8> {
        for id in turns {
            wire::put_bytes(&mut root, ROOT_TURNS, id);
        }
        root
    }

    #[rstest]
    fn a_root_decodes_its_messages_turns_and_workspace() {
        let (a, b, c) = (blob_id(b"a"), blob_id(b"b"), blob_id(b"c"));
        let mut blob = Root::encode(&[a, b], Some(Path::new(WORKSPACE)));
        wire::put_uint(&mut blob, ROOT_STARTED_MS, 7);
        wire::put_bytes(&mut blob, ROOT_TURNS, &c);
        let root = Root::decode(&blob).unwrap();
        assert_eq!(root.messages, vec![a, b]);
        assert_eq!(root.turns, vec![c]);
        assert_eq!(root.workspace.as_deref(), Some(Path::new(WORKSPACE)));
        assert_eq!(root.started_ms, Some(7));
    }

    #[rstest]
    fn a_blob_id_round_trips_through_hex() {
        let id = blob_id(b"x");
        assert_eq!(parse_id(&hex(&id)), Some(id));
        assert_eq!(parse_id("zz"), None);
    }

    #[rstest]
    fn turn_timing_keys_steps_by_what_messages_name() {
        let mut prompt = Vec::new();
        wire::put_uint(&mut prompt, turn::PROMPT_STARTED, 100);
        let mut thinking = Vec::new();
        wire::put_bytes(&mut thinking, 1, b"hmm");
        wire::put_uint(&mut thinking, 3, 110);
        let mut think_step = Vec::new();
        wire::put_bytes(&mut think_step, turn::STEP_THINKING, &thinking);
        let mut call = Vec::new();
        wire::put_bytes(&mut call, turn::CALL_ID, b"c1");
        wire::put_uint(&mut call, turn::CALL_STARTED, 120);
        wire::put_uint(&mut call, turn::CALL_DONE, 130);
        let mut call_step = Vec::new();
        wire::put_bytes(&mut call_step, turn::STEP_TOOL, &call);
        let mut text = Vec::new();
        wire::put_bytes(&mut text, 1, b"done");
        wire::put_uint(&mut text, 2, 140);
        let mut text_step = Vec::new();
        wire::put_bytes(&mut text_step, turn::STEP_ASSISTANT, &text);

        let timing = turn_timing(Some("r1"), Some(&prompt), &[&think_step, &call_step, &text_step]);
        assert_eq!(timing.prompts["r1"], 100);
        assert_eq!(timing.calls["c1"], (Some(120), Some(130)));
        assert_eq!(timing.text("r1", "done"), Some(140));
        assert_eq!(timing.text("r2", "done"), None, "another turn's reply");
        assert_eq!(timing.thinking("r1", "call:c1"), [("hmm".to_owned(), Some(110))]);
    }
}
