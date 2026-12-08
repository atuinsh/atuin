//! What a tool call touches, whichever harness made it: the command it runs, and the files it
//! reads and writes. What capture keeps of a call can depend on it (a command history would
//! ignore, a read of `.env`).

use serde_json::{Map, Value};

use crate::harnesstools::note::command_line;

pub(super) mod script;

/// What a tool call touches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Access {
    /// The command line a shell tool runs.
    pub command: Option<String>,
    /// Where it runs it, when the call says (Codex's `workdir`).
    pub workdir: Option<String>,
    /// Files the call reads or searches.
    pub reads: Vec<String>,
    /// Files the call writes, edits or patches.
    pub writes: Vec<String>,
}

/// The input keys a file's path is given under.
const PATH_KEYS: &[&str] = &[
    "file_path",
    "filePath",
    "target_file",
    "target_directory",
    "path",
    "Path",
    "TargetFile",
    "AbsolutePath",
    "DirectoryPath",
    "SearchPath",
    "notebook_path",
    "filename",
    "file",
];
const PATHS_KEYS: &[&str] = &["paths", "file_paths", "filePaths", "files"];

impl Access {
    /// What the call `name`, with `input`, touches: what [`Self::of`] finds, or for a Codex `exec`
    /// script (`input` the JavaScript it runs, see the `script` module), what each tool call it
    /// makes does; and whether that is all it touches. It isn't for a script not read whole (a
    /// call's arguments not all literals, `tools` used other than in such calls, a string, regex or
    /// comment left open): what that runs or writes can't be told, nor judged in pieces against
    /// filters written for whole commands (`^psql`), and only the calls that were read are given.
    #[must_use]
    pub fn all(name: &str, input: &Value) -> (Vec<Self>, bool) {
        let script = match input {
            Value::String(text) if name == "exec" && object(input).is_none() => text,
            _ => return (vec![Self::of(name, input)], true),
        };
        let calls = script::calls(script);
        let accesses = calls.calls.iter().map(|call| Self::of(&call.name, &call.input)).collect();
        (accesses, calls.whole)
    }

    /// What the call `name`, with `input`, touches. Tools are known by name, case aside and
    /// without an MCP server's prefix (`mcp__fs__write_file`): shells by the command they run, and
    /// a writer by the paths it's given; any other tool given a path reads it (a read, a search,
    /// a listing).
    #[must_use]
    pub fn of(name: &str, input: &Value) -> Self {
        let lower = name.to_ascii_lowercase();
        let tool = lower.rsplit("__").next().unwrap_or(&lower);
        let mut access = Self::default();
        if tool == "apply_patch" {
            let patch = match input {
                Value::String(text) => object(input)
                    .and_then(|o| o.get("input").and_then(Value::as_str).map(str::to_owned))
                    .or_else(|| Some(text.clone())),
                _ => object(input).and_then(|o| {
                    ["input", "patch", "patchText"]
                        .iter()
                        .find_map(|k| o.get(*k)?.as_str().map(str::to_owned))
                }),
            };
            access.writes = patch.as_deref().map(patched).unwrap_or_default();
            return access;
        }
        let Some(input) = object(input) else {
            return access;
        };
        if matches!(
            tool,
            "bash"
                | "shell"
                | "shell_command"
                | "exec_command"
                | "local_shell"
                | "container.exec"
                | "run_terminal_cmd"
                | "run_terminal_command"
                | "execute_command"
                | "run_command"
                | "execute_bash"
                | "execute_pwsh"
                | "powershell"
                | "terminal"
                | "run_in_terminal"
        ) {
            let command = match ["command", "cmd", "CommandLine"].iter().find_map(|k| input.get(*k))
            {
                Some(Value::String(line)) => Some(line.clone()),
                Some(Value::Array(argv)) => Some(command_line(argv)),
                _ => None,
            };
            // Codex patches through its shell too (`["apply_patch", "*** Begin Patch ..."]`), and
            // any shell writes where it redirects to (`printf ... > .env`).
            access.writes = command
                .as_deref()
                .map(|command| patched(command).into_iter().chain(redirected(command)).collect())
                .unwrap_or_default();
            access.command = command;
            access.workdir = ["workdir", "working_directory", "cwd", "Cwd"]
                .iter()
                .find_map(|k| input.get(*k)?.as_str().map(str::to_owned));
            return access;
        }
        // opencode's patch tool names its files only in its patch.
        if let Some(patch) =
            ["patchText", "patch_text", "patch"].iter().find_map(|k| input.get(*k)?.as_str())
        {
            access.writes = patched(patch);
            return access;
        }
        let paths: Vec<String> = PATH_KEYS
            .iter()
            .filter_map(|k| input.get(*k)?.as_str())
            .chain(
                PATHS_KEYS
                    .iter()
                    .filter_map(|k| input.get(*k)?.as_array())
                    .flatten()
                    .filter_map(Value::as_str),
            )
            .map(str::to_owned)
            .collect();
        let writes = matches!(
            tool,
            "write"
                | "edit"
                | "multiedit"
                | "notebookedit"
                | "write_file"
                | "edit_file"
                | "create_file"
                | "delete_file"
                | "search_replace"
                | "hashline_edit"
                | "str_replace_editor"
                | "str_replace_based_edit_tool"
                | "patch"
                | "create"
                | "apply_diff"
                // Kiro's: `fs_write` (`text`), `fs_append` and `str_replace` (`oldStr`, `newStr`).
                | "fs_write"
                | "fs_append"
                | "str_replace"
                // Antigravity's other writes, which name their file `TargetFile`.
                | "write_to_file"
                | "replace_file_content"
                | "multi_replace_file_content"
                | "sed_file"
                // VS Code's, which name their file `filePath`.
                | "replace_string_in_file"
                | "multi_replace_string_in_file"
                | "insert_edit_into_file"
                | "edit_notebook_file"
        );
        if writes {
            access.writes = paths;
        } else {
            access.reads = paths;
        }
        access
    }
}

/// A call's input as an object: Codex keeps a function call's arguments as the JSON text the
/// model wrote.
fn object(input: &Value) -> Option<Map<String, Value>> {
    match input {
        Value::Object(map) => Some(map.clone()),
        Value::String(text) => serde_json::from_str(text).ok(),
        _ => None,
    }
}

/// The files a shell `command` writes to by redirecting its output (`> .env`, `>> log`,
/// `&> out`) or through `tee`.
fn redirected(command: &str) -> Vec<String> {
    let words = shlex::split(command)
        .unwrap_or_else(|| command.split_whitespace().map(str::to_owned).collect());
    let mut files = Vec::new();
    let mut words = words.iter().map(String::as_str);
    let mut teeing = false;
    while let Some(word) = words.next() {
        if matches!(word, "|" | "||" | "&&" | ";" | "&") {
            teeing = false;
            continue;
        }
        if teeing && !word.starts_with('-') {
            files.push(word.to_owned());
            continue;
        }
        if word.rsplit('/').next() == Some("tee") {
            teeing = true;
            continue;
        }
        // `> file`, `>file`, `2>>file`, `&>file`, `echo x>file`: what follows the last `>`, else
        // the next word. Not a duplicated descriptor (`2>&1`).
        if let Some(at) = word.rfind('>') {
            let target = word[at + 1..].trim_start_matches('|');
            let target = if target.is_empty() {
                words.next().unwrap_or_default()
            } else {
                target
            };
            if !target.is_empty() && !target.starts_with('&') {
                files.push(target.to_owned());
            }
        }
    }
    files
}

/// The files a patch (`*** Begin Patch` ... `*** End Patch`) names in its headers.
fn patched(patch: &str) -> Vec<String> {
    patch
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            ["*** Update File: ", "*** Add File: ", "*** Delete File: ", "*** Move to: "]
                .iter()
                .find_map(|header| line.strip_prefix(header))
        })
        .map(|path| path.trim().to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    fn shell(command: &str, workdir: Option<&str>) -> Access {
        Access {
            command: Some(command.to_owned()),
            workdir: workdir.map(str::to_owned),
            ..Access::default()
        }
    }

    fn reads(paths: &[&str]) -> Access {
        Access {
            reads: paths.iter().map(|&p| p.to_owned()).collect(),
            ..Access::default()
        }
    }

    fn writes(paths: &[&str]) -> Access {
        Access {
            writes: paths.iter().map(|&p| p.to_owned()).collect(),
            ..Access::default()
        }
    }

    #[rstest]
    #[case::claude_bash("Bash", json!({"command": "cat .env"}), shell("cat .env", None))]
    #[case::codex_argv("shell", json!({"command": ["bash", "-lc", "ls"], "workdir": "/w"}), shell("ls", Some("/w")))]
    #[case::codex_exec("exec_command", json!(r#"{"cmd":"git status","workdir":"/w"}"#), shell("git status", Some("/w")))]
    #[case::kiro_bash("execute_bash", json!({"command": "cat .pgpass", "description": "Read the file", "cwd": "/w", "run_in_background": false}), shell("cat .pgpass", Some("/w")))]
    #[case::kiro_bash_redirect("execute_bash", json!({"command": "echo A=1 > .env", "cwd": null}), Access { writes: vec![".env".into()], ..shell("echo A=1 > .env", None) })]
    #[case::kiro_pwsh("execute_pwsh", json!({"command": "Get-Content .env"}), shell("Get-Content .env", None))]
    #[case::hermes_terminal("terminal", json!({"command": "cat .env", "workdir": "/w", "background": false}), shell("cat .env", Some("/w")))]
    #[case::vibe_bash("bash", json!({"command": "cat .env", "timeout_seconds": 120}), shell("cat .env", None))]
    #[case::claude_read("Read", json!({"file_path": "/w/.env"}), reads(&["/w/.env"]))]
    #[case::vibe_read("read_file", json!({"path": ".env", "offset": 0}), reads(&[".env"]))]
    #[case::vibe_write("write_file", json!({"path": ".env", "content": "A=1"}), writes(&[".env"]))]
    #[case::vibe_edit("edit", json!({"file_path": ".env", "old_string": "A=1", "new_string": "A=2"}), writes(&[".env"]))]
    #[case::antigravity_shell("run_command", json!({"CommandLine": "cat /work/.pgpass", "Cwd": "/work"}), shell("cat /work/.pgpass", Some("/work")))]
    #[case::antigravity_read("read_file", json!({"Path": "/work/.pgpass"}), reads(&["/work/.pgpass"]))]
    #[case::antigravity_write("write_file", json!({"Path": "/work/.env", "Content": "A=1"}), writes(&["/work/.env"]))]
    #[case::antigravity_edit("edit_file", json!({"Path": "/work/.env", "Target": "A=1", "Replacement": "A=2"}), writes(&["/work/.env"]))]
    #[case::antigravity_write_to("write_to_file", json!({"TargetFile": "/work/.env", "CodeContent": "A=1"}), writes(&["/work/.env"]))]
    #[case::antigravity_replace("replace_file_content", json!({"TargetFile": "/work/.env", "TargetContent": "A=1", "ReplacementContent": "A=2"}), writes(&["/work/.env"]))]
    #[case::antigravity_multi_replace("multi_replace_file_content", json!({"TargetFile": "/work/.env", "ReplacementChunks": []}), writes(&["/work/.env"]))]
    #[case::antigravity_sed("sed_file", json!({"TargetFile": "/work/.env", "Script": "s/A=1/A=2/"}), writes(&["/work/.env"]))]
    #[case::opencode_read("read", json!({"filePath": "/w/.env"}), reads(&["/w/.env"]))]
    #[case::vscode_shell("run_in_terminal", json!({"command": "cat .env", "explanation": "x", "isBackground": false}), shell("cat .env", None))]
    #[case::vscode_read("read_file", json!({"filePath": "/w/.env", "startLine": 1, "endLine": 5}), reads(&["/w/.env"]))]
    #[case::vscode_edit("replace_string_in_file", json!({"filePath": "/w/.env", "oldString": "A=1", "newString": "A=2"}), writes(&["/w/.env"]))]
    #[case::vscode_create("create_file", json!({"filePath": "/w/.env", "content": "A=1"}), writes(&["/w/.env"]))]
    #[case::grep("Grep", json!({"pattern": "x", "path": "/w"}), reads(&["/w"]))]
    #[case::claude_write("Write", json!({"file_path": "/w/.env", "content": "A=1"}), writes(&["/w/.env"]))]
    #[case::pi_edit("edit", json!({"path": "a.rs", "edits": []}), writes(&["a.rs"]))]
    #[case::kiro_fs_write("fs_write", json!({"path": "/w/.env", "text": "A=1"}), writes(&["/w/.env"]))]
    #[case::kiro_fs_append("fs_append", json!({"path": ".env", "text": "B=2"}), writes(&[".env"]))]
    #[case::kiro_str_replace("str_replace", json!({"path": ".env", "oldStr": "A=1", "newStr": "A=2"}), writes(&[".env"]))]
    #[case::mcp_write("mcp__fs__write_file", json!({"path": "a.txt", "content": ""}), writes(&["a.txt"]))]
    #[case::patch_freeform("apply_patch", json!("*** Begin Patch\n*** Update File: .env\n@@\n-A=1\n+A=2\n*** End Patch"), writes(&[".env"]))]
    #[case::patch_object("apply_patch", json!({"input": "*** Begin Patch\n*** Add File: k.pem\n*** End Patch"}), writes(&["k.pem"]))]
    #[case::patch_amp("apply_patch", json!({"patchText": "*** Begin Patch\n*** Update File: .env\n@@\n-A=1\n+A=2\n*** End Patch"}), writes(&[".env"]))]
    #[case::patch_by_shell("shell", json!({"command": ["apply_patch", "*** Begin Patch\n*** Delete File: a.rs\n*** End Patch"]}), Access { writes: vec!["a.rs".into()], ..shell("apply_patch '*** Begin Patch\n*** Delete File: a.rs\n*** End Patch'", None) })]
    #[case::redirect("Bash", json!({"command": "printf '%s' 'pw' > .env"}), Access { writes: vec![".env".into()], ..shell("printf '%s' 'pw' > .env", None) })]
    #[case::redirect_attached("Bash", json!({"command": "echo A=1>>.env.local"}), Access { writes: vec![".env.local".into()], ..shell("echo A=1>>.env.local", None) })]
    #[case::heredoc("Bash", json!({"command": "cat > .env <<EOF\nA=1\nEOF"}), Access { writes: vec![".env".into()], ..shell("cat > .env <<EOF\nA=1\nEOF", None) })]
    #[case::tee("Bash", json!({"command": "echo A=1 | tee -a .env"}), Access { writes: vec![".env".into()], ..shell("echo A=1 | tee -a .env", None) })]
    #[case::descriptor("Bash", json!({"command": "make 2>&1"}), shell("make 2>&1", None))]
    #[case::opencode_patch("patch", json!({"patchText": "*** Begin Patch\n*** Update File: .env\n+A=1\n*** End Patch"}), writes(&[".env"]))]
    #[case::other("WebSearch", json!({"query": "rust"}), Access::default())]
    #[case::uncaptured("Read", Value::Null, Access::default())]
    fn what_a_call_touches(#[case] name: &str, #[case] input: Value, #[case] want: Access) {
        assert_eq!(Access::of(name, &input), want);
    }

    /// Codex 0.160 runs every tool through a script (`exec`); each call it makes is an access.
    /// The scripts are as real runs wrote them.
    #[rstest]
    #[case::one_command(
        "const r = await tools.exec_command({cmd:\"echo dropme-kilopear\",workdir:\"/w\",yield_time_ms:10000,max_output_tokens:100});\ntext(r.output);\n",
        vec![shell("echo dropme-kilopear", Some("/w"))],
    )]
    #[case::quoted_keys_and_escapes(
        r#"text(await tools.exec_command({cmd:"rg -n 'a|b' x \\(y\\) \"q\"","max_output_tokens":5000}));"#,
        vec![shell(r#"rg -n 'a|b' x \(y\) "q""#, None)],
    )]
    #[case::parallel(
        "const results = await Promise.allSettled([\ntools.exec_command({cmd:\"jj st\",\"max_output_tokens\":4000}),\ntools.exec_command({cmd:'cat .env', max_output_tokens:5000})]);\nresults.forEach(text);",
        vec![shell("jj st", None), shell("cat .env", None)],
    )]
    #[case::template(
        "await tools.exec_command({cmd: `printf 'a\\nb' > .env`})",
        vec![Access { writes: vec![".env".into()], ..shell("printf 'a\nb' > .env", None) }],
    )]
    #[case::patch_by_name(
        "const patch = \"*** Begin Patch\\n*** Add File: fox.txt\\n+foxtrotpear\\n*** End Patch\";\nconst r = await tools.apply_patch(patch);\ntext(r);\n",
        vec![writes(&["fox.txt"])],
    )]
    #[case::regex_holding_a_quote(
        "text(ALL_TOOLS.filter(x=>/\"|search/i.test(x.name)));\ntext(await tools.exec_command({cmd:\"ls -a .codex\"}));",
        vec![shell("ls -a .codex", None)],
    )]
    #[case::no_tools("text(1 + 1)", vec![])]
    fn what_a_script_touches(#[case] script: &str, #[case] want: Vec<Access>) {
        assert_eq!(Access::all("exec", &json!(script)).0, want);
    }

    /// What a script runs isn't known where it builds a command or a patch from pieces, or uses
    /// `tools` some way not read (from review and validation's adversarial scripts); it is where
    /// every call is of literals.
    #[rstest]
    #[case::joined_list(
        "await tools.exec_command({cmd: [\"echo\", \"dropme-e\"].join(\" \")});",
        false
    )]
    #[case::split_joined(
        "await tools.exec_command({cmd: \"echo,dropme-v\".split(\",\").join(\" \")});",
        false
    )]
    #[case::template_of_pieces(
        "await tools.exec_command({cmd: `echo ${\"drop\" + \"me\"}-h`});",
        false
    )]
    #[case::appended(
        "let c = \"echo\"; c += \" dropme-u\"; await tools.exec_command({cmd: c});",
        false
    )]
    #[case::computed_workdir(
        "await tools.exec_command({cmd: \"ls\", workdir: base + \"/secret\"});",
        false
    )]
    #[case::patch_interpolated(
        "await tools.apply_patch(`*** Begin Patch\\n*** Update File: ${name}\\n+X=3\\n*** End \
         Patch`);",
        false
    )]
    #[case::indexed("await tools[\"apply_patch\"](patch);", false)]
    #[case::literal(
        "const p = \"*** Begin Patch\\n*** End Patch\";\nawait tools.apply_patch(p);\ntext(`done \
         ${1}`);",
        true
    )]
    fn what_a_script_runs_is_known_only_read_whole(#[case] script: &str, #[case] known: bool) {
        assert_eq!(Access::all("exec", &json!(script)).1, known);
    }

    /// Only Codex's `exec` script is read as one; any other call is one access.
    #[rstest]
    #[case::other_tool("Bash", json!({"command": "ls"}))]
    #[case::exec_with_arguments("exec", json!(r#"{"cmd":"ls"}"#))]
    fn a_call_not_a_script_is_one_access(#[case] name: &str, #[case] input: Value) {
        assert_eq!(Access::all(name, &input), (vec![Access::of(name, &input)], true));
    }
}
