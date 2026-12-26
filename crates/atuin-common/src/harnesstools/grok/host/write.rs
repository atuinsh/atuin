//! Writing synced rows into a session Grok Build's agent host keeps (see [`super::store`]), so
//! `grok --resume` goes on with them.
//!
//! - **Messages and turns.** The model sees the root's message list, and Grok Build shows its
//!   turns. A write adds a message blob per row, as the Cursor agent writes them (AI SDK JSON), a
//!   turn per prompt whose steps say what its replies said and called, and a new root: the old one
//!   with them after its own, every other field as it was. Rows before the first prompt written
//!   go on as steps of the session's last turn.
//! - **Each message names its row**: `providerOptions.atuin.id`, the source id it was captured
//!   under, and `providerOptions.atuin.ts`, its time. Re-captured, it reads back as that row, so
//!   nothing is pushed again.
//! - **Calls show as Grok Build's own** where it has a tool that does the same:
//!   shell commands, file reads, globs, and the edits a call made, with their diffs, from the
//!   patches captured with it. Other calls show as MCP calls of an `atuin` server. The model sees
//!   each call and its result as it was.
//! - **Prompts are wrapped** in `<user_query>`, as Grok Build sends them; context rows (a
//!   compaction's summary, a continuation's marker) are written as context it sends the same way,
//!   and reasoning is dropped, as its provider signature can't be made up.
//! - **One transaction**, so Grok Build reads the session as it was or with all of it, and only
//!   while its root is still the one the rows were checked against. The session's `meta.json`,
//!   which names the root too, follows.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{Value, json};
use sqlx::SqliteConnection;

use super::store::{self, BlobId, Root, StoreError, turn, wire};
use crate::harnesstools::rehydrate::{
    Flatten, RehydrateMessage, UNCAPTURED_OUTPUT, flatten_uncaptured_calls,
};
use crate::harnesstools::session::{Change, Content, FilePatch, Patch, Role};

/// The MCP server written calls are shown under.
const SERVER: &str = "atuin";

/// `ToolCall.mcp_tool_call` and what it holds: the call (its name as the model saw it, its
/// arguments, its id, its server and tool), its result, and what it is shown as.
const STEP_MCP: u32 = 15;
mod mcp {
    pub const CALL: u32 = 1;
    pub const RESULT: u32 = 2;
    pub const LABEL: u32 = 3;
    pub const NAME: u32 = 1;
    pub const ARG: u32 = 2;
    pub const ID: u32 = 3;
    pub const SERVER: u32 = 4;
    pub const TOOL: u32 = 5;
    pub const SERVER_NAME: u32 = 9;
}

/// Grok Build's own tools, as `ToolCall` fields, and the fields of their calls: each has its
/// arguments and its result, whose `success` (or `failure`, a shell's) says what it did.
mod native {
    pub const SHELL: u32 = 1;
    pub const GLOB: u32 = 4;
    pub const READ: u32 = 8;
    pub const EDIT: u32 = 12;
    pub const ARGS: u32 = 1;
    pub const RESULT: u32 = 2;
    pub const SUCCESS: u32 = 1;
    /// A shell's `failure`, and the `error` of every other tool, whose first field says it.
    pub const FAILURE: u32 = 2;
    pub const ERROR_TEXT: u32 = 1;
    /// `ShellToolCall.description`, and `ShellArgs`, `ShellSuccess`/`ShellFailure`.
    pub const SHELL_LABEL: u32 = 3;
    pub const SHELL_COMMAND: u32 = 1;
    pub const SHELL_CALL_ID: u32 = 4;
    pub const SHELL_DESCRIPTION: u32 = 15;
    pub const SHELL_EXIT: u32 = 3;
    pub const SHELL_STDOUT: u32 = 5;
    /// `interleaved_output`, of a success and of a failure.
    pub const SHELL_OUTPUT: u32 = 10;
    pub const SHELL_FAILED_OUTPUT: u32 = 9;
    /// `ReadToolArgs`, `ReadToolSuccess`.
    pub const READ_PATH: u32 = 1;
    pub const READ_CONTENT: u32 = 1;
    pub const READ_LINES: u32 = 4;
    pub const READ_RESULT_PATH: u32 = 7;
    /// `GlobToolArgs`, `GlobToolSuccess`.
    pub const GLOB_PATTERN: u32 = 2;
    pub const GLOB_RESULT_PATTERN: u32 = 1;
    pub const GLOB_FILES: u32 = 3;
    pub const GLOB_TOTAL: u32 = 4;
    /// `EditArgs` (a `write`, or a `str_replace` of `old_string`), `EditSuccess`.
    pub const EDIT_PATH: u32 = 1;
    pub const EDIT_CONTENT: u32 = 6;
    pub const EDIT_WRITE: u32 = 8;
    pub const EDIT_REPLACE: u32 = 9;
    pub const REPLACE_INPUT: u32 = 1;
    pub const REPLACE_OLD: u32 = 1;
    pub const EDITED_PATH: u32 = 1;
    pub const EDITED_ADDED: u32 = 3;
    pub const EDITED_REMOVED: u32 = 4;
    pub const EDITED_DIFF: u32 = 5;
    pub const EDITED_MESSAGE: u32 = 8;
}

/// Why a write was refused.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("the session changed since it was read")]
    Changed,
    #[error("the session holds fewer messages than where it is cut")]
    Short,
}

impl From<sqlx::Error> for WriteError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(e.into())
    }
}

/// What a written prompt says: Grok Build's wrapper around what the user typed.
fn prompt(text: &str) -> String {
    format!("<user_query>\n{text}\n</user_query>")
}

/// What a prompt written by [`prompt`] says.
fn typed(text: &str) -> Option<&str> {
    text.strip_prefix("<user_query>\n")?.strip_suffix("\n</user_query>")
}

/// The atuin row a written message is: its source id and time.
fn atuin(m: &RehydrateMessage) -> Value {
    json!({"atuin": {"id": m.source_id, "ts": m.timestamp.as_millisecond()}})
}

/// The message JSON `rows` are written as, each with the source id of the row it is. A row with
/// nothing a message can carry (merged into a reply as a note, a system row with no text) is
/// written as none: the message before it records it (`providerOptions.atuin.merged`, the first
/// message for a row before any), so the session says which synced rows it holds.
#[must_use]
pub fn messages(rows: &[RehydrateMessage]) -> Vec<(String, Value)> {
    let rows = flatten_uncaptured_calls(rows, &Flatten::Notes {
        host: &|_, _| true,
        own: &|_| true,
    });
    // The changes each call made, on whichever row has them: a reader can give a call's edits
    // to the reply after it.
    let patches: HashMap<String, &Patch> = rows
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|c| match c {
            Content::Patch(patch) => Some((patch.call.to_string(), patch)),
            _ => None,
        })
        .collect();
    let mut tools: HashMap<String, String> = HashMap::new();
    let mut out: Vec<(String, Value)> = Vec::new();
    let mut merged: Vec<(String, Option<usize>)> = Vec::new();
    for m in &rows {
        let before = out.len();
        if let Some(results) = tool_results(m, &tools, &patches) {
            out.push((m.source_id.clone(), results));
        }
        if let Some(json) = message(m, &mut tools) {
            out.push((m.source_id.clone(), json));
        }
        if out.len() == before {
            merged.push((m.source_id.clone(), before.checked_sub(1)));
        }
    }
    for (row, into) in merged {
        let Some(at) = into.or((!out.is_empty()).then_some(0)) else {
            continue;
        };
        let into = out[at].0.clone();
        out[at].1["providerOptions"]["atuin"]["merged"][row] = Value::String(into);
    }
    out
}

/// The message row `m` is (but its tool results: [`tool_results`]), naming the calls it makes in
/// `tools`; `None` when it has nothing a message carries.
fn message(m: &RehydrateMessage, tools: &mut HashMap<String, String>) -> Option<Value> {
    let text = |c: &Content| match c {
        Content::Text(text) | Content::Summary(text) if !text.trim().is_empty() => {
            Some(text.clone())
        }
        _ => None,
    };
    let (role, parts): (&str, Vec<Value>) = match m.role {
        Role::User => {
            let parts = m
                .content
                .iter()
                .filter_map(|c| match c {
                    Content::Text(text) => Some(json!({"type": "text", "text": prompt(text)})),
                    _ => None,
                })
                .collect();
            ("user", parts)
        }
        Role::Assistant => {
            let parts = m
                .content
                .iter()
                .filter_map(|c| match c {
                    Content::Error(said) if !said.trim().is_empty() => {
                        Some(json!({"type": "text", "text": said}))
                    }
                    Content::ToolUse(call) => {
                        tools.insert(call.id.to_string(), call.name.clone());
                        Some(json!({
                            "type": "tool-call",
                            "toolCallId": call.id.to_string(),
                            "toolName": call.name,
                            "args": call.input,
                        }))
                    }
                    c => text(c).map(|said| json!({"type": "text", "text": said})),
                })
                .collect();
            ("assistant", parts)
        }
        // Context, as Grok Build sends its own.
        Role::System | Role::Other(_) => {
            let said: Vec<String> = m.content.iter().filter_map(text).collect();
            if said.is_empty() {
                return None;
            }
            ("user", vec![json!({"type": "text", "text": said.join("\n\n")})])
        }
        Role::Tool => return None,
    };
    (!parts.is_empty())
        .then(|| json!({"role": role, "content": parts, "providerOptions": atuin(m)}))
}

/// A `tool` message of the results in `m`, each named by the call it answers (`tools`): a tool
/// row's, or a user row's, where a harness sends tool output back as a prompt (Claude Code).
fn tool_results(
    m: &RehydrateMessage,
    tools: &HashMap<String, String>,
    patches: &HashMap<String, &Patch>,
) -> Option<Value> {
    let parts: Vec<Value> = m
        .content
        .iter()
        .filter_map(|c| match c {
            Content::ToolResult(result) => {
                let call = result.call.to_string();
                let output = result
                    .output_text()
                    .map_or_else(|| UNCAPTURED_OUTPUT.to_owned(), std::borrow::Cow::into_owned);
                Some(json!({
                    "type": "tool-result",
                    "toolCallId": call,
                    "toolName": tools.get(&call).cloned().unwrap_or_default(),
                    "result": output,
                    "isError": result.error,
                }))
            }
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    // The changes each call made, which Grok Build's own diff can't say for a result atuin wrote.
    let mut options = atuin(m);
    for c in &m.content {
        if let Content::ToolResult(result) = c
            && let Some(patch) = patches.get(&result.call.to_string())
        {
            options["atuin"]["patches"][result.call.to_string()] = json!(patch);
        }
    }
    Some(json!({"role": "tool", "content": parts, "providerOptions": options}))
}

/// One turn to write: its prompt's blob, its steps' blobs, and its request id.
struct NewTurn {
    request: String,
    id: String,
    prompt: Vec<u8>,
    steps: Vec<Vec<u8>>,
}

/// `value` as a `google.protobuf.Value`.
fn proto_value(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    match value {
        Value::Null => wire::put_uint(&mut out, 1, 0),
        Value::Bool(b) => wire::put_uint(&mut out, 4, u64::from(*b)),
        Value::Number(n) => wire::put_double(&mut out, 2, n.as_f64().unwrap_or_default()),
        Value::String(s) => wire::put_bytes(&mut out, 3, s.as_bytes()),
        Value::Array(items) => {
            let mut list = Vec::new();
            for item in items {
                wire::put_bytes(&mut list, 1, &proto_value(item));
            }
            wire::put_bytes(&mut out, 6, &list);
        }
        Value::Object(fields) => {
            let mut fields_out = Vec::new();
            for (key, value) in fields {
                wire::put_bytes(&mut fields_out, 1, &entry(key, value));
            }
            wire::put_bytes(&mut out, 5, &fields_out);
        }
    }
    out
}

/// One entry of a `map<string, google.protobuf.Value>`.
fn entry(key: &str, value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    wire::put_bytes(&mut out, 1, key.as_bytes());
    wire::put_bytes(&mut out, 2, &proto_value(value));
    out
}

/// The step of assistant text `said`, at `at`.
fn text_step(said: &str, at: u64) -> Vec<u8> {
    let mut text = Vec::new();
    wire::put_bytes(&mut text, 1, said.as_bytes());
    wire::put_uint(&mut text, 2, at);
    wire::put_uint(&mut text, 3, at);
    let mut step = Vec::new();
    wire::put_bytes(&mut step, turn::STEP_ASSISTANT, &text);
    step
}

/// `fields` as a message: each a field number and its bytes, or a number.
fn message_of(fields: &[(u32, Field<'_>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (number, field) in fields {
        match field {
            Field::Bytes(bytes) => wire::put_bytes(&mut out, *number, bytes),
            Field::Uint(n) => wire::put_uint(&mut out, *number, *n),
        }
    }
    out
}

enum Field<'a> {
    Bytes(&'a [u8]),
    Uint(u64),
}

/// The step of call `id`: its `ToolCall` field `tool`, holding `call`.
fn tool_step(tool: u32, call: &[u8], id: &str, at: u64) -> Vec<u8> {
    let tool = message_of(&[
        (tool, Field::Bytes(call)),
        (turn::CALL_ID, Field::Bytes(id.as_bytes())),
        (turn::CALL_STARTED, Field::Uint(at)),
        (turn::CALL_DONE, Field::Uint(at)),
    ]);
    message_of(&[(turn::STEP_TOOL, Field::Bytes(&tool))])
}

/// A call of `args` answered by `result`, as a Grok Build call holds them.
fn native_call(args: &[u8], result: &[u8]) -> Vec<u8> {
    message_of(&[(native::ARGS, Field::Bytes(args)), (native::RESULT, Field::Bytes(result))])
}

/// The string `args` gives under the first of `keys` it has.
fn arg<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| args[*key].as_str()).filter(|s| !s.is_empty())
}

/// The command a shell call runs, as one line.
fn command(args: &Value) -> Option<String> {
    if let Some(command) = arg(args, &["command", "cmd"]) {
        return Some(command.to_owned());
    }
    let words: Vec<&str> = args["cmd"].as_array()?.iter().filter_map(Value::as_str).collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// The step of a call of tool `name` with `args`, answered `result`, as Grok Build's own tool
/// that does the same: a shell, read or glob. `None` for a call of another tool.
fn native_step(
    id: &str,
    name: &str,
    args: &Value,
    result: &str,
    error: bool,
    at: u64,
) -> Option<Vec<u8>> {
    let tool = name.to_ascii_lowercase();
    if tool.contains("shell") || tool.contains("bash") || tool == "exec_command" {
        let command = command(args)?;
        let label = arg(args, &["description"]).unwrap_or(&command);
        // Grok Build's own results start with the command's exit status.
        let (exit, output) = match result.strip_prefix("exit: ").and_then(|r| r.split_once('\n')) {
            Some((code, rest)) if code.parse::<u64>().is_ok() => (code.parse().unwrap_or(0), rest),
            _ => (u64::from(error), result),
        };
        let asked = message_of(&[
            (native::SHELL_COMMAND, Field::Bytes(command.as_bytes())),
            (native::SHELL_CALL_ID, Field::Bytes(id.as_bytes())),
            (native::SHELL_DESCRIPTION, Field::Bytes(label.as_bytes())),
        ]);
        let (ended, interleaved) = if exit == 0 {
            (native::SUCCESS, native::SHELL_OUTPUT)
        } else {
            (native::FAILURE, native::SHELL_FAILED_OUTPUT)
        };
        let ran = message_of(&[
            (native::SHELL_COMMAND, Field::Bytes(command.as_bytes())),
            (native::SHELL_EXIT, Field::Uint(exit)),
            (native::SHELL_STDOUT, Field::Bytes(output.as_bytes())),
            (interleaved, Field::Bytes(output.as_bytes())),
        ]);
        let mut call = native_call(&asked, &message_of(&[(ended, Field::Bytes(&ran))]));
        wire::put_bytes(&mut call, native::SHELL_LABEL, label.as_bytes());
        return Some(tool_step(native::SHELL, &call, id, at));
    }
    if matches!(tool.as_str(), "read" | "read_file" | "view_file") {
        let path = arg(args, &["path", "file_path", "filePath", "absolute_path", "target_file"])?;
        let lines = u64::try_from(result.lines().count()).unwrap_or(u64::MAX);
        let read = message_of(&[
            (native::READ_CONTENT, Field::Bytes(result.as_bytes())),
            (native::READ_LINES, Field::Uint(lines)),
            (native::READ_RESULT_PATH, Field::Bytes(path.as_bytes())),
        ]);
        let call = native_call(
            &message_of(&[(native::READ_PATH, Field::Bytes(path.as_bytes()))]),
            &outcome(error, &read, result),
        );
        return Some(tool_step(native::READ, &call, id, at));
    }
    if tool.contains("glob") {
        let pattern = arg(args, &["glob_pattern", "pattern"])?;
        // Grok Build lists the files found as `- <file>`; other agents one to a line.
        let listed: Vec<&str> = result.lines().filter_map(|l| l.strip_prefix("- ")).collect();
        let files: Vec<&str> = if listed.is_empty() {
            result.lines().map(str::trim).filter(|l| !l.is_empty()).collect()
        } else {
            listed
        };
        let mut found =
            message_of(&[(native::GLOB_RESULT_PATTERN, Field::Bytes(pattern.as_bytes()))]);
        for file in &files {
            wire::put_bytes(&mut found, native::GLOB_FILES, file.as_bytes());
        }
        wire::put_uint(
            &mut found,
            native::GLOB_TOTAL,
            u64::try_from(files.len()).unwrap_or(u64::MAX),
        );
        let call = native_call(
            &message_of(&[(native::GLOB_PATTERN, Field::Bytes(pattern.as_bytes()))]),
            &outcome(error, &found, result),
        );
        return Some(tool_step(native::GLOB, &call, id, at));
    }
    None
}

/// A result: its `success`, `done`, or when the call failed, its `error`, saying `said`.
fn outcome(error: bool, done: &[u8], said: &str) -> Vec<u8> {
    if error {
        let failed = message_of(&[(native::ERROR_TEXT, Field::Bytes(said.as_bytes()))]);
        message_of(&[(native::FAILURE, Field::Bytes(&failed))])
    } else {
        message_of(&[(native::SUCCESS, Field::Bytes(done))])
    }
}

/// The step of an edit of `file` by call `id`, answered `result`, as Grok Build's own: a write of
/// an added file, else a replacement of what the change removed, with the change's diff.
fn edit_step(id: &str, file: &FilePatch, result: &str, at: u64) -> Vec<u8> {
    let (old, new) = (file.side('-'), file.side('+'));
    let how = if file.change == Change::Add {
        (native::EDIT_WRITE, Vec::new())
    } else {
        let input = message_of(&[(native::REPLACE_OLD, Field::Bytes(old.as_bytes()))]);
        (native::EDIT_REPLACE, message_of(&[(native::REPLACE_INPUT, Field::Bytes(&input))]))
    };
    let args = message_of(&[
        (native::EDIT_PATH, Field::Bytes(file.path.as_bytes())),
        (native::EDIT_CONTENT, Field::Bytes(new.as_bytes())),
        (how.0, Field::Bytes(&how.1)),
    ]);
    let diff = file.unified();
    let edited = message_of(&[
        (native::EDITED_PATH, Field::Bytes(file.path.as_bytes())),
        (native::EDITED_ADDED, Field::Uint(u64::try_from(file.additions()).unwrap_or(u64::MAX))),
        (native::EDITED_REMOVED, Field::Uint(u64::try_from(file.deletions()).unwrap_or(u64::MAX))),
        (native::EDITED_DIFF, Field::Bytes(diff.as_bytes())),
        (native::EDITED_MESSAGE, Field::Bytes(result.as_bytes())),
    ]);
    let call = native_call(&args, &message_of(&[(native::SUCCESS, Field::Bytes(&edited))]));
    tool_step(native::EDIT, &call, id, at)
}

/// The steps of a call of tool `name` with `args`, answered `result`, that made `patch`: Grok
/// Build's own where it has a tool that does the same, each file it edited as an edit of its own
/// (the second and later under `<id>#<n>`), else an MCP call of [`SERVER`].
fn call_steps(
    id: &str,
    name: &str,
    args: &Value,
    (result, error): (&str, bool),
    patch: Option<&Patch>,
    at: u64,
) -> Vec<Vec<u8>> {
    let files = patch.map_or(&[][..], |p| p.files.as_slice());
    let mut steps: Vec<Vec<u8>> =
        native_step(id, name, args, result, error, at).into_iter().collect();
    if steps.is_empty() && files.is_empty() {
        steps.push(call_step(id, name, args, (result, error), at));
    }
    let shown = steps.len();
    for (n, file) in files.iter().enumerate() {
        let id = if n + shown == 0 {
            id.to_owned()
        } else {
            format!("{id}#{}", n + shown)
        };
        steps.push(edit_step(&id, file, result, at));
    }
    steps
}

/// The step of a call of tool `name` with `args`, answered `result`, as an MCP call of
/// [`SERVER`].
fn call_step(
    id: &str,
    name: &str,
    args: &Value,
    (result, error): (&str, bool),
    at: u64,
) -> Vec<u8> {
    let mut call = Vec::new();
    wire::put_bytes(&mut call, mcp::NAME, format!("{SERVER}-{name}").as_bytes());
    match args {
        Value::Object(fields) => {
            for (key, value) in fields {
                wire::put_bytes(&mut call, mcp::ARG, &entry(key, value));
            }
        }
        Value::Null => {}
        other => wire::put_bytes(&mut call, mcp::ARG, &entry("input", other)),
    }
    wire::put_bytes(&mut call, mcp::ID, id.as_bytes());
    wire::put_bytes(&mut call, mcp::SERVER, SERVER.as_bytes());
    wire::put_bytes(&mut call, mcp::TOOL, name.as_bytes());
    wire::put_bytes(&mut call, mcp::SERVER_NAME, SERVER.as_bytes());
    // `McpToolResult.success.content[0].text.text`, or its `error`.
    let mut said = Vec::new();
    wire::put_bytes(&mut said, 1, result.as_bytes());
    let mut content = said;
    for _ in 0..2 {
        let mut outer = Vec::new();
        wire::put_bytes(&mut outer, 1, &content);
        content = outer;
    }
    let nested = outcome(error, &content, result);
    let mut mcp_call = Vec::new();
    wire::put_bytes(&mut mcp_call, mcp::CALL, &call);
    wire::put_bytes(&mut mcp_call, mcp::RESULT, &nested);
    wire::put_bytes(&mut mcp_call, mcp::LABEL, name.as_bytes());
    let mut tool = Vec::new();
    wire::put_bytes(&mut tool, STEP_MCP, &mcp_call);
    wire::put_bytes(&mut tool, turn::CALL_ID, id.as_bytes());
    wire::put_uint(&mut tool, turn::CALL_STARTED, at);
    wire::put_uint(&mut tool, turn::CALL_DONE, at);
    let mut step = Vec::new();
    wire::put_bytes(&mut step, turn::STEP_TOOL, &tool);
    step
}

/// The turns `messages` add: the steps of the replies before their first prompt, which go on
/// the session's last turn, and a turn per prompt. Each prompt is given its turn's request id,
/// which is how a reader finds its turn.
fn turns(messages: &mut [(String, Value)]) -> (Vec<Vec<u8>>, Vec<NewTurn>) {
    let answers = messages.iter().filter(|(_, m)| m["role"] == "tool");
    let results: HashMap<String, (String, bool)> = answers
        .clone()
        .flat_map(|(_, m)| m["content"].as_array().into_iter().flatten())
        .filter_map(|part| {
            let said = part["result"].as_str()?.to_owned();
            Some((part["toolCallId"].as_str()?.to_owned(), (said, part["isError"] == true)))
        })
        .collect();
    let patches: HashMap<String, Patch> = answers
        .filter_map(|(_, m)| m["providerOptions"]["atuin"]["patches"].as_object())
        .flatten()
        .filter_map(|(call, patch)| {
            Some((call.clone(), serde_json::from_value(patch.clone()).ok()?))
        })
        .collect();
    let (mut leading, mut new): (Vec<Vec<u8>>, Vec<NewTurn>) = (Vec::new(), Vec::new());
    for (_, m) in messages.iter_mut() {
        let at = m["providerOptions"]["atuin"]["ts"].as_u64().unwrap_or_default();
        let parts = m["content"].as_array().cloned().unwrap_or_default();
        match m["role"].as_str() {
            Some("user") => {
                let Some(said) = parts.iter().find_map(|p| typed(p["text"].as_str()?)) else {
                    continue;
                };
                let (request, id) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4());
                let mut prompt = Vec::new();
                wire::put_bytes(&mut prompt, turn::PROMPT_TEXT, said.as_bytes());
                wire::put_bytes(&mut prompt, turn::PROMPT_TURN_ID, id.to_string().as_bytes());
                wire::put_uint(&mut prompt, turn::PROMPT_STARTED, at);
                wire::put_uint(&mut prompt, turn::PROMPT_SENT, at);
                m["providerOptions"]["cursor"]["requestId"] = Value::String(request.clone());
                new.push(NewTurn {
                    request,
                    id: id.to_string(),
                    prompt,
                    steps: Vec::new(),
                });
            }
            Some("assistant") => {
                let steps = parts.iter().flat_map(|p| match p["type"].as_str() {
                    Some("text") => {
                        p["text"].as_str().map(|said| text_step(said, at)).into_iter().collect()
                    }
                    Some("tool-call") => {
                        let (Some(id), Some(name)) =
                            (p["toolCallId"].as_str(), p["toolName"].as_str())
                        else {
                            return Vec::new();
                        };
                        let result =
                            results.get(id).map_or((UNCAPTURED_OUTPUT, false), |(said, error)| {
                                (said.as_str(), *error)
                            });
                        call_steps(id, name, &p["args"], result, patches.get(id), at)
                    }
                    _ => Vec::new(),
                });
                match new.last_mut() {
                    Some(turn) => turn.steps.extend(steps),
                    None => leading.extend(steps),
                }
            }
            _ => {}
        }
    }
    (leading, new)
}

/// Turn blob `blob` with its steps cut to its first `keep` and `append` after them, every other
/// field as it was.
fn edit_turn(blob: &[u8], keep: Option<usize>, append: &[BlobId]) -> Option<Vec<u8>> {
    let outer = wire::fields(blob)?;
    let agent = wire::bytes(&outer, turn::AGENT_TURN)?;
    let mut steps_kept = 0;
    let mut edited = Vec::with_capacity(agent.len() + append.len() * 34);
    for field in wire::fields(agent)? {
        if field.number == turn::STEPS {
            if keep.is_some_and(|keep| steps_kept >= keep) {
                continue;
            }
            steps_kept += 1;
        }
        edited.extend_from_slice(field.raw);
    }
    for id in append {
        wire::put_bytes(&mut edited, turn::STEPS, id);
    }
    let mut out = Vec::with_capacity(blob.len() + edited.len());
    for field in &outer {
        if field.number == turn::AGENT_TURN {
            wire::put_bytes(&mut out, turn::AGENT_TURN, &edited);
        } else {
            out.extend_from_slice(field.raw);
        }
    }
    Some(out)
}

/// The key a step goes by, as [`message_keys`] keys what a message says; `None` for thinking.
fn step_key(step: &[u8]) -> Option<String> {
    let step = wire::fields(step)?;
    if let Some(text) = wire::bytes(&step, turn::STEP_ASSISTANT) {
        return Some(format!("text:{}", wire::string(&wire::fields(text)?, 1)?));
    }
    let call = wire::fields(wire::bytes(&step, turn::STEP_TOOL)?)?;
    Some(format!("call:{}", wire::string(&call, turn::CALL_ID)?))
}

/// The keys of what message `json` says that a turn has a step for: its text and its calls.
fn message_keys(json: &Value) -> Vec<String> {
    if json["role"] != "assistant" {
        return Vec::new();
    }
    json["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| match p["type"].as_str()? {
            "text" => Some(format!("text:{}", p["text"].as_str()?)),
            "tool-call" => Some(format!("call:{}", p["toolCallId"].as_str()?)),
            _ => None,
        })
        .collect()
}

/// The turns of `root` its first `keep` messages hold: the turns of the prompts among them, the
/// last cut to the steps of the messages kept (written anew when that changes it).
async fn kept_turns(
    conn: &mut SqliteConnection,
    root: &Root,
    keep: usize,
) -> Result<Vec<BlobId>, StoreError> {
    let list = &root.messages[..keep];
    let found = store::blobs(conn, list.iter().copied()).await?;
    let jsons: Vec<Value> = list
        .iter()
        .map(|id| found.get(id).and_then(|b| serde_json::from_slice(b).ok()).unwrap_or_default())
        .collect();
    let prompts: Vec<(usize, String)> = list
        .iter()
        .enumerate()
        .filter_map(|(at, id)| Some((at, store::prompt_request(found.get(id)?)?)))
        .collect();
    let requests: HashSet<&str> = prompts.iter().map(|(_, r)| r.as_str()).collect();
    let turn_blobs = store::blobs(conn, root.turns.iter().copied()).await?;
    let mut kept = Vec::new();
    let last = prompts.last();
    for id in &root.turns {
        let Some(blob) = turn_blobs.get(id) else {
            continue;
        };
        let Some((_, steps, Some(request))) = store::turn_parts(blob) else {
            continue;
        };
        if !requests.contains(request.as_str()) {
            continue;
        }
        let Some((at, _)) = last.filter(|(_, r)| *r == request) else {
            kept.push(*id);
            continue;
        };
        // The turn the list is cut in: its steps up to the last one a kept message says, matched
        // in order, so a step said again later is not kept.
        let step_blobs = store::blobs(conn, steps.iter().copied()).await?;
        let step_keys: Vec<Option<String>> =
            steps.iter().map(|s| step_blobs.get(s).and_then(|b| step_key(b))).collect();
        let mut upto = 0;
        for key in jsons[*at..].iter().flat_map(message_keys) {
            if let Some(off) = step_keys[upto..].iter().position(|k| k.as_ref() == Some(&key)) {
                upto += off + 1;
                // The other files a call edited: `<id>#<n>` (see [`call_steps`]).
                let more = format!("{key}#");
                while step_keys
                    .get(upto)
                    .and_then(Option::as_ref)
                    .is_some_and(|k| k.starts_with(&more))
                {
                    upto += 1;
                }
            }
        }
        if upto == steps.len() {
            kept.push(*id);
        } else if let Some(cut) = edit_turn(blob, Some(upto), &[]) {
            kept.push(store::put_blob(conn, &cut).await?);
        }
    }
    Ok(kept)
}

/// Write `rows` into the session whose store is at `path`, after its first `keep` messages (all of
/// them when `None`), if its root is still `root_was`: the source ids of the rows written as
/// messages, in order.
pub async fn write(
    path: &Path,
    root_was: &str,
    keep: Option<usize>,
    rows: &[RehydrateMessage],
) -> Result<Vec<String>, WriteError> {
    let mut messages = messages(rows);
    if messages.is_empty() && keep.is_none() {
        return Ok(Vec::new());
    }
    let mut conn = store::connect_write(path).await?;
    let result = async {
        crate::db::query("BEGIN IMMEDIATE").execute(&mut conn).await?;
        let meta = store::read_meta(&mut conn).await?;
        let root_id = meta.root.ok_or(WriteError::Changed)?;
        if store::hex(&root_id) != root_was {
            return Err(WriteError::Changed);
        }
        let root_blob = store::blob(&mut conn, root_id).await?;
        let root =
            Root::decode(&root_blob).ok_or_else(|| StoreError::Wire(store::hex(&root_id)))?;
        let keep = keep.unwrap_or(root.messages.len());
        if keep > root.messages.len() {
            return Err(WriteError::Short);
        }
        let mut turn_ids = if keep < root.messages.len() {
            kept_turns(&mut conn, &root, keep).await?
        } else {
            root.turns.clone()
        };
        let (leading, new) = turns(&mut messages);
        if !leading.is_empty()
            && let Some(last) = turn_ids.last_mut()
        {
            let mut ids = Vec::with_capacity(leading.len());
            for step in &leading {
                ids.push(store::put_blob(&mut conn, step).await?);
            }
            let blob = store::blob(&mut conn, *last).await?;
            if let Some(edited) = edit_turn(&blob, None, &ids) {
                *last = store::put_blob(&mut conn, &edited).await?;
            }
        }
        for turn_written in new {
            let prompt = store::put_blob(&mut conn, &turn_written.prompt).await?;
            let mut agent = Vec::new();
            wire::put_bytes(&mut agent, turn::USER_MESSAGE, &prompt);
            for step in &turn_written.steps {
                wire::put_bytes(&mut agent, turn::STEPS, &store::put_blob(&mut conn, step).await?);
            }
            wire::put_bytes(&mut agent, turn::REQUEST_ID, turn_written.request.as_bytes());
            wire::put_bytes(&mut agent, turn::TURN_ID, turn_written.id.as_bytes());
            let mut blob = Vec::new();
            wire::put_bytes(&mut blob, turn::AGENT_TURN, &agent);
            turn_ids.push(store::put_blob(&mut conn, &blob).await?);
        }
        let mut ids = Vec::with_capacity(messages.len());
        for (_, json) in &messages {
            ids.push(store::put_blob(&mut conn, json.to_string().as_bytes()).await?);
        }
        let edited = Root::edit(&root_blob, keep, &ids, &turn_ids).ok_or(WriteError::Short)?;
        let new_root = store::hex(&store::put_blob(&mut conn, &edited).await?);
        let now = jiff::Timestamp::now().as_millisecond();
        if let Some(mut manifest) = store::item(&mut conn, "sessionManifest").await? {
            manifest["latestRootBlobIdHex"] = Value::String(new_root.clone());
            store::write_item(&mut conn, "sessionManifest", &manifest).await?;
        }
        if let Some(mut listing) = store::item(&mut conn, "listingProjection").await?
            && listing.is_object()
        {
            listing["updatedAtMs"] = Value::from(now);
            store::write_item(&mut conn, "listingProjection", &listing).await?;
        }
        crate::db::query("COMMIT").execute(&mut conn).await?;
        Ok((new_root, now))
    }
    .await;
    if result.is_err() {
        let _ = crate::db::query("ROLLBACK").execute(&mut conn).await;
    }
    let _ = sqlx::Connection::close(conn).await;
    let (new_root, now) = result?;
    repoint_sidecar(path, &new_root, now);
    let mut written: Vec<String> = Vec::with_capacity(messages.len());
    for (id, _) in messages {
        if written.last() != Some(&id) {
            written.push(id);
        }
    }
    Ok(written)
}

/// Point the session's `meta.json` at root `root`, changed at `now`, as Grok Build does when it
/// writes the session; a session without one is left so.
fn repoint_sidecar(store: &Path, root: &str, now: i64) {
    let path = store.with_file_name("meta.json");
    let Ok(raw) = std::fs::read(&path) else {
        return;
    };
    let Ok(Value::Object(mut sidecar)) = serde_json::from_slice::<Value>(&raw) else {
        return;
    };
    sidecar.insert("latestRootBlobIdHex".to_owned(), Value::String(root.to_owned()));
    sidecar.insert("updatedAtMs".to_owned(), Value::from(now));
    if let Ok(bytes) = serde_json::to_vec(&Value::Object(sidecar)) {
        let _ = crate::fs::replace(&path, &bytes, |now: &[u8]| now == raw.as_slice());
    }
}

/// Copy the store at `store` whole to `backup` (SQLite's `VACUUM INTO`, which takes its log in
/// too).
pub async fn backup(store: &Path, backup: &Path) -> Result<(), StoreError> {
    let mut conn = store::connect_read(store).await?;
    crate::db::query("VACUUM INTO ?")
        .bind(backup.to_string_lossy().into_owned())
        .execute(&mut conn)
        .await?;
    let _ = sqlx::Connection::close(conn).await;
    Ok(())
}
