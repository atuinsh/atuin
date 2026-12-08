//! Tool calls carried from one harness's session into another's, as calls of the target: each
//! translated to the target's own tool where it has one that does the same (a shell command, a
//! file read, written or edited, a search), else kept as the tool it was, under a name and id the
//! target's API takes. A model reads a call to a tool it doesn't have, and its result, like any
//! other: it just can't make that call again.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::harnesstools::access::script::{self, Call};
use crate::harnesstools::note::command_line;
use crate::harnesstools::rehydrate::UNCAPTURED_OUTPUT;
use crate::harnesstools::session::{ToolCallId, ToolResult, ToolUse};
use crate::harnesstools::{AnyHarness, Harness as _};

/// The longest tool name or call id the model APIs take (Anthropic's and OpenAI's tool names
/// are `^[a-zA-Z0-9_-]{1,64}$`).
const MAX_NAME: usize = 64;

/// What a call did, in terms more than one harness has a tool for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Canonical {
    Shell {
        command: String,
    },
    PowerShell {
        command: String,
    },
    Read {
        path: String,
        offset: Option<Value>,
        limit: Option<Value>,
    },
    Write {
        path: String,
        content: String,
    },
    Edit {
        path: String,
        old: String,
        new: String,
        all: bool,
    },
    Grep {
        pattern: String,
        path: Option<String>,
        glob: Option<String>,
        /// Matches letters of either case (Claude Code's `-i`, pi's `ignoreCase`).
        insensitive: bool,
    },
    Glob {
        pattern: String,
        path: Option<String>,
    },
    /// Several replacements in one file, made as one call. Claude Code's `MultiEdit` is one, and so
    /// is pi's `edit` of several. Only Hermes takes it, as a `patch` call per replacement, since a
    /// `patch` makes one.
    MultiEdit {
        path: String,
        edits: Vec<(String, String, bool)>,
    },
    WebSearch {
        query: String,
    },
    /// A page fetched. Claude Code's result is the model's summary of the page, not the page.
    WebFetch {
        url: String,
    },
}

/// A call's input as an object: Codex keeps a function call's arguments as the JSON text the
/// model wrote.
pub(super) fn object(input: &Value) -> Option<Map<String, Value>> {
    match input {
        Value::Object(map) => Some(map.clone()),
        Value::String(text) => serde_json::from_str(text).ok(),
        _ => None,
    }
}

fn string(input: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| input.get(*k)?.as_str()).map(str::to_owned)
}

/// A command given as a line or as its arguments.
fn command(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(line) if !line.trim().is_empty() => Some(line.clone()),
        Value::Array(argv) if !argv.is_empty() => Some(command_line(argv)),
        _ => None,
    }
}

/// One replacement of an edit's input: its old and new text, and whether it replaces every
/// occurrence.
fn replacement(input: &Map<String, Value>) -> Option<(String, String, bool)> {
    let old = string(input, &["old_string", "oldString", "oldText", "old_str", "oldStr"])?;
    let new = string(input, &["new_string", "newString", "newText", "new_str", "newStr"])?;
    let all = ["replace_all", "replaceAll"]
        .iter()
        .any(|k| input.get(*k).and_then(Value::as_bool) == Some(true));
    Some((old, new, all))
}

impl Canonical {
    /// What the call `name` with `input`, made in `source`, did, when it is one of these; a
    /// command run elsewhere than `ran_in`, the directory the session ran in (Codex's `workdir`),
    /// runs there first: within it, as the same place under the directory the continuation
    /// resumes in.
    fn parse(source: AnyHarness, name: &str, input: &Value, ran_in: &Path) -> Option<Self> {
        let kind = name.to_ascii_lowercase();
        // Before the input is looked at: most calls are of other tools. Kiro's `fs_append` (no
        // other harness appends), `file_search` (two schemas in its bundle: a substring, a glob)
        // and `list_directory` stay the tools they were.
        let known = matches!(
            kind.as_str(),
            "bash"
                | "shell"
                | "shell_command"
                | "exec_command"
                | "local_shell"
                | "run_terminal_command"
                | "execute_bash"
                | "execute_pwsh"
                | "powershell"
                | "terminal"
                | "run_command"
                | "run_in_terminal"
                | "read"
                | "read_file"
                | "view"
                | "write"
                | "create"
                | "fs_write"
                | "edit"
                | "edit_file"
                | "replace_string_in_file"
                | "create_file"
                | "search_replace"
                | "str_replace"
                | "grep"
                | "grep_search"
                | "glob"
                | "find"
                | "multiedit"
                | "write_file"
                | "patch"
                | "search_files"
                | "websearch"
                | "webfetch"
        );
        if !known {
            return None;
        }
        let input = object(input)?;
        // Antigravity's tools capitalise their keys.
        let path = || string(&input, &["file_path", "filePath", "target_file", "path", "Path"]);
        Some(match kind.as_str() {
            "powershell" => {
                let command = command(input.get("command").or_else(|| input.get("cmd")))?;
                Self::PowerShell { command }
            }
            "bash"
            | "shell"
            | "shell_command"
            | "exec_command"
            | "local_shell"
            | "run_terminal_command"
            | "execute_bash"
            | "execute_pwsh"
            | "terminal"
            | "run_command"
            | "run_in_terminal" => {
                let (command, workdir) = if name == "local_shell" {
                    (command(input.get("command")), string(&input, &["working_directory"]))
                } else {
                    let line = ["command", "cmd", "CommandLine"].iter().find_map(|k| input.get(*k));
                    (command(line), string(&input, &["workdir", "Cwd"]))
                };
                let mut command = command?;
                let dir = workdir.and_then(|dir| match Path::new(&dir).strip_prefix(ran_in) {
                    Ok(within) if within.as_os_str().is_empty() => None,
                    Ok(within) => Some(within.to_string_lossy().into_owned()),
                    Err(_) => Some(dir),
                });
                if let Some(dir) = dir {
                    let dir = shlex::try_quote(&dir).ok()?;
                    command = format!("cd {dir} && {command}");
                }
                Self::Shell { command }
            }
            // VS Code's `read_file` reads from `startLine` to `endLine`, 1-based, given as
            // numbers or as their text.
            "read_file" if input.contains_key("startLine") => {
                let line = |key: &str| match input.get(key)? {
                    Value::Number(n) => n.as_u64(),
                    Value::String(text) => text.parse().ok(),
                    _ => None,
                };
                let (first, last) = (line("startLine"), line("endLine"));
                Self::Read {
                    path: path()?,
                    offset: first.map(|n| json!(n)),
                    limit: first
                        .zip(last)
                        .map(|(first, last)| json!(last.saturating_sub(first) + 1)),
                }
            }
            "read" | "read_file" => Self::Read {
                path: path()?,
                offset: match source {
                    // Kiro's and Vibe's `read_file` count lines from 0, the others from 1.
                    AnyHarness::Kiro(_) | AnyHarness::Vibe(_) => {
                        input.get("offset").and_then(Value::as_u64).map(|n| json!(n + 1))
                    }
                    _ => input.get("offset").filter(|v| v.is_number()).cloned(),
                },
                limit: input.get("limit").filter(|v| v.is_number()).cloned(),
            },
            // Copilot's `view` reads a range of lines, `[first, last]`, 1-based.
            "view" => {
                let range = input.get("view_range").and_then(Value::as_array);
                let line = |n: usize| range.and_then(|r| r.get(n)?.as_u64());
                let (first, last) = (line(0), line(1));
                Self::Read {
                    path: path()?,
                    offset: first.map(|n| json!(n)),
                    limit: first
                        .zip(last)
                        .map(|(first, last)| json!(last.saturating_sub(first) + 1)),
                }
            }
            "write" | "create" | "create_file" | "fs_write" | "write_file" => Self::Write {
                path: path()?,
                content: string(&input, &["content", "file_text", "text", "Content"])?,
            },
            // Antigravity's `edit_file` replaces every occurrence of its target.
            "edit_file" => Self::Edit {
                path: path()?,
                old: string(&input, &["Target"])?,
                new: string(&input, &["Replacement"])?,
                all: true,
            },
            // Hermes's `patch` replaces as an edit does, unless given a patch's text instead.
            "edit"
            | "search_replace"
            | "str_replace"
            | "patch"
            | "multiedit"
            | "replace_string_in_file" => {
                // pi's edit and Claude Code's `MultiEdit` take their replacements as `edits`.
                let mut edits = match input.get("edits") {
                    Some(Value::Array(edits)) => edits
                        .iter()
                        .map(|edit| edit.as_object().and_then(replacement))
                        .collect::<Option<Vec<_>>>()?,
                    _ => vec![replacement(&input)?],
                };
                let path = path()?;
                if edits.len() == 1 {
                    let (old, new, all) = edits.remove(0);
                    Self::Edit {
                        path,
                        old,
                        new,
                        all,
                    }
                } else if edits.is_empty() {
                    return None;
                } else {
                    Self::MultiEdit { path, edits }
                }
            }
            "search_files" => {
                let pattern = string(&input, &["pattern"])?;
                let path = string(&input, &["path"]);
                match input.get("target").and_then(Value::as_str) {
                    Some("files") => Self::Glob { pattern, path },
                    _ => Self::Grep {
                        pattern,
                        path,
                        glob: string(&input, &["file_glob"]),
                        insensitive: false,
                    },
                }
            }
            "websearch" => Self::WebSearch {
                query: string(&input, &["query"])?,
            },
            "webfetch" => Self::WebFetch {
                url: string(&input, &["url"])?,
            },
            "grep" => Self::Grep {
                pattern: string(&input, &["pattern"])?,
                path: string(&input, &["path"]),
                glob: string(&input, &["glob", "include"]),
                insensitive: ["-i", "ignoreCase"]
                    .iter()
                    .any(|k| input.get(*k).and_then(Value::as_bool) == Some(true)),
            },
            // Kiro's search covers the whole workspace, and ignores case unless told otherwise.
            // The others have no way to leave files out.
            "grep_search" => {
                if input.get("excludePattern").is_some_and(|v| !v.is_null()) {
                    return None;
                }
                Self::Grep {
                    pattern: string(&input, &["query"])?,
                    path: None,
                    glob: string(&input, &["includePattern"]),
                    insensitive: input.get("caseSensitive").and_then(Value::as_bool) != Some(true),
                }
            }
            // pi's `find` lists files by a glob.
            "glob" | "find" => Self::Glob {
                pattern: string(&input, &["pattern"])?,
                path: string(&input, &["path"]),
            },
            _ => return None,
        })
    }

    /// What the calls of a Codex `exec` script did, when they are all shell commands: one
    /// command running each in turn, in a shell of its own as each call had.
    fn shells(source: AnyHarness, calls: &[Call], ran_in: &Path) -> Option<Self> {
        let commands = calls
            .iter()
            .map(|call| match Self::parse(source, &call.name, &call.input, ran_in)? {
                Self::Shell { command } => Some(format!("({command}\n)")),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        (commands.len() > 1).then(|| Self::Shell {
            command: commands.join("\n"),
        })
    }

    /// This call as `target`'s own tool, when it has one that does the same: its name and input.
    fn render(&self, target: AnyHarness, cwd: &Path) -> Option<(&'static str, Value)> {
        use AnyHarness::{
            Antigravity, ClaudeCode, Codex, Copilot, Grok, Hermes, Kiro, Opencode, Pi, Vibe,
        };

        let mut input = Map::new();
        let mut put = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                input.insert(key.to_owned(), value);
            }
        };
        let name = match (self, target) {
            (Self::PowerShell { command }, ClaudeCode(_)) => {
                put("command", Some(json!(command)));
                "PowerShell"
            }
            (Self::PowerShell { command }, Kiro(_)) => {
                put("command", Some(json!(command)));
                "execute_pwsh"
            }
            // Other harnesses have no PowerShell tool, so leave the call unchanged instead of
            // rewriting it as a Bash command.
            (Self::PowerShell { .. }, _) => return None,
            (Self::Shell { command }, Antigravity(_)) => {
                put("CommandLine", Some(json!(command)));
                "run_command"
            }
            // agy's `read_file` takes no range.
            (
                Self::Read {
                    path,
                    offset: None,
                    limit: None,
                },
                Antigravity(_),
            ) => {
                put("Path", Some(json!(path)));
                "read_file"
            }
            (Self::Write { path, content }, Antigravity(_)) => {
                put("Path", Some(json!(path)));
                put("Content", Some(json!(content)));
                put("Overwrite", Some(json!(true)));
                "write_file"
            }
            // agy's `edit_file` replaces every occurrence, as a one-occurrence edit's unique
            // target is replaced too.
            (Self::Edit { path, old, new, .. }, Antigravity(_)) => {
                put("Path", Some(json!(path)));
                put("Target", Some(json!(old)));
                put("Replacement", Some(json!(new)));
                "edit_file"
            }
            (_, Antigravity(_)) => return None,
            (Self::Shell { command }, Codex(_)) => {
                put("cmd", Some(json!(command)));
                put("workdir", Some(json!(cwd)));
                "exec_command"
            }
            // Codex runs everything else through its shell.
            (_, Codex(_)) => return None,
            // Made a call per replacement by `carry`, where the target takes that.
            (Self::MultiEdit { .. }, _) => return None,
            (Self::WebSearch { query }, Hermes(_)) => {
                put("query", Some(json!(query)));
                "web_search"
            }
            (Self::WebFetch { url }, Hermes(_)) => {
                put("urls", Some(json!([url])));
                "web_extract"
            }
            // The others' web tools take input atuin hasn't seen, or none it can make.
            (Self::WebSearch { .. } | Self::WebFetch { .. }, _) => return None,
            (Self::Shell { command }, _) => {
                put("command", Some(json!(command)));
                match target {
                    ClaudeCode(_) => "Bash",
                    Grok(_) => "run_terminal_command",
                    Hermes(_) => "terminal",
                    Kiro(_) => "execute_bash",
                    _ => "bash",
                }
            }
            // Copilot's `view` reads a range of lines, `[first, last]`, 1-based: a read of
            // `limit` lines from `offset`, or the whole file. A read bounded at one end only
            // has no faithful range, so it stays the tool it was.
            (
                Self::Read {
                    path,
                    offset,
                    limit,
                },
                Copilot(_),
            ) => {
                put("path", Some(json!(path)));
                let first = offset.as_ref().and_then(Value::as_u64);
                let count = limit.as_ref().and_then(Value::as_u64);
                match (first, count) {
                    (Some(first), Some(count)) => {
                        put("view_range", Some(json!([first, first + count.saturating_sub(1)])));
                    }
                    (None, None) => {}
                    _ => return None,
                }
                "view"
            }
            (
                Self::Read {
                    path,
                    offset,
                    limit,
                },
                _,
            ) => {
                let key = match target {
                    Grok(_) => "target_file",
                    _ => path_key(target),
                };
                put(key, Some(json!(path)));
                let offset = match target {
                    // Kiro and Vibe count lines from 0 (see `parse`).
                    Kiro(_) | Vibe(_) => {
                        offset.as_ref().and_then(Value::as_u64).map(|n| json!(n.saturating_sub(1)))
                    }
                    _ => offset.clone(),
                };
                put("offset", offset);
                put("limit", limit.clone());
                match target {
                    ClaudeCode(_) => "Read",
                    Grok(_) | Hermes(_) | Kiro(_) | Vibe(_) => "read_file",
                    _ => "read",
                }
            }
            (Self::Write { path, content }, Kiro(_)) => {
                put("path", Some(json!(path)));
                put("text", Some(json!(content)));
                "fs_write"
            }
            (Self::Write { path, content }, Copilot(_)) => {
                put("path", Some(json!(path)));
                put("file_text", Some(json!(content)));
                "create"
            }
            (Self::Write { path, content }, _) => {
                put(path_key(target), Some(json!(path)));
                put("content", Some(json!(content)));
                match target {
                    ClaudeCode(_) => "Write",
                    Hermes(_) | Vibe(_) => "write_file",
                    _ => "write",
                }
            }
            // pi's and Copilot's edits replace one occurrence only.
            (Self::Edit { all: true, .. }, Pi(_) | Copilot(_)) => return None,
            // Vibe's edit names its file `file_path`, unlike its other file tools.
            (
                Self::Edit {
                    path,
                    old,
                    new,
                    all,
                },
                Vibe(_),
            ) => {
                put("file_path", Some(json!(path)));
                put("old_string", Some(json!(old)));
                put("new_string", Some(json!(new)));
                put("replace_all", all.then_some(json!(true)));
                "edit"
            }
            (
                Self::Edit {
                    path,
                    old,
                    new,
                    all,
                },
                _,
            ) => {
                put(path_key(target), Some(json!(path)));
                let (old_key, new_key, all_key) = match target {
                    ClaudeCode(_) | Grok(_) | Hermes(_) => {
                        ("old_string", "new_string", "replace_all")
                    }
                    Opencode(_) => ("oldString", "newString", "replaceAll"),
                    Kiro(_) => ("oldStr", "newStr", "replace_all"),
                    Copilot(_) => ("old_str", "new_str", ""),
                    _ => ("oldText", "newText", ""),
                };
                put(old_key, Some(json!(old)));
                put(new_key, Some(json!(new)));
                put(all_key, all.then_some(json!(true)));
                match target {
                    ClaudeCode(_) => "Edit",
                    Grok(_) => "search_replace",
                    Hermes(_) => "patch",
                    Kiro(_) => "str_replace",
                    _ => "edit",
                }
            }
            // Copilot's searches (`rg`, `glob`) take input atuin hasn't seen: a search stays
            // the tool it was, which the model reads like any other. So does a `Glob` into Kiro,
            // whose `file_search` may take a substring rather than a glob (see `parse`).
            // Vibe searches through its shell.
            (Self::Grep { .. } | Self::Glob { .. }, Copilot(_) | Vibe(_))
            | (Self::Glob { .. }, Kiro(_)) => {
                return None;
            }
            // Kiro's `grep_search` searches the whole workspace: one under a path stays foreign.
            (Self::Grep { path: Some(_), .. }, Kiro(_)) => return None,
            (
                Self::Grep {
                    pattern,
                    glob,
                    insensitive,
                    ..
                },
                Kiro(_),
            ) => {
                put("query", Some(json!(pattern)));
                // Kiro's `includePattern` needs `**` to reach into directories; a glob with no `/`
                // names files in any of them, as Claude Code's does.
                let glob = glob.as_ref().map(|g| {
                    if g.contains('/') {
                        g.clone()
                    } else {
                        format!("**/{g}")
                    }
                });
                put("includePattern", glob.map(|g| json!(g)));
                // Kiro ignores case unless told otherwise.
                put("caseSensitive", (!insensitive).then_some(json!(true)));
                "grep_search"
            }
            // opencode's and Hermes's searches can't ignore case.
            (
                Self::Grep {
                    insensitive: true, ..
                },
                Opencode(_) | Hermes(_),
            ) => return None,
            (
                Self::Grep {
                    pattern,
                    path,
                    glob,
                    ..
                },
                Hermes(_),
            ) => {
                put("pattern", Some(json!(pattern)));
                put("target", Some(json!("content")));
                put("path", path.as_ref().map(|p| json!(p)));
                put("file_glob", glob.as_ref().map(|g| json!(g)));
                "search_files"
            }
            (Self::Glob { pattern, path }, Hermes(_)) => {
                put("pattern", Some(json!(pattern)));
                put("target", Some(json!("files")));
                put("path", path.as_ref().map(|p| json!(p)));
                "search_files"
            }
            (
                Self::Grep {
                    pattern,
                    path,
                    glob,
                    insensitive,
                },
                _,
            ) => {
                put("pattern", Some(json!(pattern)));
                let case_key = match target {
                    Pi(_) => "ignoreCase",
                    _ => "-i",
                };
                put(case_key, insensitive.then_some(json!(true)));
                put("path", path.as_ref().map(|p| json!(p)));
                let glob_key = match target {
                    Opencode(_) => "include",
                    _ => "glob",
                };
                put(glob_key, glob.as_ref().map(|g| json!(g)));
                match target {
                    ClaudeCode(_) => "Grep",
                    _ => "grep",
                }
            }
            (Self::Glob { pattern, path }, _) => {
                put("pattern", Some(json!(pattern)));
                put("path", path.as_ref().map(|p| json!(p)));
                match target {
                    ClaudeCode(_) => "Glob",
                    Pi(_) => "find",
                    _ => "glob",
                }
            }
        };
        Some((name, Value::Object(input)))
    }
}

/// The key a file tool of `target` names its file by.
const fn path_key(target: AnyHarness) -> &'static str {
    match target {
        AnyHarness::ClaudeCode(_) | AnyHarness::Grok(_) => "file_path",
        AnyHarness::Opencode(_) | AnyHarness::Vscode(_) => "filePath",
        AnyHarness::Amp(_)
        | AnyHarness::Antigravity(_)
        | AnyHarness::Codex(_)
        | AnyHarness::Copilot(_)
        | AnyHarness::Hermes(_)
        | AnyHarness::Kiro(_)
        | AnyHarness::Pi(_)
        | AnyHarness::Vibe(_) => "path",
    }
}

/// `text` as a tool name or call id the APIs take: what they don't allow becomes `_`.
fn api_name(text: &str, empty: &str) -> String {
    let name: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(MAX_NAME)
        .collect();
    if name.is_empty() {
        empty.to_owned()
    } else {
        name
    }
}

/// A call's input as `target` writes one: Codex a function call's arguments as JSON text (and a
/// custom tool's freeform input as it is), the others an object.
fn input_for(target: AnyHarness, input: Value) -> Value {
    match (target, input) {
        (AnyHarness::Codex(_), Value::Object(map)) => Value::String(Value::Object(map).to_string()),
        (AnyHarness::Codex(_), input @ Value::String(_)) => input,
        (AnyHarness::Codex(_), input) => Value::String(input.to_string()),
        (_, Value::Object(map)) => Value::Object(map),
        (_, input) => match object(&input) {
            Some(map) => Value::Object(map),
            None => json!({ "input": input }),
        },
    }
}

/// A result's output as text, which every target writes as a tool's output (see
/// [`ToolResult::output_text`]).
pub(super) fn output_text(result: &ToolResult) -> String {
    result.output_text().map_or_else(|| UNCAPTURED_OUTPUT.to_owned(), Cow::into_owned)
}

/// Call ids for the target, unique within the session.
#[derive(Debug, Default)]
pub(super) struct CallIds(HashSet<String>);

impl CallIds {
    fn mint(&mut self, id: &ToolCallId) -> ToolCallId {
        let base = api_name(id.as_ref(), "call");
        let mut id = base.clone();
        let mut n = 1;
        while !self.0.insert(id.clone()) {
            n += 1;
            let suffix = format!("_{n}");
            id = format!("{}{suffix}", &base[..base.len().min(MAX_NAME - suffix.len())]);
        }
        ToolCallId::from(id)
    }
}

/// Whether `name` is one of `target`'s own tools, or a name its writer reads as one of its own
/// items (Codex's): a call kept as the tool it was, under such a name, would read as that tool.
fn native(target: AnyHarness, name: &str) -> bool {
    if matches!(target, AnyHarness::ClaudeCode(_)) && name.eq_ignore_ascii_case("powershell") {
        return true;
    }
    let names: &[&str] = match target {
        // The `hermes-cli` toolset from `toolsets.py`, and the deferred tools it reaches.
        AnyHarness::Hermes(_) => &[
            "terminal",
            "read_file",
            "write_file",
            "patch",
            "search_files",
            "web_search",
            "web_extract",
            "execute_code",
            "delegate_task",
            "clarify",
            "memory",
            "browser_exec",
            "text_to_speech",
            "manage_connections",
            "tool_search",
            "tool_describe",
            "tool_call",
            "process_manage",
            "todo_list",
        ],
        AnyHarness::Amp(_) | AnyHarness::ClaudeCode(_) => &[
            "bash",
            "read",
            "write",
            "edit",
            "multiedit",
            "notebookedit",
            "grep",
            "glob",
            "task",
            "agent",
            "webfetch",
            "websearch",
            "todowrite",
        ],
        AnyHarness::Codex(_) => &[
            "exec_command",
            "shell",
            "shell_command",
            "local_shell",
            "apply_patch",
            "write_stdin",
            "update_plan",
            "view_image",
            "web_search",
            "image_generation",
            "tool_search",
        ],
        AnyHarness::Grok(_) => &[
            "run_terminal_command",
            "read_file",
            "write",
            "search_replace",
            "hashline_edit",
            "delete_file",
            "grep",
            "glob",
            "list_dir",
            "spawn_subagent",
            "todo_write",
            "web_search",
            "web_fetch",
            "lsp",
        ],
        AnyHarness::Opencode(_) => &[
            "bash",
            "read",
            "write",
            "edit",
            "grep",
            "glob",
            "list",
            "task",
            "webfetch",
            "websearch",
            "todowrite",
            "todoread",
            "patch",
        ],
        AnyHarness::Pi(_) => &["bash", "read", "write", "edit", "grep", "find", "ls"],
        // What Vibe 3.1.3 offers the model, by the names it calls them (after their group).
        AnyHarness::Vibe(_) => &[
            "bash",
            "read_file",
            "write_file",
            "edit",
            "search_replace",
            "todo",
            "ask_user_question",
            "spawn",
            "send_message",
            "wait",
            "sleep",
            "web_search",
            "open_url",
            "cron",
            "search_tool_functions",
        ],
        // VS Code's chats are never written, so no call is carried into one.
        AnyHarness::Vscode(_) => &[],
        // What Copilot CLI 1.0.104 offers the model, its agent-management tools aside.
        AnyHarness::Copilot(_) => &[
            "bash",
            "read_bash",
            "write_bash",
            "stop_bash",
            "list_bash",
            "view",
            "edit",
            "create",
            "apply_patch",
            "glob",
            "grep",
            "rg",
            "task",
            "web_fetch",
            "ask_user",
            "skill",
            "sql",
            "store_memory",
            "vote_memory",
        ],
        // What agy 1.5.13 offers the model, its browser and agent-management tools aside.
        AnyHarness::Antigravity(_) => &[
            "run_command",
            "command_status",
            "send_command_input",
            "read_file",
            "view_file",
            "write_file",
            "write_to_file",
            "edit_file",
            "replace_file_content",
            "multi_replace_file_content",
            "sed_file",
            "list_dir",
            "find_by_name",
            "grep_search",
            "read_url_content",
            "search_web",
            "call_mcp_tool",
            "invoke_subagent",
        ],
        // Kiro CLI 2.36.0's built-in tool ids (`execute_pwsh` is the shell on Windows).
        AnyHarness::Kiro(_) => &[
            "execute_bash",
            "execute_pwsh",
            "read_file",
            "list_directory",
            "file_search",
            "grep_search",
            "fs_write",
            "fs_append",
            "str_replace",
            "delete_file",
            "web_fetch",
            "remote_web_search",
            "invoke_sub_agent",
            "code",
            "introspect",
            "knowledge",
            "disclose_context",
        ],
    };
    names.contains(&name.to_ascii_lowercase().as_str())
}

/// The tool calls a Codex `exec` call's script makes (see the `script` module), when it was
/// read whole and each ran once, in turn.
fn script_calls(source: AnyHarness, call: &ToolUse) -> Option<Vec<Call>> {
    let script = match (source, &call.input) {
        (AnyHarness::Codex(_), Value::String(text)) if call.name == "exec" => script::calls(text),
        _ => return None,
    };
    (script.whole && script.straight).then_some(script.calls)
}

/// `call` (made in `source`, in a session that ran in `ran_in`) and its `result` as `target`
/// writes them, in a session resuming in `cwd`. That is one call, or for Hermes, a `patch` call per
/// replacement of a multi-edit, each answered by the edit's result. A call kept as the tool it
/// was, whose name is one of the target's own tools, is named for its source, since the target's
/// tool of that name takes other input. For example, pi's `edit` becomes `pi_edit`. A Codex
/// `exec` script making one call is carried as that call; one making several, as one shell
/// command when they all are.
pub(super) fn carry(
    source: AnyHarness,
    target: AnyHarness,
    call: &ToolUse,
    result: &ToolResult,
    ran_in: &Path,
    cwd: &Path,
    ids: &mut CallIds,
) -> Vec<(ToolUse, ToolResult)> {
    let calls = script_calls(source, call);
    let (name, input) = match calls.as_deref() {
        Some([one]) => (&one.name, &one.input),
        _ => (&call.name, &call.input),
    };
    let canonical = Canonical::parse(source, name, input, ran_in)
        .or_else(|| Canonical::shells(source, calls.as_deref()?, ran_in));
    let calls = match canonical {
        Some(Canonical::MultiEdit { path, edits }) if matches!(target, AnyHarness::Hermes(_)) => {
            edits
                .into_iter()
                .map(|(old, new, all)| Canonical::Edit {
                    path: path.clone(),
                    old,
                    new,
                    all,
                })
                .collect()
        }
        Some(canonical) => vec![canonical],
        None => Vec::new(),
    };
    let rendered: Option<Vec<(&'static str, Value, Canonical)>> = (!calls.is_empty())
        .then(|| {
            calls
                .into_iter()
                .map(|canonical| {
                    let (name, input) = canonical.render(target, cwd)?;
                    Some((name, input, canonical))
                })
                .collect()
        })
        .flatten();
    let carried = rendered.map_or_else(
        || {
            let name = if native(target, name) {
                format!("{}_{}", source.name(), name)
            } else {
                name.clone()
            };
            vec![(api_name(&name, "tool"), input.clone(), None)]
        },
        |calls| {
            calls
                .into_iter()
                .map(|(name, input, canonical)| (name.to_owned(), input, Some(canonical)))
                .collect()
        },
    );
    carried
        .into_iter()
        .map(|(name, input, canonical)| {
            let id = ids.mint(&call.id);
            let output = output_for(target, &name, canonical.as_ref(), result);
            let call = ToolUse {
                id: id.clone(),
                name,
                input: input_for(target, input),
            };
            let result = ToolResult {
                call: id,
                output: Value::String(output),
                error: result.error,
            };
            (call, result)
        })
        .collect()
}

/// `result`'s output as `target` writes it for a call to its tool `name`, which made `canonical`.
fn output_for(
    target: AnyHarness,
    name: &str,
    canonical: Option<&Canonical>,
    result: &ToolResult,
) -> String {
    let text = output_text(result);
    match (target, canonical) {
        // Kiro's shell tool reports its output with the command's exit code, which capture
        // didn't keep: a command that failed is given 1, so the model still reads it as failed.
        (AnyHarness::Kiro(_), _) if matches!(name, "execute_bash" | "execute_pwsh") => {
            let code = i32::from(result.error);
            format!("Output:\n{text}\n\n\nExit Code: {code}")
        }
        (AnyHarness::Hermes(_), Some(canonical)) => hermes_output(canonical, text, result.error),
        _ => text,
    }
}

/// A result of Hermes's own tool for `canonical`, in the shape that tool returns, so a result
/// carried in reads as one Hermes wrote. Hermes's own code reads some of them back. Its compactor
/// and its error checks read a `terminal` result's `exit_code` and `error`. The model copies a
/// `patch`'s `old_string` from `read_file`'s `N|` lines. Some of what a shape holds capture didn't
/// keep, such as an exit code or the size of a file. That is told from whether the call failed,
/// or left out.
fn hermes_output(canonical: &Canonical, text: String, error: bool) -> String {
    let failed = |key: &str| json!({ key: text }).to_string();
    let shaped = match canonical {
        Canonical::Shell { .. } | Canonical::PowerShell { .. } => {
            // Hermes's own, carried back into it: as it was.
            if serde_json::from_str::<Value>(&text).is_ok_and(|v| v.get("exit_code").is_some()) {
                return text;
            }
            json!({"output": text, "exit_code": i32::from(error), "error": null})
        }
        Canonical::Read { .. } if error => json!({"content": "", "error": text}),
        Canonical::Read { offset, .. } => {
            let first = offset.as_ref().and_then(Value::as_u64).unwrap_or(1).max(1);
            json!({"content": numbered(&text, first)})
        }
        Canonical::Write { .. } | Canonical::Glob { .. } | Canonical::Grep { .. } if error => {
            return failed("error");
        }
        Canonical::Write { path, content } => {
            json!({"bytes_written": content.len(), "files_modified": [path]})
        }
        Canonical::Edit { .. } | Canonical::MultiEdit { .. } if error => {
            json!({"success": false, "error": text})
        }
        Canonical::Edit { path, .. } | Canonical::MultiEdit { path, .. } => {
            json!({"success": true, "files_modified": [path]})
        }
        Canonical::Grep { .. } => {
            // Claude Code's search opens with a count of its own, such as `Found 2 files`, which is
            // no match.
            let found = |line: &str| {
                line.strip_prefix("Found ").and_then(|rest| rest.split_once(' ')).is_some_and(
                    |(n, what)| {
                        n.bytes().all(|b| b.is_ascii_digit())
                            && ["file", "files", "match", "matches", "line", "lines"]
                                .contains(&what.trim_end())
                    },
                )
            };
            let mut lines = text.lines().filter(|l| !l.trim().is_empty()).peekable();
            if lines.peek().is_some_and(|first| found(first)) {
                lines.next();
            }
            json!({"total_count": lines.count(), "matches_text": text})
        }
        Canonical::Glob { .. } => {
            let files: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            json!({"total_count": files.len(), "files": files})
        }
        // Hermes's search results are entries atuin can't fill from another agent's text.
        Canonical::WebSearch { .. } => return text,
        Canonical::WebFetch { url } => json!({"results": [{"url": url, "content": text}]}),
    };
    shaped.to_string()
}

/// A file read's `text` with its lines numbered as Hermes's `read_file` numbers them: `12|...`.
/// Numbers another agent put on them are kept, such as Claude Code's `    12\t` and opencode's
/// `00012| `. The lines of a read that numbered none are counted from `first`.
fn numbered(text: &str, first: u64) -> String {
    let split = |line: &str| -> Option<(u64, String)> {
        let trimmed = line.trim_start();
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        let n = trimmed[..digits].parse().ok()?;
        let rest = &trimmed[digits..];
        let rest = rest
            .strip_prefix('\t')
            .or_else(|| rest.strip_prefix("| "))
            .or_else(|| rest.strip_prefix('|'))
            .or_else(|| rest.strip_prefix('→'))?;
        Some((n, rest.to_owned()))
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines.iter().any(|line| split(line).is_some()) {
        return lines
            .iter()
            .map(|line| {
                split(line).map_or_else(|| (*line).to_owned(), |(n, rest)| format!("{n}|{rest}"))
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    lines.iter().zip(first..).map(|(line, n)| format!("{n}|{line}")).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::harnesstools::continuation::tests::{
        CLAUDE, CODEX, COPILOT, GROK, HERMES, KIRO, OPENCODE, PI,
    };

    /// Copilot as a target, for a case whose source must stay Claude Code (its name shows in
    /// a call kept foreign).
    const CLAUDE_TO_COPILOT: AnyHarness = COPILOT;

    fn carried(source_name: &str, input: Value, target: AnyHarness) -> (String, Value) {
        let call = ToolUse {
            id: ToolCallId::from("call_1".to_owned()),
            name: source_name.to_owned(),
            input,
        };
        let result = ToolResult {
            call: call.id.clone(),
            output: json!("ok"),
            error: false,
        };
        let source = if target.name() == CLAUDE.name() {
            PI
        } else {
            CLAUDE
        };
        // Resumed elsewhere than it ran (another machine).
        let (ran_in, cwd) = (Path::new("/work"), Path::new("/here"));
        let (call, _) =
            carry(source, target, &call, &result, ran_in, cwd, &mut CallIds::default()).remove(0);
        (call.name, call.input)
    }

    #[rstest]
    #[case::claude_to_opencode("Bash", json!({"command": "ls", "description": "list"}), OPENCODE, "bash", json!({"command": "ls"}))]
    #[case::codex_to_claude("exec_command", json!(r#"{"cmd":"cargo test","workdir":"/work"}"#), CLAUDE, "Bash", json!({"command": "cargo test"}))]
    #[case::codex_within("exec_command", json!(r#"{"cmd":"cargo test","workdir":"/work/crates/x"}"#), CLAUDE, "Bash", json!({"command": "cd crates/x && cargo test"}))]
    #[case::codex_elsewhere("exec_command", json!(r#"{"cmd":"ls","workdir":"/tmp/x y"}"#), PI, "bash", json!({"command": "cd '/tmp/x y' && ls"}))]
    #[case::codex_argv("shell", json!({"command": ["bash", "-lc", "rg foo"]}), CLAUDE, "Bash", json!({"command": "rg foo"}))]
    #[case::claude_to_codex("Bash", json!({"command": "ls"}), CODEX, "exec_command", json!(r#"{"cmd":"ls","workdir":"/here"}"#))]
    #[case::read("Read", json!({"file_path": "/a.rs", "limit": 20}), OPENCODE, "read", json!({"filePath": "/a.rs", "limit": 20}))]
    #[case::edit_to_pi("edit", json!({"filePath": "/a.rs", "oldString": "a", "newString": "b"}), PI, "edit", json!({"path": "/a.rs", "oldText": "a", "newText": "b"}))]
    #[case::pi_edit("edit", json!({"path": "/a.rs", "edits": [{"oldText": "a", "newText": "b"}]}), CLAUDE, "Edit", json!({"file_path": "/a.rs", "old_string": "a", "new_string": "b"}))]
    #[case::replace_all_kept_foreign("Edit", json!({"file_path": "/a", "old_string": "a", "new_string": "b", "replace_all": true}), PI, "claude-code_Edit", json!({"file_path": "/a", "old_string": "a", "new_string": "b", "replace_all": true}))]
    #[case::multi_edit_kept_foreign("edit", json!({"path": "/a", "edits": [{"oldText": "a", "newText": "b"}, {"oldText": "c", "newText": "d"}]}), CLAUDE, "pi_edit", json!({"path": "/a", "edits": [{"oldText": "a", "newText": "b"}, {"oldText": "c", "newText": "d"}]}))]
    #[case::codex_item_name("web_search", json!({"query": "atuin"}), CODEX, "claude-code_web_search", json!(r#"{"query":"atuin"}"#))]
    #[case::glob_to_pi("Glob", json!({"pattern": "**/*.rs"}), PI, "find", json!({"pattern": "**/*.rs"}))]
    #[case::grep("grep", json!({"pattern": "fn main", "include": "*.rs"}), CLAUDE, "Grep", json!({"pattern": "fn main", "glob": "*.rs"}))]
    #[case::read_to_codex("Read", json!({"file_path": "/a.rs"}), CODEX, "Read", json!(r#"{"file_path":"/a.rs"}"#))]
    #[case::mcp("mcp__atuin__ai_session_read", json!({"id": "x"}), OPENCODE, "mcp__atuin__ai_session_read", json!({"id": "x"}))]
    #[case::patch_freeform("apply_patch", json!("*** Begin Patch\n*** End Patch"), CLAUDE, "apply_patch", json!({"input": "*** Begin Patch\n*** End Patch"}))]
    #[case::odd_name("atuin.history:search", json!({}), CLAUDE, "atuin_history_search", json!({}))]
    #[case::claude_to_copilot("Bash", json!({"command": "ls"}), COPILOT, "bash", json!({"command": "ls"}))]
    #[case::antigravity_command("run_command", json!({"CommandLine": "ls", "Cwd": "/work/src", "WaitMsBeforeAsync": 5000}), CLAUDE, "Bash", json!({"command": "cd src && ls"}))]
    #[case::antigravity_read("read_file", json!({"Path": "/a.rs"}), CLAUDE, "Read", json!({"file_path": "/a.rs"}))]
    #[case::antigravity_write("write_file", json!({"Path": "/a.rs", "Content": "x", "Overwrite": true}), CLAUDE, "Write", json!({"file_path": "/a.rs", "content": "x"}))]
    #[case::antigravity_edit("edit_file", json!({"Path": "/a.rs", "Target": "a", "Replacement": "b"}), OPENCODE, "edit", json!({"filePath": "/a.rs", "oldString": "a", "newString": "b", "replaceAll": true}))]
    #[case::read_to_copilot("Read", json!({"file_path": "/a.rs", "offset": 10, "limit": 5}), COPILOT, "view", json!({"path": "/a.rs", "view_range": [10, 14]}))]
    #[case::whole_read_to_copilot("Read", json!({"file_path": "/a.rs"}), COPILOT, "view", json!({"path": "/a.rs"}))]
    #[case::read_from_an_offset_kept_foreign_by_copilot("Read", json!({"file_path": "/a.rs", "offset": 10}), COPILOT, "Read", json!({"file_path": "/a.rs", "offset": 10}))]
    #[case::read_of_a_limit_kept_foreign_by_copilot("Read", json!({"file_path": "/a.rs", "limit": 5}), COPILOT, "Read", json!({"file_path": "/a.rs", "limit": 5}))]
    #[case::whole_read_to_copilot("Read", json!({"file_path": "/a.rs"}), COPILOT, "view", json!({"path": "/a.rs"}))]
    #[case::copilot_view_to_claude("view", json!({"path": "/a.rs", "view_range": [10, 14]}), CLAUDE, "Read", json!({"file_path": "/a.rs", "offset": 10, "limit": 5}))]
    #[case::write_to_copilot("Write", json!({"file_path": "/a.rs", "content": "x"}), COPILOT, "create", json!({"path": "/a.rs", "file_text": "x"}))]
    #[case::copilot_create_to_pi("create", json!({"path": "/a.rs", "file_text": "x"}), PI, "write", json!({"path": "/a.rs", "content": "x"}))]
    #[case::edit_to_copilot("Edit", json!({"file_path": "/a.rs", "old_string": "a", "new_string": "b"}), COPILOT, "edit", json!({"path": "/a.rs", "old_str": "a", "new_str": "b"}))]
    #[case::copilot_edit_to_claude("edit", json!({"path": "/a.rs", "old_str": "a", "new_str": "b"}), CLAUDE, "Edit", json!({"file_path": "/a.rs", "old_string": "a", "new_string": "b"}))]
    #[case::replace_all_kept_foreign_by_copilot("Edit", json!({"file_path": "/a", "old_string": "a", "new_string": "b", "replace_all": true}), COPILOT, "claude-code_Edit", json!({"file_path": "/a", "old_string": "a", "new_string": "b", "replace_all": true}))]
    #[case::grep_kept_foreign_by_copilot("Grep", json!({"pattern": "fn main"}), CLAUDE_TO_COPILOT, "claude-code_Grep", json!({"pattern": "fn main"}))]
    #[case::claude_to_kiro("Bash", json!({"command": "ls", "description": "list"}), KIRO, "execute_bash", json!({"command": "ls"}))]
    #[case::read_to_kiro("Read", json!({"file_path": "/a.rs", "offset": 10, "limit": 5}), KIRO, "read_file", json!({"path": "/a.rs", "offset": 9, "limit": 5}))]
    #[case::read_from_line_0_to_kiro("Read", json!({"file_path": "/a.rs", "offset": 0}), KIRO, "read_file", json!({"path": "/a.rs", "offset": 0}))]
    #[case::write_to_kiro("create", json!({"path": "/a.rs", "file_text": "x"}), KIRO, "fs_write", json!({"path": "/a.rs", "text": "x"}))]
    #[case::kiro_write_to_claude("fs_write", json!({"path": "/a.rs", "text": "x"}), CLAUDE, "Write", json!({"file_path": "/a.rs", "content": "x"}))]
    #[case::edit_to_kiro("Edit", json!({"file_path": "/a", "old_string": "a", "new_string": "b"}), KIRO, "str_replace", json!({"path": "/a", "oldStr": "a", "newStr": "b"}))]
    #[case::replace_all_to_kiro("Edit", json!({"file_path": "/a", "old_string": "a", "new_string": "b", "replace_all": true}), KIRO, "str_replace", json!({"path": "/a", "oldStr": "a", "newStr": "b", "replace_all": true}))]
    #[case::kiro_edit_to_claude("str_replace", json!({"path": "/a", "oldStr": "a", "newStr": "b", "replace_all": true}), CLAUDE, "Edit", json!({"file_path": "/a", "old_string": "a", "new_string": "b", "replace_all": true}))]
    #[case::kiro_edit_to_pi("str_replace", json!({"path": "/a", "oldStr": "a", "newStr": "b", "replace_all": false}), PI, "edit", json!({"path": "/a", "oldText": "a", "newText": "b"}))]
    #[case::grep_to_kiro("Grep", json!({"pattern": "fn main", "glob": "*.rs"}), KIRO, "grep_search", json!({"query": "fn main", "includePattern": "**/*.rs", "caseSensitive": true}))]
    #[case::grep_under_a_dir_to_kiro("Grep", json!({"pattern": "fn main", "glob": "src/**/*.rs"}), KIRO, "grep_search", json!({"query": "fn main", "includePattern": "src/**/*.rs", "caseSensitive": true}))]
    #[case::insensitive_grep_to_kiro("Grep", json!({"pattern": "fn main", "-i": true}), KIRO, "grep_search", json!({"query": "fn main"}))]
    #[case::kiro_grep_to_claude("grep_search", json!({"query": "fn main", "includePattern": "**/*.rs", "explanation": "find it"}), CLAUDE, "Grep", json!({"pattern": "fn main", "glob": "**/*.rs", "-i": true}))]
    #[case::kiro_case_sensitive_grep_to_claude("grep_search", json!({"query": "fn main", "caseSensitive": true}), CLAUDE, "Grep", json!({"pattern": "fn main"}))]
    #[case::insensitive_grep_to_pi("Grep", json!({"pattern": "fn main", "-i": true}), PI, "grep", json!({"pattern": "fn main", "ignoreCase": true}))]
    #[case::pi_insensitive_grep_to_claude("grep", json!({"pattern": "fn main", "ignoreCase": true}), CLAUDE, "Grep", json!({"pattern": "fn main", "-i": true}))]
    #[case::insensitive_grep_kept_foreign_by_opencode("Grep", json!({"pattern": "fn main", "-i": true}), OPENCODE, "claude-code_Grep", json!({"pattern": "fn main", "-i": true}))]
    #[case::kiro_grep_kept_foreign_by_opencode("grep_search", json!({"query": "fn main"}), OPENCODE, "grep_search", json!({"query": "fn main"}))]
    #[case::grep_under_a_path_kept_foreign_by_kiro("Grep", json!({"pattern": "fn main", "path": "/a"}), KIRO, "Grep", json!({"pattern": "fn main", "path": "/a"}))]
    #[case::kiro_grep_excluding_kept_foreign("grep_search", json!({"query": "fn main", "caseSensitive": true, "excludePattern": "target/**"}), CLAUDE, "grep_search", json!({"query": "fn main", "caseSensitive": true, "excludePattern": "target/**"}))]
    #[case::glob_kept_foreign_by_kiro("Glob", json!({"pattern": "**/*.rs"}), KIRO, "Glob", json!({"pattern": "**/*.rs"}))]
    #[case::kiro_append_kept_foreign("fs_append", json!({"path": "/a", "text": "x"}), CLAUDE, "fs_append", json!({"path": "/a", "text": "x"}))]
    #[case::kiro_file_search_kept_foreign("file_search", json!({"query": "main"}), CLAUDE, "file_search", json!({"query": "main"}))]
    #[case::kiro_list_kept_foreign("list_directory", json!({"path": "/a"}), CLAUDE, "list_directory", json!({"path": "/a"}))]
    #[case::claude_to_hermes("Bash", json!({"command": "ls", "description": "list"}), HERMES, "terminal", json!({"command": "ls"}))]
    #[case::read_to_hermes("Read", json!({"file_path": "/a.rs", "offset": 10, "limit": 5}), HERMES, "read_file", json!({"path": "/a.rs", "offset": 10, "limit": 5}))]
    #[case::write_to_hermes("Write", json!({"file_path": "/a.rs", "content": "x"}), HERMES, "write_file", json!({"path": "/a.rs", "content": "x"}))]
    #[case::edit_to_hermes("Edit", json!({"file_path": "/a", "old_string": "a", "new_string": "b", "replace_all": true}), HERMES, "patch", json!({"path": "/a", "old_string": "a", "new_string": "b", "replace_all": true}))]
    #[case::grep_to_hermes("Grep", json!({"pattern": "fn main", "path": "src", "glob": "*.rs"}), HERMES, "search_files", json!({"pattern": "fn main", "target": "content", "path": "src", "file_glob": "*.rs"}))]
    #[case::insensitive_grep_kept_foreign_by_hermes("Grep", json!({"pattern": "fn main", "-i": true}), HERMES, "Grep", json!({"pattern": "fn main", "-i": true}))]
    #[case::glob_to_hermes("Glob", json!({"pattern": "**/*.rs"}), HERMES, "search_files", json!({"pattern": "**/*.rs", "target": "files"}))]
    #[case::web_search_to_hermes("WebSearch", json!({"query": "atuin"}), HERMES, "web_search", json!({"query": "atuin"}))]
    #[case::web_fetch_to_hermes("WebFetch", json!({"url": "https://atuin.sh", "prompt": "what is it"}), HERMES, "web_extract", json!({"urls": ["https://atuin.sh"]}))]
    #[case::web_search_kept_foreign("WebSearch", json!({"query": "atuin"}), PI, "WebSearch", json!({"query": "atuin"}))]
    #[case::hermes_name_kept_foreign_by_hermes("delegate_task", json!({"goal": "x"}), HERMES, "claude-code_delegate_task", json!({"goal": "x"}))]
    #[case::hermes_write_to_claude("write_file", json!({"path": "/a.rs", "content": "x"}), CLAUDE, "Write", json!({"file_path": "/a.rs", "content": "x"}))]
    #[case::hermes_patch_to_claude("patch", json!({"path": "/a", "old_string": "a", "new_string": "b"}), CLAUDE, "Edit", json!({"file_path": "/a", "old_string": "a", "new_string": "b"}))]
    #[case::hermes_patch_text_kept_foreign("patch", json!({"mode": "patch", "patch": "*** Begin Patch"}), CLAUDE, "patch", json!({"mode": "patch", "patch": "*** Begin Patch"}))]
    #[case::hermes_search_to_claude("search_files", json!({"pattern": "*.rs", "target": "files"}), CLAUDE, "Glob", json!({"pattern": "*.rs"}))]
    #[case::hermes_grep_to_claude("search_files", json!({"pattern": "TODO", "file_glob": "*.rs"}), CLAUDE, "Grep", json!({"pattern": "TODO", "glob": "*.rs"}))]
    #[case::multi_edit_kept_foreign_by_pi("MultiEdit", json!({"file_path": "/a", "edits": [{"old_string": "a", "new_string": "b"}, {"old_string": "c", "new_string": "d"}]}), PI, "MultiEdit", json!({"file_path": "/a", "edits": [{"old_string": "a", "new_string": "b"}, {"old_string": "c", "new_string": "d"}]}))]
    fn calls_translate(
        #[case] name: &str,
        #[case] input: Value,
        #[case] target: AnyHarness,
        #[case] want_name: &str,
        #[case] want_input: Value,
    ) {
        assert_eq!(carried(name, input, target), (want_name.to_owned(), want_input));
    }

    /// Kiro's `read_file` counts lines from 0, and Grok Build's, of the same name, from 1 as
    /// atuin's canonical read does.
    #[rstest]
    #[case::kiro(KIRO, json!({"path": "/a.rs", "offset": 0, "limit": 5}), json!({"file_path": "/a.rs", "offset": 1, "limit": 5}))]
    #[case::kiro_whole(KIRO, json!({"path": "/a.rs", "offset": null, "limit": null}), json!({"file_path": "/a.rs"}))]
    #[case::grok(GROK, json!({"target_file": "/a.rs", "offset": 10, "limit": 5}), json!({"file_path": "/a.rs", "offset": 10, "limit": 5}))]
    fn a_read_file_keeps_its_sources_line_numbers(
        #[case] source: AnyHarness,
        #[case] input: Value,
        #[case] want: Value,
    ) {
        let call = ToolUse {
            id: ToolCallId::from("call_1".to_owned()),
            name: "read_file".to_owned(),
            input,
        };
        let result = ToolResult {
            call: call.id.clone(),
            output: json!("ok"),
            error: false,
        };
        let here = Path::new("/work");
        let (call, _) =
            carry(source, CLAUDE, &call, &result, here, here, &mut CallIds::default()).remove(0);
        assert_eq!((call.name.as_str(), call.input), ("Read", want));
    }

    /// Codex 0.160+ makes its calls from a JavaScript `exec` script: one call is carried as that
    /// call, several shell commands as one, and anything else as the script it was.
    #[rstest]
    #[case::shell(r#"text(await tools.exec_command({cmd: "cargo test", workdir: "/work"}));"#, CLAUDE, "Bash", json!({"command": "cargo test"}))]
    #[case::shell_to_copilot(r#"await tools.exec_command({cmd: "ls", workdir: "/work/x"})"#, COPILOT, "bash", json!({"command": "cd x && ls"}))]
    #[case::patch(r#"await tools.apply_patch("*** Begin Patch\n*** End Patch")"#, CLAUDE, "apply_patch", json!({"input": "*** Begin Patch\n*** End Patch"}))]
    #[case::patch_to_copilot(r#"await tools.apply_patch("*** Begin Patch\n*** End Patch")"#, COPILOT, "codex_apply_patch", json!({"input": "*** Begin Patch\n*** End Patch"}))]
    #[case::shells(r#"text(await tools.exec_command({cmd: "echo a", workdir: "/work"})); text(await tools.exec_command({cmd: "ls", workdir: "/work/x"}));"#, PI, "bash", json!({"command": "(echo a\n)\n(cd x && ls\n)"}))]
    #[case::shells_ending_in_a_comment(r#"await tools.exec_command({cmd: "echo a # note"}); await tools.exec_command({cmd: "ls"})"#, PI, "bash", json!({"command": "(echo a # note\n)\n(ls\n)"}))]
    #[case::shell_and_patch(r#"await tools.exec_command({cmd: "ls"}); await tools.apply_patch("*** Begin Patch\n*** End Patch")"#, CLAUDE, "exec", json!({"input": r#"await tools.exec_command({cmd: "ls"}); await tools.apply_patch("*** Begin Patch\n*** End Patch")"#}))]
    #[case::branch(r#"if (false) { await tools.exec_command({cmd: "touch done"}) }"#, CLAUDE, "exec", json!({"input": r#"if (false) { await tools.exec_command({cmd: "touch done"}) }"#}))]
    #[case::loop_(r#"for (const d of ["a", "b"]) await tools.exec_command({cmd: "ls"})"#, CLAUDE, "exec", json!({"input": r#"for (const d of ["a", "b"]) await tools.exec_command({cmd: "ls"})"#}))]
    #[case::callback(r#"["a"].map(() => tools.exec_command({cmd: "ls"}))"#, CLAUDE, "exec", json!({"input": r#"["a"].map(() => tools.exec_command({cmd: "ls"}))"#}))]
    #[case::method(r#"const o = { run() { tools.exec_command({cmd: "ls"}) } }"#, CLAUDE, "exec", json!({"input": r#"const o = { run() { tools.exec_command({cmd: "ls"}) } }"#}))]
    #[case::not_whole(r"await tools.exec_command({cmd: process.argv[2]})", CLAUDE, "exec", json!({"input": r"await tools.exec_command({cmd: process.argv[2]})"}))]
    fn codex_exec_scripts_are_carried_as_their_calls(
        #[case] script: &str,
        #[case] target: AnyHarness,
        #[case] want_name: &str,
        #[case] want_input: Value,
    ) {
        let call = ToolUse {
            id: ToolCallId::from("call_1".to_owned()),
            name: "exec".to_owned(),
            input: json!(script),
        };
        let result = ToolResult {
            call: call.id.clone(),
            output: json!("ok"),
            error: false,
        };
        let (ran_in, cwd) = (Path::new("/work"), Path::new("/here"));
        let carried = carry(CODEX, target, &call, &result, ran_in, cwd, &mut CallIds::default());
        let [(call, _)] = carried.try_into().unwrap();
        assert_eq!((call.name.as_str(), call.input), (want_name, want_input));
    }

    #[rstest]
    #[case::string(json!("3 passed"), "3 passed")]
    #[case::blocks(json!([{"type": "text", "text": "a"}, {"type": "input_text", "text": "b"}]), "a\nb")]
    #[case::uncaptured(Value::Null, UNCAPTURED_OUTPUT)]
    #[case::structured(json!({"exit": 0}), r#"{"exit":0}"#)]
    fn outputs_become_text(#[case] output: Value, #[case] want: &str) {
        let result = ToolResult {
            call: ToolCallId::from("c1".to_owned()),
            output,
            error: false,
        };
        assert_eq!(output_text(&result), want);
    }

    /// Kiro's shell tool reports its output under `Output:` with the command's exit code, which
    /// a result carried into Kiro gets too: 0, or 1 for a call that failed.
    #[rstest]
    #[case::ok(false, "Output:\n3 passed\n\n\nExit Code: 0")]
    #[case::failed(true, "Output:\n3 passed\n\n\nExit Code: 1")]
    fn a_shell_result_for_kiro_reports_an_exit_code(#[case] error: bool, #[case] want: &str) {
        let call = ToolUse {
            id: ToolCallId::from("call_1".to_owned()),
            name: "Bash".to_owned(),
            input: json!({"command": "cargo test"}),
        };
        let result = ToolResult {
            call: call.id.clone(),
            output: json!("3 passed"),
            error,
        };
        let (ran_in, cwd) = (Path::new("/work"), Path::new("/work"));
        let (_, carried) =
            carry(CLAUDE, KIRO, &call, &result, ran_in, cwd, &mut CallIds::default()).remove(0);
        assert_eq!(carried.output, json!(want));
        assert_eq!(carried.error, error);
        // A read's output is as it was.
        let read = ToolUse {
            id: ToolCallId::from("call_2".to_owned()),
            name: "Read".to_owned(),
            input: json!({"file_path": "/a.rs"}),
        };
        let (_, carried) =
            carry(CLAUDE, KIRO, &read, &result, ran_in, cwd, &mut CallIds::default()).remove(0);
        assert_eq!(carried.output, json!("3 passed"));
    }

    /// `name` with `input`, answered `output`, carried from Claude Code into Hermes: each call and
    /// its result's output. The result failed when `error` is set.
    fn into_hermes(name: &str, input: Value, output: &str, error: bool) -> Vec<(ToolUse, String)> {
        let call = ToolUse {
            id: ToolCallId::from("toolu_01".to_owned()),
            name: name.to_owned(),
            input,
        };
        let result = ToolResult {
            call: call.id.clone(),
            output: json!(output),
            error,
        };
        let here = Path::new("/work");
        carry(CLAUDE, HERMES, &call, &result, here, here, &mut CallIds::default())
            .into_iter()
            .map(|(call, result)| {
                assert_eq!(result.call, call.id);
                assert_eq!(result.error, error);
                (call, result.output.as_str().unwrap().to_owned())
            })
            .collect()
    }

    fn output(name: &str, input: Value, output: &str, error: bool) -> Value {
        let carried = into_hermes(name, input, output, error);
        let [(_, output)] = carried.as_slice() else {
            panic!("one call: {carried:?}");
        };
        serde_json::from_str(output).unwrap_or_else(|_| json!(output))
    }

    /// A result carried into Hermes takes the shape Hermes's own tool returns, which Hermes's code
    /// reads back: a shell command's exit code, and a read's `N|` lines. A call that failed gets
    /// exit code 1.
    #[rstest]
    #[case::ran("Bash", json!({"command": "ls"}), "a b", false, json!({"output": "a b", "exit_code": 0, "error": null}))]
    #[case::shell_failed("Bash", json!({"command": "ls /nope"}), "No such file", true, json!({"output": "No such file", "exit_code": 1, "error": null}))]
    #[case::read_numbered_by_claude("Read", json!({"file_path": "/a"}), "     9\tfn main() {\n    10\t}", false, json!({"content": "9|fn main() {\n10|}"}))]
    #[case::read_numbered_by_opencode("read", json!({"filePath": "/a"}), "<file>\n00009| fn main() {\n</file>", false, json!({"content": "<file>\n9|fn main() {\n</file>"}))]
    #[case::read_plain_from_its_offset("Read", json!({"file_path": "/a", "offset": 3}), "c\nd", false, json!({"content": "3|c\n4|d"}))]
    #[case::read_failed("Read", json!({"file_path": "/a"}), "File does not exist.", true, json!({"content": "", "error": "File does not exist."}))]
    #[case::wrote("Write", json!({"file_path": "/a", "content": "hello"}), "File created", false, json!({"bytes_written": 5, "files_modified": ["/a"]}))]
    #[case::edited("Edit", json!({"file_path": "/a", "old_string": "a", "new_string": "b"}), "The file /a has been updated.", false, json!({"success": true, "files_modified": ["/a"]}))]
    #[case::edit_failed("Edit", json!({"file_path": "/a", "old_string": "a", "new_string": "b"}), "String to replace not found", true, json!({"success": false, "error": "String to replace not found"}))]
    #[case::grepped("Grep", json!({"pattern": "x"}), "a.rs\nb.rs", false, json!({"total_count": 2, "matches_text": "a.rs\nb.rs"}))]
    #[case::grepped_by_claude("Grep", json!({"pattern": "x"}), "Found 1 file\n/w/a.rs", false, json!({"total_count": 1, "matches_text": "Found 1 file\n/w/a.rs"}))]
    #[case::globbed("Glob", json!({"pattern": "*.rs"}), "a.rs\nb.rs\n", false, json!({"total_count": 2, "files": ["a.rs", "b.rs"]}))]
    #[case::searched("WebSearch", json!({"query": "atuin"}), "Atuin: magical shell history", false, json!("Atuin: magical shell history"))]
    #[case::fetched("WebFetch", json!({"url": "https://atuin.sh", "prompt": "?"}), "A shell history tool.", false, json!({"results": [{"url": "https://atuin.sh", "content": "A shell history tool."}]}))]
    #[case::foreign("mcp__atuin__history", json!({}), "plain", false, json!("plain"))]
    fn results_carried_into_hermes_take_its_shapes(
        #[case] name: &str,
        #[case] input: Value,
        #[case] said: &str,
        #[case] error: bool,
        #[case] want: Value,
    ) {
        assert_eq!(output(name, input, said, error), want);
    }

    /// A Hermes `terminal` result carried back into Hermes is left as it was, its real exit code
    /// with it.
    #[rstest]
    fn a_hermes_shell_result_stays_as_it_was() {
        let envelope = r#"{"output": "x", "exit_code": 2, "error": null}"#;
        let carried = into_hermes("terminal", json!({"command": "false"}), envelope, true);
        assert_eq!(carried[0].1, envelope);
    }

    /// Hermes's `patch` makes one replacement, so a multi-edit is a call each, every one
    /// answered by the edit's result.
    #[rstest]
    fn a_multi_edit_is_a_patch_per_replacement() {
        let carried = into_hermes(
            "MultiEdit",
            json!({"file_path": "/a", "edits": [{"old_string": "a", "new_string": "b"}, {"old_string": "c", "new_string": "d", "replace_all": true}]}),
            "Applied 2 edits",
            false,
        );
        let calls: Vec<(&str, &str, Value)> = carried
            .iter()
            .map(|(call, _)| (call.id.as_ref(), call.name.as_str(), call.input.clone()))
            .collect();
        assert_eq!(calls, [
            ("toolu_01", "patch", json!({"path": "/a", "old_string": "a", "new_string": "b"})),
            (
                "toolu_01_2",
                "patch",
                json!({"path": "/a", "old_string": "c", "new_string": "d", "replace_all": true})
            ),
        ]);
        assert!(carried.iter().all(|(_, output)| output.contains(r#""success":true"#)));
    }

    #[rstest]
    fn call_ids_are_ones_the_apis_take_and_unique() {
        let mut ids = CallIds::default();
        let a = ids.mint(&ToolCallId::from("call_x|fc_y".to_owned()));
        let b = ids.mint(&ToolCallId::from("call_x_fc_y".to_owned()));
        assert_eq!(a.as_ref(), "call_x_fc_y");
        assert_eq!(b.as_ref(), "call_x_fc_y_2");
        let long = ids.mint(&ToolCallId::from("x".repeat(100)));
        assert_eq!(long.as_ref().len(), MAX_NAME);
    }

    #[rstest]
    fn powershell_calls_preserve_shell_kind_across_harnesses() {
        let call = ToolUse {
            id: ToolCallId::from("toolu_ps1".to_owned()),
            name: "PowerShell".to_owned(),
            input: json!({"command": "Get-ChildItem"}),
        };
        let result = ToolResult {
            call: call.id.clone(),
            output: json!("a.rs"),
            error: false,
        };
        let here = Path::new("/work");

        let to_claude = carry(CLAUDE, CLAUDE, &call, &result, here, here, &mut CallIds::default());
        assert_eq!(to_claude[0].0.name, "PowerShell");
        assert_eq!(to_claude[0].0.input, json!({"command": "Get-ChildItem"}));

        let to_kiro = carry(CLAUDE, KIRO, &call, &result, here, here, &mut CallIds::default());
        assert_eq!(to_kiro[0].0.name, "execute_pwsh");
        assert_eq!(to_kiro[0].0.input, json!({"command": "Get-ChildItem"}));
        assert_eq!(to_kiro[0].1.output, json!("Output:\na.rs\n\n\nExit Code: 0"));

        let to_codex = carry(CLAUDE, CODEX, &call, &result, here, here, &mut CallIds::default());
        assert_eq!(to_codex[0].0.name, "PowerShell");
        assert_eq!(
            to_codex[0].0.input,
            Value::String(json!({"command": "Get-ChildItem"}).to_string())
        );

        let to_hermes = carry(CLAUDE, HERMES, &call, &result, here, here, &mut CallIds::default());
        assert_eq!(to_hermes[0].0.name, "PowerShell");
        assert_eq!(to_hermes[0].0.input, json!({"command": "Get-ChildItem"}));
    }
}
