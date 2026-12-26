//! Writing a conversation out for agy to resume.
//!
//! agy resumes a conversation from `conversations/<id>.db` under its app data directory: a SQLite
//! database (`user_version` 1) whose `steps` table holds each step as a protobuf `Step`, beside
//! the conversation's metadata. The messages below are the few fields of agy's own that atuin
//! writes, under agy's field numbers. agy indexes a conversation it finds there by itself, and
//! `agy --conversation <id>` resumes it.
//!
//! Each row becomes a step: a prompt, a model response (its thinking, text and tool calls) or one
//! tool's result, which names the call it answers. A call with no result recorded is answered
//! with a note saying so. A system row is a system message.
//!
//! agy writes its transcript only for the steps it takes itself, so the rows atuin wrote are
//! kept beside it, in `brain/<id>/atuin.json`, with the row each step was written from. The
//! reader yields them, and links the first step agy adds to the one before it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use prost::Message as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};
use sqlx::{Connection, Sqlite, SqliteConnection};

use crate::db::query;
use crate::harnesstools::rehydrate::{
    Flatten, RehydrateError, RehydrateMessage, RehydrateSession, UNCAPTURED_OUTPUT,
    flatten_uncaptured_calls,
};
use crate::harnesstools::resume::is_plain_name;
use crate::harnesstools::session::{Content, Role, StopReason};
use crate::path::PathBufExt as _;

/// The file beside a conversation atuin wrote that holds the rows it was written from.
pub(crate) const SIDECAR: &str = "atuin.json";

/// What a call with no recorded result is answered with.
const NO_RESULT: &str = "(no result was recorded for this call)";

/// The tables of a conversation's database, as agy creates them.
const SCHEMA: &str = "
CREATE TABLE `trajectory_meta` (`trajectory_id` text,`cascade_id` text,`trajectory_type` \
                      integer,`source` integer,PRIMARY KEY (`trajectory_id`));
CREATE TABLE `steps` (`idx` integer,`step_type` integer NOT NULL DEFAULT 0,`status` integer NOT \
                      NULL DEFAULT 0,`has_subtrajectory` numeric NOT NULL DEFAULT \
                      false,`metadata` blob,`error_details` blob,`permissions` \
                      blob,`task_details` blob,`render_info` blob,`step_payload` \
                      blob,`step_format` integer NOT NULL DEFAULT 0,PRIMARY KEY (`idx`));
CREATE INDEX `idx_steps_status` ON `steps`(`status`);
CREATE INDEX `idx_steps_step_type` ON `steps`(`step_type`);
CREATE TABLE `gen_metadata` (`idx` integer,`data` blob,`size` integer NOT NULL DEFAULT 0,PRIMARY \
                      KEY (`idx`));
CREATE TABLE `executor_metadata` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
CREATE TABLE `parent_references` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
CREATE TABLE `trajectory_metadata_blob` (`id` text DEFAULT \"main\",`data` blob,PRIMARY KEY \
                      (`id`));
CREATE TABLE `battle_mode_infos` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
PRAGMA user_version = 1;
";

/// agy's own messages, as far as atuin writes them (`gemini_coder.Step` and what it holds).
pub(super) mod pb {
    use std::collections::HashMap;

    /// `CortexStepType`.
    pub const USER_INPUT: i32 = 14;
    pub const PLANNER_RESPONSE: i32 = 15;
    pub const SYSTEM_MESSAGE: i32 = 101;
    pub const GENERIC: i32 = 132;
    /// `CortexStepStatus`.
    pub const DONE: i32 = 3;
    pub const ERROR: i32 = 4;
    /// `CortexStepSource`.
    pub const MODEL: i32 = 2;
    pub const USER_EXPLICIT: i32 = 4;
    pub const SYSTEM: i32 = 5;
    /// `trajectory_meta`: a cascade, from the CLI, as agy writes its own.
    pub const TRAJECTORY_TYPE: i32 = 4;
    pub const TRAJECTORY_SOURCE: i32 = 17;

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct Timestamp {
        #[prost(int64, tag = "1")]
        pub seconds: i64,
        #[prost(int32, tag = "2")]
        pub nanos: i32,
    }

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct Step {
        #[prost(int32, tag = "1")]
        pub r#type: i32,
        #[prost(int32, tag = "4")]
        pub status: i32,
        #[prost(message, optional, tag = "5")]
        pub metadata: Option<StepMetadata>,
        #[prost(message, optional, tag = "19")]
        pub user_input: Option<UserInput>,
        #[prost(message, optional, tag = "20")]
        pub planner_response: Option<PlannerResponse>,
        #[prost(message, optional, tag = "114")]
        pub system_message: Option<SystemMessage>,
        #[prost(message, optional, tag = "140")]
        pub generic: Option<Generic>,
    }

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct StepMetadata {
        #[prost(message, optional, tag = "1")]
        pub created_at: Option<Timestamp>,
        #[prost(int32, tag = "3")]
        pub source: i32,
        #[prost(message, optional, tag = "4")]
        pub tool_call: Option<ToolCall>,
        #[prost(message, optional, tag = "8")]
        pub completed_at: Option<Timestamp>,
        #[prost(message, optional, tag = "20")]
        pub source_trajectory_step_info: Option<StepInfo>,
    }

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct StepInfo {
        #[prost(string, tag = "1")]
        pub trajectory_id: String,
        #[prost(uint32, tag = "2")]
        pub step_index: u32,
        #[prost(string, tag = "4")]
        pub cascade_id: String,
    }

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct UserInput {
        #[prost(string, tag = "2")]
        pub user_response: String,
        #[prost(message, repeated, tag = "3")]
        pub items: Vec<TextItem>,
    }

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct TextItem {
        #[prost(string, tag = "1")]
        pub text: String,
    }

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct PlannerResponse {
        #[prost(string, tag = "1")]
        pub response: String,
        #[prost(string, tag = "3")]
        pub thinking: String,
        #[prost(message, repeated, tag = "7")]
        pub tool_calls: Vec<ToolCall>,
    }

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct ToolCall {
        #[prost(string, tag = "1")]
        pub id: String,
        #[prost(string, tag = "2")]
        pub name: String,
        #[prost(string, tag = "3")]
        pub arguments_json: String,
    }

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct SystemMessage {
        #[prost(string, tag = "1")]
        pub message: String,
    }

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct Generic {
        #[prost(map = "string, string", tag = "1")]
        pub args: HashMap<String, String>,
        #[prost(message, optional, tag = "2")]
        pub result: Option<GenericResult>,
    }

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct GenericResult {
        #[prost(string, tag = "1")]
        pub result: String,
    }

    /// `CortexTrajectoryMetadata`.
    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct TrajectoryMetadata {
        #[prost(message, repeated, tag = "1")]
        pub workspaces: Vec<Workspace>,
        #[prost(message, optional, tag = "2")]
        pub created_at: Option<Timestamp>,
        #[prost(string, tag = "6")]
        pub root_conversation_id: String,
        #[prost(string, repeated, tag = "7")]
        pub workspace_uris: Vec<String>,
    }

    /// A `conversation_summaries` row's `raw_summary`, read only for the call that started a
    /// subagent. The other fields are left undeclared, so a field of an unexpected shape can't
    /// fail the read.
    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct SummarySpawn {
        /// Its `TrajectoryMetadata`.
        #[prost(message, optional, tag = "17")]
        pub trajectory: Option<SpawnTrajectory>,
    }

    /// The part of a [`TrajectoryMetadata`] that says what started a subagent.
    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct SpawnTrajectory {
        #[prost(message, optional, tag = "12")]
        pub spawn: Option<Spawn>,
    }

    /// What started a subagent's conversation.
    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct Spawn {
        #[prost(message, optional, tag = "1")]
        pub invocation: Option<Invocation>,
    }

    /// The tool call that started a subagent. Its field 2 is the step index of the call, its
    /// field 3 the call itself (a [`ToolCall`]), and its field 4 the task's description.
    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct Invocation {
        /// The conversation that made the call.
        #[prost(string, tag = "1")]
        pub conversation_id: String,
    }

    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct Workspace {
        #[prost(string, tag = "1")]
        pub workspace_folder_absolute_uri: String,
    }

    /// `CortexTrajectoryReference`: the conversation a fork was made from.
    #[derive(Clone, PartialEq, Eq, prost::Message)]
    pub struct Reference {
        #[prost(string, tag = "6")]
        pub conversation_id: String,
    }
}

/// What `brain/<id>/atuin.json` holds.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Sidecar {
    pub title: Option<String>,
    #[serde(default)]
    pub git_branch: Option<String>,
    /// The row each step was written from, by step index.
    pub steps: Vec<String>,
    /// The rows written, as capture holds them.
    pub rows: Vec<WrittenRow>,
}

impl Sidecar {
    /// The sidecar in conversation directory `dir`, `None` when atuin didn't write the
    /// conversation.
    pub(crate) fn read(dir: &Path) -> Option<Self> {
        let bytes = std::fs::read(dir.to_path_buf().joined(SIDECAR)).ok()?;
        serde_json::from_slice(&bytes)
            .inspect_err(|err| tracing::warn!(%err, dir = %dir.display(), "unreadable atuin.json"))
            .ok()
    }
}

/// A row atuin wrote.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WrittenRow {
    pub id: String,
    pub parent: Option<String>,
    pub role: Role,
    pub time: Timestamp,
    pub content: Vec<Content>,
    pub model: Option<String>,
    pub stop: Option<StopReason>,
    pub cwd: Option<PathBuf>,
    pub git_branch: Option<String>,
}

impl From<&RehydrateMessage> for WrittenRow {
    fn from(row: &RehydrateMessage) -> Self {
        Self {
            id: row.source_id.clone(),
            parent: row.parent_source_id.clone(),
            role: row.role.clone(),
            time: row.timestamp,
            content: row.content.clone(),
            model: row.model.clone(),
            stop: row.stop_reason.clone(),
            cwd: row.cwd.clone(),
            git_branch: row.git_branch.clone(),
        }
    }
}

/// Write `session` under agy's app data directory `app`, returning its database.
pub(crate) async fn rehydrate(
    app: &Path,
    session: &RehydrateSession,
) -> Result<PathBuf, RehydrateError> {
    let id = &session.id;
    if !is_plain_name(id) {
        return Err(RehydrateError::Other(format!("{id} is not an id agy can resume")));
    }
    let brain = app.to_path_buf().joined("brain");
    if let Some(existing) = super::session::locate(&brain, id) {
        return Err(RehydrateError::AlreadyExists(existing));
    }
    let conversations = app.to_path_buf().joined("conversations");
    let db = conversations.clone().joined(format!("{id}.db"));
    let steps = steps(&session.messages);
    if steps.is_empty() {
        return Err(RehydrateError::Other("there's nothing to write".to_owned()));
    }
    let sidecar = Sidecar {
        title: session.title.clone(),
        git_branch: session.git_branch.clone(),
        steps: steps.iter().map(|(row, _)| row.clone()).collect(),
        rows: session.messages.iter().map(WrittenRow::from).collect(),
    };

    let dir = brain.joined(id);
    tokio::fs::create_dir_all(&dir).await?;
    tokio::fs::create_dir_all(&conversations).await?;
    let nonce = uuid::Uuid::new_v4().simple();
    // Written whole beside it first, so agy never lists a conversation half written.
    let partial = conversations.joined(format!(".{id}.{nonce}.db.atuin"));
    let sidecar_bytes = serde_json::to_vec(&sidecar).map_err(std::io::Error::other)?;
    let sidecar_tmp = dir.clone().joined(format!(".{SIDECAR}.{nonce}.atuin"));
    let sidecar_path = dir.joined(SIDECAR);
    let written = async {
        write_db(&partial, session, steps).await?;
        // Claim `db` atomically before touching shared files so a losing concurrent restore
        // never overwrites or deletes the winner's sidecar.
        match tokio::fs::hard_link(&partial, &db).await {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(RehydrateError::AlreadyExists(db.clone()));
            }
            Err(err) => return Err(err.into()),
        }
        let _ = tokio::fs::remove_file(&partial).await;
        let sidecar_written = async {
            tokio::fs::write(&sidecar_tmp, &sidecar_bytes).await?;
            tokio::fs::rename(&sidecar_tmp, &sidecar_path).await
        }
        .await;
        if let Err(err) = sidecar_written {
            let _ = tokio::fs::remove_file(&db).await;
            return Err(err.into());
        }
        Ok(db.clone())
    }
    .await;
    if written.is_err() {
        let _ = tokio::fs::remove_file(&partial).await;
        let _ = tokio::fs::remove_file(&sidecar_tmp).await;
    }
    written
}

async fn write_db(
    path: &Path,
    session: &RehydrateSession,
    steps: Vec<(String, pb::Step)>,
) -> Result<(), RehydrateError> {
    let other = |e: sqlx::Error| RehydrateError::Other(format!("writing agy's database: {e}"));
    let _ = tokio::fs::remove_file(path).await;
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Delete);
    let mut conn = SqliteConnection::connect_with(&opts).await.map_err(other)?;
    let trajectory = uuid::Uuid::new_v4().to_string();
    let workspace = url::Url::from_file_path(&session.cwd)
        .map_or_else(|()| format!("file://{}", session.cwd.display()), String::from);
    let meta = pb::TrajectoryMetadata {
        workspaces: vec![pb::Workspace {
            workspace_folder_absolute_uri: workspace.clone(),
        }],
        created_at: Some(timestamp(session.started_at)),
        root_conversation_id: session.id.clone(),
        workspace_uris: vec![workspace],
    };
    let mut tx = conn.begin().await.map_err(other)?;
    sqlx::raw_sql(SCHEMA).execute(&mut *tx).await.map_err(other)?;
    query::<Sqlite>("INSERT INTO trajectory_meta VALUES (?1, ?2, ?3, ?4)")
        .bind(&trajectory)
        .bind(&session.id)
        .bind(pb::TRAJECTORY_TYPE)
        .bind(pb::TRAJECTORY_SOURCE)
        .execute(&mut *tx)
        .await
        .map_err(other)?;
    query::<Sqlite>("INSERT INTO trajectory_metadata_blob VALUES ('main', ?1)")
        .bind(meta.encode_to_vec())
        .execute(&mut *tx)
        .await
        .map_err(other)?;
    if let Some(fork) = &session.fork_of {
        let reference = pb::Reference {
            conversation_id: fork.id.clone(),
        };
        query::<Sqlite>("INSERT INTO parent_references VALUES (0, ?1)")
            .bind(reference.encode_to_vec())
            .execute(&mut *tx)
            .await
            .map_err(other)?;
    }
    for (index, (_, mut step)) in steps.into_iter().enumerate() {
        let index = u32::try_from(index).map_err(|e| RehydrateError::Other(e.to_string()))?;
        if let Some(metadata) = step.metadata.as_mut() {
            metadata.source_trajectory_step_info = Some(pb::StepInfo {
                trajectory_id: trajectory.clone(),
                step_index: index,
                cascade_id: session.id.clone(),
            });
        }
        let metadata = step.metadata.as_ref().map(prost::Message::encode_to_vec);
        query::<Sqlite>(
            "INSERT INTO steps (idx, step_type, status, metadata, step_payload) VALUES (?1, ?2, \
             ?3, ?4, ?5)",
        )
        .bind(index)
        .bind(step.r#type)
        .bind(step.status)
        .bind(metadata)
        .bind(step.encode_to_vec())
        .execute(&mut *tx)
        .await
        .map_err(other)?;
    }
    tx.commit().await.map_err(other)?;
    conn.close().await.map_err(other)?;
    Ok(())
}

fn timestamp(at: Timestamp) -> pb::Timestamp {
    pb::Timestamp {
        seconds: at.as_second(),
        nanos: at.subsec_nanosecond(),
    }
}

/// A step of `kind` from `source`, at `at`.
fn step(kind: i32, source: i32, at: Timestamp) -> pb::Step {
    pb::Step {
        r#type: kind,
        status: pb::DONE,
        metadata: Some(pb::StepMetadata {
            created_at: Some(timestamp(at)),
            completed_at: Some(timestamp(at)),
            source,
            ..pb::StepMetadata::default()
        }),
        ..pb::Step::default()
    }
}

/// A tool's result, answering `call`.
fn result(call: &pb::ToolCall, output: String, error: bool, at: Timestamp) -> pb::Step {
    let mut result = step(pb::GENERIC, pb::MODEL, at);
    if error {
        result.status = pb::ERROR;
    }
    if let Some(metadata) = result.metadata.as_mut() {
        metadata.tool_call = Some(call.clone());
    }
    let args: HashMap<String, Value> =
        serde_json::from_str(&call.arguments_json).unwrap_or_default();
    result.generic = Some(pb::Generic {
        args: args
            .into_iter()
            .map(|(k, v)| match v {
                Value::String(s) => (k, s),
                v => (k, v.to_string()),
            })
            .collect(),
        result: Some(pb::GenericResult { result: output }),
    });
    result
}

/// The steps `rows` make, each with the row it was written from, every call answered.
fn steps(rows: &[RehydrateMessage]) -> Vec<(String, pb::Step)> {
    let rows = flatten_uncaptured_calls(rows, &Flatten::Runs);
    let mut out: Vec<(String, pb::Step)> = Vec::new();
    // The calls the last model response made that have no result yet, in order, with its row.
    let mut open: Vec<pb::ToolCall> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut caller = String::new();
    let close = |open: &mut Vec<pb::ToolCall>,
                 seen: &mut HashSet<String>,
                 out: &mut Vec<(String, pb::Step)>,
                 caller: &str| {
        let at = out.last().and_then(|(_, s)| s.metadata.as_ref()?.created_at.clone());
        let at = at.and_then(|t| Timestamp::new(t.seconds, t.nanos).ok());
        for call in open.drain(..) {
            seen.insert(call.id.clone());
            let answer =
                result(&call, NO_RESULT.to_owned(), false, at.unwrap_or(Timestamp::UNIX_EPOCH));
            out.push((caller.to_owned(), answer));
        }
    };
    for row in &rows {
        let mut text = Vec::new();
        let mut thinking = Vec::new();
        let mut calls = Vec::new();
        for block in &row.content {
            match block {
                Content::Text(t) | Content::Summary(t) if !t.trim().is_empty() => {
                    text.push(t.clone());
                }
                Content::Error(e) if !e.trim().is_empty() => text.push(format!("[error: {e}]")),
                Content::Reasoning(r) if !r.trim().is_empty() => thinking.push(r.clone()),
                Content::ToolUse(call) => calls.push(pb::ToolCall {
                    id: call.id.to_string(),
                    name: call.name.clone(),
                    arguments_json: match &call.input {
                        Value::String(raw) => raw.clone(),
                        input => input.to_string(),
                    },
                }),
                Content::ToolResult(answer) => {
                    let output = answer
                        .output_text()
                        .map_or_else(|| UNCAPTURED_OUTPUT.to_owned(), |t| t.into_owned());
                    if let Some(at) = open.iter().position(|c| c.id == answer.call.as_ref()) {
                        let call = open.remove(at);
                        seen.insert(call.id.clone());
                        out.push((
                            row.source_id.clone(),
                            result(&call, output, answer.error, row.timestamp),
                        ));
                    } else if seen.contains(answer.call.as_ref()) {
                        // A background task completion arriving after an intermediate turn goes
                        // back in as a system message, as agy itself records it.
                        let mut message = step(pb::SYSTEM_MESSAGE, pb::SYSTEM, row.timestamp);
                        if answer.error {
                            message.status = pb::ERROR;
                        }
                        message.system_message = Some(pb::SystemMessage { message: output });
                        out.push((row.source_id.clone(), message));
                    }
                }
                _ => {}
            }
        }
        if row.role == Role::Assistant {
            if text.is_empty() && thinking.is_empty() && calls.is_empty() {
                continue;
            }
            close(&mut open, &mut seen, &mut out, &caller);
            let mut response = step(pb::PLANNER_RESPONSE, pb::MODEL, row.timestamp);
            response.planner_response = Some(pb::PlannerResponse {
                response: text.join("\n\n"),
                thinking: thinking.join("\n\n"),
                tool_calls: calls.clone(),
            });
            out.push((row.source_id.clone(), response));
            open = calls;
            caller.clone_from(&row.source_id);
            continue;
        }
        if text.is_empty() {
            continue;
        }
        let text = text.join("\n\n");
        let message = if row.role == Role::System {
            let mut message = step(pb::SYSTEM_MESSAGE, pb::SYSTEM, row.timestamp);
            message.system_message = Some(pb::SystemMessage { message: text });
            message
        } else {
            close(&mut open, &mut seen, &mut out, &caller);
            let mut prompt = step(pb::USER_INPUT, pb::USER_EXPLICIT, row.timestamp);
            prompt.user_input = Some(pb::UserInput {
                user_response: text.clone(),
                items: vec![pb::TextItem { text }],
            });
            prompt
        };
        out.push((row.source_id.clone(), message));
    }
    close(&mut open, &mut seen, &mut out, &caller);
    out
}

#[cfg(test)]
pub(crate) mod tests;
