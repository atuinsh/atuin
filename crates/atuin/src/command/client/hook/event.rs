//! The domain event the hook command acts on.
//!
//! When an agent sends a hook event through the [`WireHookEvent`] interface, this may or may not be
//! an event we care about. If we don't know how to deserialize it/don't care for it, we need to
//! drop that on the floor. The [`HookEvent`] type represents agent events we know/care about.

use std::path::PathBuf;

use atuin_common::harnesstools::AnyHarness;
use atuin_common::string::NonNulStr;
use jiff::Timestamp;
use serde_json::error::Category;

use super::wire::{
    HermesEventName, HermesTerminalOutcome, HermesToolName, HookEventName, WireHermesEvent,
    WireHookEvent, WireToolName,
};
use crate::i18n::fl;

/// Why a hook payload could not be parsed.
///
/// A payload that is well-formed JSON but not an event Atuin models is *not* an
/// error — it reduces to `Ok(None)`. Only input an agent could never send by
/// design surfaces here.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    /// The payload on stdin was not valid JSON — a syntax error or truncated
    /// input. Agents always emit syntactically valid JSON, so this signals a
    /// real fault rather than an event to skip.
    #[error("{}", fl!("hook-malformed-json", line = *.line, column = *.column))]
    MalformedJson {
        line: usize,
        column: usize,
        #[source]
        source: serde_json::Error,
    },
}

/// An agent hook event Atuin cares about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookEvent {
    /// A session started in `cwd`, before any of its messages; tell the daemon, so who its thread
    /// will be shared with can be told before its first message is captured.
    SessionStart {
        session_id: String,
        cwd: PathBuf,
    },
    /// A Bash command is about to run; open a history entry.
    Start {
        command: NonNulStr,
        intent: Option<String>,
        tool_use_id: String,
        /// Where it runs, when the event says so: Hermes's does, since its hooks run in its
        /// gateway's directory. Other agents run their hooks in the command's directory.
        cwd: Option<PathBuf>,
        /// When it started, when the event says so: Hermes's plugin queues its events, so one
        /// can reach atuin well after its command started. Others' arrive as it starts.
        at: Option<Timestamp>,
    },
    /// A Bash command finished; close the matching history entry.
    End {
        tool_use_id: String,
        /// Its exit code, when the event says it.
        exit: Option<i64>,
        /// The session's transcript, where Codex records the exit code its event doesn't say.
        transcript: Option<PathBuf>,
        /// How long it ran, in nanoseconds, when the event says so (Hermes's does; see
        /// [`HookEvent::Start::at`]). Otherwise it runs until this event arrives.
        duration: Option<u64>,
    },
    /// A Bash command started, but its end will never be known (Hermes moved it to the
    /// background); drop the history entry its start opened, as a command started in the
    /// background is never recorded.
    Cancel {
        tool_use_id: String,
    },
    /// The user submitted a prompt in the session, which the hook can add context to.
    PromptSubmitted {
        session_id: String,
    },
}

impl HookEvent {
    /// Reduce a decoded wire event from `harness` to a [`HookEvent`], or `None` when we don't care
    /// about the given event.
    ///
    /// We **don't** care about:
    ///   - Prompts without a session.
    ///   - A session's start that names no session or directory.
    ///   - Non-shell tool invocations.
    ///   - Tool invocations which are missing a `tool_use_id`, unless the session and the
    ///     command can stand in for it ([`correlation_key`]).
    ///   - Prompts of subagents (Codex's `agent_id`) and turns that Vibe starts itself
    ///     (`input_kind = "context"`).
    ///   - Commands started in the background (Copilot's `mode: async`, Kiro's
    ///     `run_in_background`): their end says only that they started, so recording one would
    ///     give it the wrong exit and duration.
    fn reduce(wire: WireHookEvent, harness: AnyHarness) -> Option<Self> {
        if wire.hook_event_name == HookEventName::UserPromptSubmit {
            // Subagents and turns that the harness starts itself get no context.
            if wire.agent_id.is_some() || wire.input_kind.as_deref() == Some("context") {
                return None;
            }
            let session_id = wire.session_id.filter(|id| !id.is_empty())?;
            return Some(HookEvent::PromptSubmitted { session_id });
        }
        if wire.hook_event_name == HookEventName::SessionStart {
            return Some(HookEvent::SessionStart {
                session_id: wire.session_id.filter(|id| !id.is_empty())?,
                cwd: wire.cwd?,
            });
        }
        if !matches!(wire.tool_name, Some(WireToolName::Bash)) {
            return None;
        }

        let (command, intent) = match wire.tool_input {
            Some(input) if input.is_background() => return None,
            Some(input) => (input.command, input.description),
            None => (None, None),
        };
        // Present but empty is as good as missing: a start could never be
        // matched to its end.
        let tool_use_id = match wire.tool_use_id.filter(|id| !id.is_empty()) {
            Some(id) => id,
            None => correlation_key(wire.session_id.as_deref()?, command.as_deref()?),
        };

        match wire.hook_event_name {
            HookEventName::PreToolUse => {
                // A missing or empty command has nothing to record.
                let command = command.filter(|command| !command.is_empty())?;

                Some(HookEvent::Start {
                    command,
                    intent,
                    tool_use_id,
                    cwd: None,
                    at: None,
                })
            }
            HookEventName::PostToolUse => {
                // Only Kiro's bare response ends in the exit code. Codex's is the output alone,
                // with the exit in its transcript, so a line the command printed is never read
                // as one.
                let exit = wire.tool_response.and_then(|response| match harness {
                    AnyHarness::Kiro(_) => response.kiro_exit_code(),
                    _ => response.exit_code(),
                });
                Some(HookEvent::End {
                    tool_use_id,
                    exit: exit.or_else(|| wire.tool_result.and_then(|result| result.exit_code())),
                    transcript: wire.transcript_path,
                    duration: None,
                })
            }
            // Failed: with the exit code its error starts with (`Exit code 2`), else 1.
            HookEventName::PostToolUseFailure => Some(HookEvent::End {
                tool_use_id,
                exit: Some(wire.error.as_deref().and_then(failure_exit_code).unwrap_or(1)),
                transcript: wire.transcript_path,
                duration: None,
            }),
            // A session's start and a prompt returned above.
            HookEventName::SessionStart
            | HookEventName::UserPromptSubmit
            | HookEventName::Other => None,
        }
    }
}

impl HookEvent {
    /// [`Self::reduce`] for Hermes's events. We **don't** care about tools other than
    /// `terminal`, nor about a command started in the background (`background`), whose end comes
    /// when it starts.
    fn reduce_hermes(wire: WireHermesEvent) -> Option<Self> {
        if wire.hook_event_name == HermesEventName::PreLlmCall {
            let session_id = wire.session_id.filter(|id| !id.is_empty())?;
            return Some(HookEvent::PromptSubmitted { session_id });
        }
        if !matches!(wire.tool_name, HermesToolName::Terminal) {
            return None;
        }
        let (at, duration) = (wire.called_at(), wire.duration_nanos());
        let args = wire.args?;
        if args.is_background() {
            return None;
        }
        let call_id = wire.tool_call_id.filter(|id| !id.is_empty())?;
        let tool_use_id = match wire.session_id.as_deref().filter(|id| !id.is_empty()) {
            Some(session_id) => correlation_key(session_id, &call_id),
            None => call_id,
        };

        match wire.hook_event_name {
            HermesEventName::PreToolCall => Some(HookEvent::Start {
                command: args.command.filter(|command| !command.is_empty())?,
                intent: None,
                tool_use_id,
                cwd: wire.cwd,
                at,
            }),
            HermesEventName::PostToolCall => {
                let exit = match HermesTerminalOutcome::of(wire.result.as_deref()) {
                    HermesTerminalOutcome::Exited(exit) => exit,
                    HermesTerminalOutcome::Running => {
                        return Some(HookEvent::Cancel { tool_use_id });
                    }
                    // as Kiro reports a call that never ran
                    HermesTerminalOutcome::NeverRan => -1,
                };
                Some(HookEvent::End {
                    tool_use_id,
                    exit: Some(exit),
                    transcript: None,
                    duration,
                })
            }
            HermesEventName::PreLlmCall | HermesEventName::Other => None,
        }
    }
}

/// What stands in for a `tool_use_id` an agent (Copilot, Kiro) doesn't send: the session and
/// the command, which both the start and the end of a call carry. Two identical commands running
/// at once in one session share a key, and the second to end closes the first's entry. Hermes's
/// call ids go through it too, with the session, since they can repeat across sessions.
fn correlation_key(session_id: &str, command: &str) -> String {
    format!("{session_id}-{:016x}", xxhash_rust::xxh3::xxh3_64(command.as_bytes()))
}

/// The exit code a Claude Code failure's `error` starts with (`Exit code <n>`), if it does.
fn failure_exit_code(error: &str) -> Option<i64> {
    error.lines().next()?.strip_prefix("Exit code ")?.trim().parse().ok()
}

impl HookEvent {
    /// Parse a raw hook payload (the JSON `harness` writes to stdin) into a [`HookEvent`], or
    /// `None` when there is nothing to record. `harness` selects the Hermes wire schema and
    /// decides what a bare `tool_response` says (see [`Self::reduce`]).
    ///
    /// Well-formed JSON that doesn't fit the hook-event schema yields `Ok(None)`.
    ///
    /// Only *malformed* JSON (a syntax error or truncated input) is surfaced as a
    /// [`ParseError`]: an agent could never send that legitimately, so it signals
    /// a real fault worth seeing.
    pub fn from_json_str(input: &str, harness: AnyHarness) -> Result<Option<Self>, ParseError> {
        let parsed = match harness {
            AnyHarness::Hermes(_) => {
                serde_json::from_str::<WireHermesEvent>(input).map(Self::reduce_hermes)
            }
            _ => {
                serde_json::from_str::<WireHookEvent>(input).map(|wire| Self::reduce(wire, harness))
            }
        };
        match parsed {
            Ok(event) => Ok(event),
            Err(err) if err.classify() == Category::Data => Ok(None),
            Err(err) => Err(ParseError::MalformedJson {
                line: err.line(),
                column: err.column(),
                source: err,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use atuin_common::harnesstools::ccode::Ccode;
    use atuin_common::harnesstools::codex::Codex;
    use atuin_common::harnesstools::hermes::Hermes;
    use atuin_common::harnesstools::kiro::Kiro;
    use atuin_common::harnesstools::pi::Pi;
    use atuin_common::harnesstools::vibe::Vibe;
    use proptest::prelude::*;
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    const CLAUDE: AnyHarness = AnyHarness::ClaudeCode(Ccode);
    const CODEX: AnyHarness = AnyHarness::Codex(Codex);
    const HERMES: AnyHarness = AnyHarness::Hermes(Hermes);
    const KIRO: AnyHarness = AnyHarness::Kiro(Kiro);
    const PI: AnyHarness = AnyHarness::Pi(Pi::PI);
    const VIBE: AnyHarness = AnyHarness::Vibe(Vibe);

    fn non_nul(s: &str) -> NonNulStr {
        NonNulStr::new(s.to_owned()).unwrap()
    }

    /// The key the Copilot cases below correlate by.
    fn copilot_key(command: &str) -> String {
        correlation_key("25e51fe0-710a-4dfe-973e-caf8e2629ad7", command)
    }

    /// The key the Kiro cases below correlate by.
    fn kiro_key(command: &str) -> String {
        correlation_key("sess_0550199b-937b-4dd4-94e0-6901bd990fb0", command)
    }

    #[rstest]
    fn the_correlation_key_is_the_session_and_the_commands_hash() {
        let key = copilot_key("echo probe-hello; false");
        assert!(key.starts_with("25e51fe0-710a-4dfe-973e-caf8e2629ad7-"), "{key}");
        assert_eq!(key.len(), 36 + 1 + 16, "{key}");
        assert_ne!(copilot_key("a"), copilot_key("b"));
        assert_ne!(correlation_key("s", "a"), correlation_key("t", "a"));
    }

    #[rstest]
    #[case::pre_tool_use_with_intent(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "echo hello", "description": "Test greeting"},
            "tool_use_id": "toolu_abc123",
            "session_id": "sess1",
            "cwd": "/tmp"
        }),
        Some(HookEvent::Start {
            command: non_nul("echo hello"),
            intent: Some("Test greeting".into()),
            tool_use_id: "toolu_abc123".into(),
            cwd: None,
            at: None,
        })
    )]
    #[case::pre_tool_use_without_description(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "ls"},
            "tool_use_id": "toolu_abc123"
        }),
        Some(HookEvent::Start { command: non_nul("ls"), intent: None, tool_use_id: "toolu_abc123".into(), cwd: None, at: None })
    )]
    #[case::post_tool_use_uses_exit_code(
        json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "echo hello"},
            "tool_response": {"exitCode": 3, "stdout": "hello\n"},
            "tool_use_id": "toolu_abc123"
        }),
        Some(HookEvent::End { tool_use_id: "toolu_abc123".into(), exit: Some(3), transcript: None, duration: None })
    )]
    // Windows Claude Code runs shell commands through its `PowerShell` tool.
    #[case::claude_code_powershell_pre_tool_use(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "PowerShell",
            "tool_input": {"command": "Get-ChildItem"},
            "tool_use_id": "toolu_ps1"
        }),
        Some(HookEvent::Start {
            command: non_nul("Get-ChildItem"),
            intent: None,
            tool_use_id: "toolu_ps1".to_owned(),
            cwd: None,
            at: None,
        })
    )]
    #[case::claude_code_powershell_post_tool_use(
        json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "PowerShell",
            "tool_input": {"command": "Get-ChildItem"},
            "tool_response": {"exitCode": 0},
            "tool_use_id": "toolu_ps1"
        }),
        Some(HookEvent::End {
            tool_use_id: "toolu_ps1".to_owned(),
            exit: Some(0),
            transcript: None,
            duration: None,
        })
    )]
    #[case::post_tool_use_without_exit_code_says_none(
        json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_response": {},
            "tool_use_id": "toolu_abc123"
        }),
        Some(HookEvent::End { tool_use_id: "toolu_abc123".into(), exit: None, transcript: None, duration: None })
    )]
    // Nor does a null exitCode.
    #[case::null_exit_code_says_none(
        json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_response": {"exitCode": null},
            "tool_use_id": "toolu_abc123"
        }),
        Some(HookEvent::End { tool_use_id: "toolu_abc123".into(), exit: None, transcript: None, duration: None })
    )]
    // PostToolUseFailure without an exit code in its error is exit 1, whatever tool_response says.
    #[case::failure_forces_exit_one_ignoring_response(
        json!({
            "hook_event_name": "PostToolUseFailure",
            "tool_name": "Bash",
            "tool_input": {"command": "false"},
            "tool_response": {"exitCode": 0},
            "tool_use_id": "toolu_abc123"
        }),
        Some(HookEvent::End { tool_use_id: "toolu_abc123".into(), exit: Some(1), transcript: None, duration: None })
    )]
    // Claude Code's failure says a shell command's exit code first in its error (Claude Code
    // 2.1.291, `PostToolUseFailure`'s `error`).
    #[case::failure_with_its_exit_code(
        json!({
            "hook_event_name": "PostToolUseFailure",
            "tool_name": "Bash",
            "tool_input": {"command": "ls /nope"},
            "tool_use_id": "toolu_abc123",
            "error": "Exit code 2\nls: cannot access '/nope': No such file or directory",
            "is_interrupt": false
        }),
        Some(HookEvent::End { tool_use_id: "toolu_abc123".into(), exit: Some(2), transcript: None, duration: None })
    )]
    // Codex 0.160 says only the output, and where its transcript is (a real payload's fields).
    #[case::codex_post_tool_use(
        json!({
            "session_id": "01a11e4d-75d7-70f2-8c71-7f1cc87cbe85",
            "turn_id": "01a11e4d-761f-7073-955e-e96a0a319fc3",
            "transcript_path": "/w/.codex/sessions/2026/10/09/rollout-x.jsonl",
            "cwd": "/w",
            "hook_event_name": "PostToolUse",
            "model": "gpt-6-luna",
            "permission_mode": "bypassPermissions",
            "tool_name": "Bash",
            "tool_input": {"command": "ls /nonexistent_juliettea"},
            "tool_response": "ls: cannot access '/nonexistent_juliettea': No such file or directory\n",
            "tool_use_id": "exec-55bd0a92-7032-4356-b380-ac1cc1ea66f4"
        }),
        Some(HookEvent::End {
            tool_use_id: "exec-55bd0a92-7032-4356-b380-ac1cc1ea66f4".into(),
            exit: None,
            transcript: Some("/w/.codex/sessions/2026/10/09/rollout-x.jsonl".into()),
            duration: None,
        })
    )]
    // Grok Build names its shell tool `run_terminal_command` and reports `exit_code` in snake_case.
    #[case::grok_pre_tool_use(
        json!({
            "hookEventName": "pre_tool_use",
            "hook_event_name": "PreToolUse",
            "toolName": "run_terminal_command",
            "tool_name": "run_terminal_command",
            "toolInput": {"command": "cargo test", "description": "Run workspace tests"},
            "tool_input": {"command": "cargo test", "description": "Run workspace tests"},
            "toolUseId": "call_ok_1",
            "tool_use_id": "call_ok_1",
            "session_id": "01a18221-a7b8-75e0-b6ef-b2a5cc95d2c9",
            "cwd": "/w"
        }),
        Some(HookEvent::Start {
            command: non_nul("cargo test"),
            intent: Some("Run workspace tests".into()),
            tool_use_id: "call_ok_1".into(),
            cwd: None,
            at: None,
        })
    )]
    #[case::grok_post_tool_use_nonzero_exit(
        json!({
            "hookEventName": "post_tool_use",
            "hook_event_name": "PostToolUse",
            "toolName": "run_terminal_command",
            "tool_name": "run_terminal_command",
            "tool_response": {"type": "Bash", "exit_code": 7, "output_for_prompt": "exit: 7\n"},
            "tool_use_id": "call_fail_2",
            "transcript_path": "/w/.grok/sessions/%2Fw/01a18221/updates.jsonl"
        }),
        Some(HookEvent::End {
            tool_use_id: "call_fail_2".into(),
            exit: Some(7),
            transcript: Some("/w/.grok/sessions/%2Fw/01a18221/updates.jsonl".into()),
            duration: None,
        })
    )]
    // Non-Bash tools are never recorded.
    #[case::non_bash_tool_skipped(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Write",
            "tool_input": {"file_path": "/tmp/test.txt", "content": "hello"},
            "tool_use_id": "toolu_abc123"
        }),
        None
    )]
    // A missing tool_use_id can't be correlated start↔end without a session → skip.
    #[case::missing_tool_use_id_skipped(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "echo hi"}
        }),
        None
    )]
    // Copilot CLI 1.0.104 sends no tool_use_id: the session and the command correlate the
    // start with the end, which carries the command again and the exit code in the output.
    #[case::copilot_pre_tool_use(
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": "25e51fe0-710a-4dfe-973e-caf8e2629ad7",
            "timestamp": "2026-10-27T18:25:31.292Z",
            "cwd": "/tmp/copilot-play",
            "tool_name": "Bash",
            "tool_input": {"command": "echo probe-hello; false", "description": "Run probe echo command"}
        }),
        Some(HookEvent::Start {
            command: non_nul("echo probe-hello; false"),
            intent: Some("Run probe echo command".into()),
            tool_use_id: copilot_key("echo probe-hello; false"),
            cwd: None,
            at: None,
        })
    )]
    #[case::copilot_post_tool_use(
        json!({
            "hook_event_name": "PostToolUse",
            "session_id": "25e51fe0-710a-4dfe-973e-caf8e2629ad7",
            "timestamp": "2026-10-27T18:25:31.430Z",
            "cwd": "/tmp/copilot-play",
            "tool_name": "Bash",
            "tool_input": {"command": "echo probe-hello; false", "description": "Run probe echo command"},
            "tool_result": {"result_type": "success", "text_result_for_llm": "probe-hello\n<shellId: 0 completed with exit code 1>"}
        }),
        Some(HookEvent::End { tool_use_id: copilot_key("echo probe-hello; false"), exit: Some(1), transcript: None, duration: None })
    )]
    // A command Copilot started in the background (`mode: async`) is never recorded: its end
    // comes when it starts. A real payload, Copilot CLI 1.0.104.
    #[case::copilot_background_start_skipped(
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": "25e51fe0-710a-4dfe-973e-caf8e2629ad7",
            "tool_name": "Bash",
            "tool_input": {"command": "sleep 30; echo late", "description": "Background sleep then echo", "mode": "async"}
        }),
        None
    )]
    #[case::copilot_background_end_skipped(
        json!({
            "hook_event_name": "PostToolUse",
            "session_id": "25e51fe0-710a-4dfe-973e-caf8e2629ad7",
            "tool_name": "Bash",
            "tool_input": {"command": "sleep 30; echo late", "description": "Background sleep then echo", "mode": "async"},
            "tool_result": {"result_type": "success", "text_result_for_llm": "<command started in background with shellId: 1>"}
        }),
        None
    )]
    // A failing command is a `PostToolUse` too, its exit code in the trailer alone.
    #[case::copilot_failed_command(
        json!({
            "hook_event_name": "PostToolUse",
            "session_id": "25e51fe0-710a-4dfe-973e-caf8e2629ad7",
            "tool_name": "Bash",
            "tool_input": {"command": "exit 3", "description": "Run exit 3"},
            "tool_result": {"result_type": "success", "text_result_for_llm": "\n<shellId: 0 completed with exit code 3>"}
        }),
        Some(HookEvent::End { tool_use_id: copilot_key("exit 3"), exit: Some(3), transcript: None, duration: None })
    )]
    // An empty tool_use_id is treated the same as missing.
    #[case::empty_tool_use_id_skipped(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "echo hi"},
            "tool_use_id": ""
        }),
        None
    )]
    // An empty command has nothing to record.
    #[case::empty_command_skipped(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": ""},
            "tool_use_id": "toolu_abc123"
        }),
        None
    )]
    // A command carrying a NUL fails to deserialize, so the whole event is
    // dropped rather than recording a mangled command (issue #3589).
    #[case::command_with_nul_rejected(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "echo hi\0rm -rf /"},
            "tool_use_id": "toolu_abc123"
        }),
        None
    )]
    // A command that is nothing but a NUL prefix is likewise rejected.
    #[case::command_only_nul_rejected(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "\0rm -rf /"},
            "tool_use_id": "toolu_abc123"
        }),
        None
    )]
    // No tool_input at all → empty command → skip.
    #[case::missing_tool_input_skipped(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_use_id": "toolu_abc123"
        }),
        None
    )]
    // A null tool_input decodes to None → skip.
    #[case::null_tool_input_skipped(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": null,
            "tool_use_id": "toolu_abc123"
        }),
        None
    )]
    // An event name we don't model is ignored.
    #[case::unknown_event_skipped(
        json!({
            "hook_event_name": "SomeFutureEvent",
            "tool_name": "Bash",
            "tool_input": {"command": "ls"},
            "tool_use_id": "toolu_abc123"
        }),
        None
    )]
    // A session's start, as Claude Code sends it for each `source` (`startup`, `resume`,
    // `clear`, `compact`).
    #[case::session_start(
        json!({
            "session_id": "5f3c1d2e-8a4b-4c6d-9e7f-0a1b2c3d4e5f",
            "transcript_path": "/home/ellie/.claude/projects/-repo/5f3c1d2e-8a4b-4c6d-9e7f-0a1b2c3d4e5f.jsonl",
            "cwd": "/repo",
            "hook_event_name": "SessionStart",
            "source": "startup"
        }),
        Some(HookEvent::SessionStart {
            session_id: "5f3c1d2e-8a4b-4c6d-9e7f-0a1b2c3d4e5f".to_owned(),
            cwd: PathBuf::from("/repo"),
        })
    )]
    // A start with nowhere to say has nothing to tell the daemon.
    #[case::session_start_without_cwd_skipped(
        json!({"session_id": "5f3c1d2e", "hook_event_name": "SessionStart", "source": "startup"}),
        None
    )]
    #[case::session_start_without_session_skipped(
        json!({"session_id": "", "hook_event_name": "SessionStart", "cwd": "/repo"}),
        None
    )]
    // A missing event name is ignored.
    #[case::missing_event_skipped(
        json!({
            "tool_name": "Bash",
            "tool_input": {"command": "ls"},
            "tool_use_id": "toolu_abc123"
        }),
        None
    )]
    /// The harness only decides what a bare `tool_response` says, which none of these have.
    fn parses_agent_event(#[case] input: serde_json::Value, #[case] expected: Option<HookEvent>) {
        assert_eq!(HookEvent::from_json_str(&input.to_string(), CLAUDE).unwrap(), expected);
    }

    #[rstest]
    // Kiro CLI 2.36.0 sends Claude Code's event with no tool_use_id, its shell tool named
    // `execute_bash`, and a bare-string response ending in the exit code (real payloads).
    #[case::kiro_pre_tool_use(
        json!({
            "session_id": "sess_0550199b-937b-4dd4-94e0-6901bd990fb0",
            "hook_event_name": "PreToolUse",
            "cwd": "/tmp/kiro-play",
            "tool_name": "execute_bash",
            "tool_input": {"command": "date +%s%N", "description": "Get current Unix time in nanoseconds", "cwd": null, "run_in_background": false, "timeout": null}
        }),
        Some(HookEvent::Start {
            command: non_nul("date +%s%N"),
            intent: Some("Get current Unix time in nanoseconds".into()),
            tool_use_id: kiro_key("date +%s%N"),
            cwd: None,
            at: None,
        })
    )]
    #[case::kiro_post_tool_use(
        json!({
            "session_id": "sess_0550199b-937b-4dd4-94e0-6901bd990fb0",
            "hook_event_name": "PostToolUse",
            "cwd": "/tmp/kiro-play",
            "tool_name": "execute_bash",
            "tool_input": {"command": "date +%s%N", "description": "Get current Unix time in nanoseconds", "cwd": null, "run_in_background": false, "timeout": null},
            "tool_response": "Output:\n1793383081798933000\n\n\nExit Code: 0"
        }),
        Some(HookEvent::End { tool_use_id: kiro_key("date +%s%N"), exit: Some(0), transcript: None, duration: None })
    )]
    // A failing command is a `PostToolUse` too, its exit code at the end of the response (the
    // response is as Kiro's transcript records it).
    #[case::kiro_failed_command(
        json!({
            "session_id": "sess_0550199b-937b-4dd4-94e0-6901bd990fb0",
            "hook_event_name": "PostToolUse",
            "cwd": "/tmp/kiro-play",
            "tool_name": "execute_bash",
            "tool_input": {"command": "python3 -m unittest -v 2>&1", "description": "Run the project unit tests verbosely", "cwd": null, "run_in_background": false, "timeout": null},
            "tool_response": "Output:\ntest_mean (test_calc.CalcTest.test_mean) ... FAIL\n\nFAILED (failures=1)\n\n\nExit Code: 1"
        }),
        Some(HookEvent::End { tool_use_id: kiro_key("python3 -m unittest -v 2>&1"), exit: Some(1), transcript: None, duration: None })
    )]
    // A call that never ran (denied, or its permission request failed) reports `Exit Code: -1`,
    // which closes the entry its start opened.
    #[case::kiro_command_that_never_ran(
        json!({
            "session_id": "sess_0550199b-937b-4dd4-94e0-6901bd990fb0",
            "hook_event_name": "PostToolUse",
            "cwd": "/tmp/kiro-play",
            "tool_name": "execute_bash",
            "tool_input": {"command": "echo probe-hello", "cwd": null, "run_in_background": false, "timeout": null},
            "tool_response": "Output:\nThe permission request failed before it was answered, so this call did not run; the user did not reject it.\n\nExit Code: -1"
        }),
        Some(HookEvent::End { tool_use_id: kiro_key("echo probe-hello"), exit: Some(-1), transcript: None, duration: None })
    )]
    // A command Kiro runs in the background is never recorded: its end comes when it starts.
    #[case::kiro_background_start_skipped(
        json!({
            "session_id": "sess_0550199b-937b-4dd4-94e0-6901bd990fb0",
            "hook_event_name": "PreToolUse",
            "cwd": "/tmp/kiro-play",
            "tool_name": "execute_bash",
            "tool_input": {"command": "sleep 30; echo late", "description": "Sleep then echo", "cwd": null, "run_in_background": true, "timeout": null}
        }),
        None
    )]
    #[case::kiro_background_end_skipped(
        json!({
            "session_id": "sess_0550199b-937b-4dd4-94e0-6901bd990fb0",
            "hook_event_name": "PostToolUse",
            "cwd": "/tmp/kiro-play",
            "tool_name": "execute_bash",
            "tool_input": {"command": "sleep 30; echo late", "description": "Sleep then echo", "cwd": null, "run_in_background": true, "timeout": null},
            "tool_response": "Output:\nStarted in background\n\n\nExit Code: 0"
        }),
        None
    )]
    // Windows's shell tool is the same tool.
    #[case::kiro_pwsh_pre_tool_use(
        json!({
            "session_id": "sess_0550199b-937b-4dd4-94e0-6901bd990fb0",
            "hook_event_name": "PreToolUse",
            "cwd": "C:\\kiro-play",
            "tool_name": "execute_pwsh",
            "tool_input": {"command": "Get-Date", "run_in_background": false}
        }),
        Some(HookEvent::Start {
            command: non_nul("Get-Date"),
            intent: None,
            tool_use_id: kiro_key("Get-Date"),
            cwd: None,
            at: None,
        })
    )]
    // Kiro's other tools, and its session events, aren't recorded. The session events are real
    // payloads: they carry no tool at all.
    #[case::kiro_file_tool_skipped(
        json!({
            "session_id": "sess_0550199b-937b-4dd4-94e0-6901bd990fb0",
            "hook_event_name": "PreToolUse",
            "cwd": "/tmp/kiro-play",
            "tool_name": "read_file",
            "tool_input": {"path": "README.md"}
        }),
        None
    )]
    #[case::kiro_session_start(
        json!({
            "session_id": "sess_0550199b-937b-4dd4-94e0-6901bd990fb0",
            "hook_event_name": "SessionStart",
            "cwd": "/tmp/kiro-play"
        }),
        Some(HookEvent::SessionStart {
            session_id: "sess_0550199b-937b-4dd4-94e0-6901bd990fb0".to_owned(),
            cwd: PathBuf::from("/tmp/kiro-play"),
        })
    )]
    #[case::kiro_user_prompt_submit(
        json!({
            "session_id": "sess_0550199b-937b-4dd4-94e0-6901bd990fb0",
            "hook_event_name": "UserPromptSubmit",
            "cwd": "/tmp/kiro-play",
            "prompt": "I need the current unix time in nanoseconds from this machine: run the shell command 'date +%s%N' with your shell tool and report the exact number it prints."
        }),
        Some(HookEvent::PromptSubmitted {
            session_id: "sess_0550199b-937b-4dd4-94e0-6901bd990fb0".to_owned(),
        })
    )]
    #[case::kiro_stop_skipped(
        json!({
            "session_id": "sess_0550199b-937b-4dd4-94e0-6901bd990fb0",
            "hook_event_name": "Stop",
            "cwd": "/tmp/kiro-play"
        }),
        None
    )]
    fn parses_kiro_event(#[case] input: serde_json::Value, #[case] expected: Option<HookEvent>) {
        assert_eq!(HookEvent::from_json_str(&input.to_string(), KIRO).unwrap(), expected);
    }

    fn prompt_in(session_id: &str) -> HookEvent {
        HookEvent::PromptSubmitted {
            session_id: session_id.to_owned(),
        }
    }

    #[rstest]
    #[case::vibe_pre_agent(
        VIBE,
        json!({"hook_event_name": "pre_agent", "session_id": "s", "input_kind": "user", "prompt": "hi"}),
        Some(prompt_in("s"))
    )]
    #[case::vibe_context_turn(
        VIBE,
        json!({"hook_event_name": "pre_agent", "session_id": "s", "input_kind": "context", "prompt": "hi"}),
        None
    )]
    #[case::codex_prompt(
        CODEX,
        json!({"hook_event_name": "UserPromptSubmit", "session_id": "s", "prompt": "hi"}),
        Some(prompt_in("s"))
    )]
    #[case::codex_subagent(
        CODEX,
        json!({"hook_event_name": "UserPromptSubmit", "session_id": "s", "agent_id": "a1"}),
        None
    )]
    #[case::hermes_pre_llm_call(
        HERMES,
        json!({"hook_event_name": "pre_llm_call", "session_id": "s"}),
        Some(prompt_in("s"))
    )]
    #[case::hermes_pre_llm_call_without_session(
        HERMES,
        json!({"hook_event_name": "pre_llm_call", "session_id": ""}),
        None
    )]
    #[case::plugin_prompt(
        PI,
        json!({"hook_event_name": "UserPromptSubmit", "session_id": "s", "cwd": "/w"}),
        Some(prompt_in("s"))
    )]
    fn parses_prompt_event(
        #[case] harness: AnyHarness,
        #[case] input: serde_json::Value,
        #[case] expected: Option<HookEvent>,
    ) {
        assert_eq!(HookEvent::from_json_str(&input.to_string(), harness).unwrap(), expected);
    }

    /// The session the Hermes cases below ran in, a gateway-made id (Hermes v0.23.0).
    const HERMES_SESSION: &str =
        "local-524543fc0c9eeda01f40f2cd88fefc201a75a0fd59817a174c4f18e0ebb80136";

    /// When the plugin says Hermes called each hook below, and how long Hermes says the call took
    /// (its `duration_ms`, 557).
    const HERMES_CALLED_AT: f64 = 1_794_263_000.5;
    const HERMES_DURATION: u64 = 557_000_000;

    fn hermes_at() -> Option<Timestamp> {
        Timestamp::from_nanosecond(1_794_263_000_500_000_000).ok()
    }

    /// The key a Hermes call in [`HERMES_SESSION`] correlates by.
    fn hermes_key(call_id: &str) -> String {
        correlation_key(HERMES_SESSION, call_id)
    }

    /// A Hermes event as atuin's plugin sends it: Hermes's keyword arguments (real ones, from
    /// a probe of v0.23.0) and the plugin's `hook_event_name` and `cwd`. `post` adds a post's
    /// own; `args` and `result` replace the probe's.
    fn hermes_event(
        name: &str,
        args: serde_json::Value,
        result: Option<serde_json::Value>,
    ) -> serde_json::Value {
        let mut event = json!({
            "hook_event_name": name,
            "tool_name": "terminal",
            "task_id": HERMES_SESSION,
            "session_id": HERMES_SESSION,
            "tool_call_id": "call-50b5552b-7f41-4258-8684-95d89f27b5cb",
            "turn_id": format!("{HERMES_SESSION}:{HERMES_SESSION}:a8ff0610"),
            "api_request_id": format!("{HERMES_SESSION}:{HERMES_SESSION}:a8ff0610:api:1"),
            "middleware_trace": [],
            "conversation_id": HERMES_SESSION,
            "telemetry_schema_version": "hermes.observer.v1",
            "cwd": "/w/sub",
            "called_at": HERMES_CALLED_AT,
        });
        event["args"] = args;
        if let Some(result) = result {
            let post = event.as_object_mut().unwrap();
            post.insert("result".into(), json!(result.to_string()));
            post.insert("duration_ms".into(), json!(557));
            post.insert("status".into(), json!("error"));
            post.insert("error_type".into(), json!("tool_error"));
            post.insert("error_message".into(), json!("exit 1"));
        }
        event
    }

    fn hermes_end(exit: i64) -> HookEvent {
        HookEvent::End {
            tool_use_id: hermes_key("call-50b5552b-7f41-4258-8684-95d89f27b5cb"),
            exit: Some(exit),
            transcript: None,
            duration: Some(HERMES_DURATION),
        }
    }

    #[rstest]
    #[case::pre_tool_call(
        hermes_event("pre_tool_call", json!({"command": "ls /nonexistent-atuin-probe-dir"}), None),
        Some(HookEvent::Start {
            command: non_nul("ls /nonexistent-atuin-probe-dir"),
            intent: None,
            tool_use_id: hermes_key("call-50b5552b-7f41-4258-8684-95d89f27b5cb"),
            cwd: Some("/w/sub".into()),
            at: hermes_at(),
        })
    )]
    #[case::post_tool_call_failed(
        hermes_event(
            "post_tool_call",
            json!({"command": "ls /nonexistent-atuin-probe-dir"}),
            Some(json!({"output": "ls: /nonexistent-atuin-probe-dir: No such file or directory", "exit_code": 1, "error": null})),
        ),
        Some(hermes_end(1))
    )]
    // A `cd` says where it went, which the next call's start carries as its cwd.
    #[case::post_tool_call_with_cd(
        hermes_event(
            "post_tool_call",
            json!({"command": "cd sub && pwd"}),
            Some(json!({"output": "/w/sub", "exit_code": 0, "error": null, "cwd": "/w/sub"})),
        ),
        Some(hermes_end(0))
    )]
    // Refused, or waiting for the user's approval: the command never ran.
    #[case::blocked(
        hermes_event(
            "post_tool_call",
            json!({"command": "rm -rf /"}),
            Some(json!({"output": "", "exit_code": -1, "error": "Command denied: recursive delete. Use the approval prompt to allow it, or rephrase the command.", "status": "blocked"})),
        ),
        Some(hermes_end(-1))
    )]
    #[case::pending_approval(
        hermes_event(
            "post_tool_call",
            json!({"command": "rm -rf build"}),
            Some(json!({"output": "", "exit_code": -1, "error": "", "status": "pending_approval", "approval_pending": true, "command": "rm -rf build"})),
        ),
        Some(hermes_end(-1))
    )]
    #[case::rejected_arguments(
        hermes_event("post_tool_call", json!({"command": "ls", "workdir": "/etc/../"}), Some(json!({"error": "Blocked dangerous workdir"}))),
        Some(hermes_end(-1))
    )]
    // Moved to the background after it overran: it runs on, and its exit will never be known.
    #[case::yielded_to_background(
        hermes_event(
            "post_tool_call",
            json!({"command": "npm test"}),
            Some(json!({"output": "", "exit_code": null, "error": null, "status": "yielded_to_background", "session_id": "proc_1", "pid": 42, "notify_on_complete": true})),
        ),
        Some(HookEvent::Cancel { tool_use_id: hermes_key("call-50b5552b-7f41-4258-8684-95d89f27b5cb") })
    )]
    // Started in the background: never recorded, as its end comes when it starts.
    #[case::background_start(
        hermes_event("pre_tool_call", json!({"command": "npm run dev", "background": true}), None),
        None
    )]
    #[case::background_end(
        hermes_event(
            "post_tool_call",
            json!({"command": "npm run dev", "background": true}),
            Some(json!({"output": "Background process started", "session_id": "proc_1", "pid": 42, "exit_code": 0, "error": null})),
        ),
        None
    )]
    #[case::background_as_a_string(
        hermes_event("pre_tool_call", json!({"command": "npm run dev", "background": "true"}), None),
        None
    )]
    #[case::not_background(
        hermes_event("pre_tool_call", json!({"command": "make", "background": false, "timeout": 30}), None),
        Some(HookEvent::Start {
            command: non_nul("make"),
            intent: None,
            tool_use_id: hermes_key("call-50b5552b-7f41-4258-8684-95d89f27b5cb"),
            cwd: Some("/w/sub".into()),
            at: hermes_at(),
        })
    )]
    // A subagent's command is its own session's, with its own call id.
    #[case::subagent(
        json!({
            "hook_event_name": "pre_tool_call",
            "tool_name": "terminal",
            "args": {"command": "echo from-subagent && pwd"},
            "task_id": "sa-0-c2a1c766",
            "session_id": "20261109_094652_9ca0a5",
            "tool_call_id": "call-f298c755-1b3b-41c6-96a5-1a17eda07912",
            "turn_id": "20261109_094652_9ca0a5:sa-0-c2a1c766:f03cbf05",
            "conversation_id": "local-56e64527431b680fad9f17881150e9234ddbca30777b3d57949bd767d30315e1",
            "telemetry_schema_version": "hermes.observer.v1",
            "cwd": "/w"
        }),
        Some(HookEvent::Start {
            command: non_nul("echo from-subagent && pwd"),
            intent: None,
            tool_use_id: correlation_key("20261109_094652_9ca0a5", "call-f298c755-1b3b-41c6-96a5-1a17eda07912"),
            cwd: Some("/w".into()),
            at: None,
        })
    )]
    #[case::other_tool(
        json!({
            "hook_event_name": "pre_tool_call",
            "tool_name": "delegate_task",
            "args": {"tasks": [{"goal": "Use the terminal tool to run: echo from-subagent && pwd ."}]},
            "session_id": "local-56e64527431b680fad9f17881150e9234ddbca30777b3d57949bd767d30315e1",
            "tool_call_id": "call-dc936657-5714-4b81-a991-d6e9e76b3525",
            "cwd": "/w"
        }),
        None
    )]
    #[case::other_event(
        json!({
            "hook_event_name": "transform_terminal_output",
            "tool_name": "terminal",
            "args": {"command": "ls"},
            "session_id": HERMES_SESSION,
            "tool_call_id": "call-1"
        }),
        None
    )]
    #[case::no_call_id(
        json!({"hook_event_name": "pre_tool_call", "tool_name": "terminal", "args": {"command": "ls"}, "session_id": HERMES_SESSION}),
        None
    )]
    // Without a session, the call id alone.
    #[case::no_session(
        json!({"hook_event_name": "pre_tool_call", "tool_name": "terminal", "args": {"command": "ls"}, "tool_call_id": "call-1"}),
        Some(HookEvent::Start { command: non_nul("ls"), intent: None, tool_use_id: "call-1".into(), cwd: None, at: None })
    )]
    #[case::empty_command(hermes_event("pre_tool_call", json!({"command": ""}), None), None)]
    // Claude Code's shape is not Hermes's.
    #[case::claude_shape(
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "ls"},
            "tool_use_id": "toolu_abc123"
        }),
        None
    )]
    fn parses_hermes_event(#[case] input: serde_json::Value, #[case] expected: Option<HookEvent>) {
        assert_eq!(HookEvent::from_json_str(&input.to_string(), HERMES).unwrap(), expected);
    }

    /// Codex serializes `tool_response` as a bare string, unlike the object
    /// Claude Code sends. Dropping the completion leaves the history entry
    /// opened by the matching `PreToolUse` unfinished, so nothing is recorded
    /// when the daemon owns the store (issue #4169).
    ///
    /// Its exit code is in its transcript, never in that string: a command that prints
    /// `Exit Code: 7` itself is not read as exit 7. Only Kiro's bare response ends that way.
    #[rstest]
    #[case::codex_string_tool_response(
        CODEX,
        r#"{"hook_event_name":"PostToolUse","tool_name":"Bash","tool_use_id":"example-call","session_id":"example-session","cwd":"/tmp","tool_input":{"command":"printf probe"},"tool_response":"probe"}"#,
        Some(HookEvent::End { tool_use_id: "example-call".into(), exit: None, transcript: None, duration: None })
    )]
    #[case::codex_output_that_prints_an_exit_code(
        CODEX,
        r#"{"hook_event_name":"PostToolUse","tool_name":"Bash","tool_use_id":"example-call","session_id":"example-session","cwd":"/tmp","tool_input":{"command":"echo 'Exit Code: 7'"},"tool_response":"Exit Code: 7\n"}"#,
        Some(HookEvent::End { tool_use_id: "example-call".into(), exit: None, transcript: None, duration: None })
    )]
    #[case::kiro_output_ending_in_its_exit_code(
        KIRO,
        r#"{"hook_event_name":"PostToolUse","tool_name":"execute_bash","session_id":"example-session","cwd":"/tmp","tool_input":{"command":"exit 7"},"tool_response":"Output:\n\n\n\nExit Code: 7"}"#,
        Some(HookEvent::End { tool_use_id: correlation_key("example-session", "exit 7"), exit: Some(7), transcript: None, duration: None })
    )]
    fn a_bare_tool_response_says_the_exit_for_kiro_alone(
        #[case] harness: AnyHarness,
        #[case] input: &str,
        #[case] expected: Option<HookEvent>,
    ) {
        assert_eq!(HookEvent::from_json_str(input, harness).unwrap(), expected);
    }

    /// What [`every_harness_name_parses_with_its_harness_rules`] expects of a harness.
    enum Outcome {
        /// An end that reads exit 7 from the bare `tool_response`.
        ExitSeven,
        /// An end without an exit.
        NoExit,
        /// Nothing, because the event doesn't fit the harness's schema.
        Skipped,
    }

    /// Every name and alias that `atuin hook` accepts parses with the rules of the harness that it
    /// names.
    ///
    /// Kiro's names read the exit from a bare `tool_response`. Hermes's names use the Hermes
    /// schema, which skips this Kiro-shaped event. The other names read no exit from it.
    #[rstest]
    #[case::kiro("kiro", Outcome::ExitSeven)]
    #[case::kiro_cli("kiro-cli", Outcome::ExitSeven)]
    #[case::hermes("hermes", Outcome::Skipped)]
    #[case::hermes_agent("hermes-agent", Outcome::Skipped)]
    #[case::amp("amp", Outcome::NoExit)]
    #[case::antigravity("antigravity", Outcome::NoExit)]
    #[case::agy("agy", Outcome::NoExit)]
    #[case::claude_code("claude-code", Outcome::NoExit)]
    #[case::claude("claude", Outcome::NoExit)]
    #[case::codex("codex", Outcome::NoExit)]
    #[case::copilot("copilot", Outcome::NoExit)]
    #[case::github_copilot("github-copilot", Outcome::NoExit)]
    #[case::copilot_cli("copilot-cli", Outcome::NoExit)]
    #[case::grok("grok", Outcome::NoExit)]
    #[case::grok_build("grok-build", Outcome::NoExit)]
    #[case::opencode("opencode", Outcome::NoExit)]
    #[case::pi("pi", Outcome::NoExit)]
    #[case::omp("omp", Outcome::NoExit)]
    #[case::vibe("vibe", Outcome::NoExit)]
    #[case::mistral_vibe("mistral-vibe", Outcome::NoExit)]
    fn every_harness_name_parses_with_its_harness_rules(
        #[case] name: &str,
        #[case] outcome: Outcome,
    ) {
        let input = r#"{"hook_event_name":"PostToolUse","tool_name":"execute_bash","session_id":"example-session","cwd":"/tmp","tool_input":{"command":"exit 7"},"tool_response":"Output:\n\n\n\nExit Code: 7"}"#;
        let harness = AnyHarness::from_name(name).unwrap();

        let end = |exit| HookEvent::End {
            tool_use_id: correlation_key("example-session", "exit 7"),
            exit,
            transcript: None,
            duration: None,
        };
        let expected = match outcome {
            Outcome::ExitSeven => Some(end(Some(7))),
            Outcome::NoExit => Some(end(None)),
            Outcome::Skipped => None,
        };
        assert_eq!(HookEvent::from_json_str(input, harness).unwrap(), expected);
    }

    /// Well-formed JSON that isn't a hook event we model is skipped, not an
    /// error — it decodes cleanly as JSON but doesn't fit the schema.
    #[rstest]
    #[case::json_but_not_an_object("42")]
    #[case::missing_required_fields(r#"{"tool_name": "Bash"}"#)]
    #[case::wrong_typed_tool_use_id(
        r#"{"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": 5, "tool_input": {"command": "ls"}}"#
    )]
    fn well_formed_non_events_are_skipped(#[case] input: &str) {
        assert_eq!(HookEvent::from_json_str(input, CLAUDE).unwrap(), None);
    }

    /// Malformed JSON is a genuine fault an agent could never send by design,
    /// so it surfaces as a typed error carrying the failure position.
    #[rstest]
    #[case::not_json("not json")]
    #[case::truncated(r#"{"tool_name":"#)]
    fn malformed_json_is_an_error(#[case] input: &str) {
        let err = HookEvent::from_json_str(input, CLAUDE).unwrap_err();
        let ParseError::MalformedJson { line, column, .. } = err;

        assert!(line >= 1 && column >= 1, "position should be 1-based, got {line}:{column}");
        assert_eq!(
            err.to_string(),
            format!("hook payload is not valid JSON at line {line}, column {column}")
        );
    }

    proptest! {
        /// Any Bash `PreToolUse` with a non-empty command becomes a `Start`
        /// carrying that command, the tool id, and the optional description as
        /// intent — regardless of the surrounding fields.
        #[rstest]
        fn bash_pre_tool_use_yields_start(
            command in r"[^\p{Cc}]+",
            tool_use_id in r"[^\p{Cc}]+",
            description in proptest::option::of(r"[^\p{Cc}]*"),
        ) {
            let mut tool_input = serde_json::Map::new();
            tool_input.insert("command".to_string(), json!(command));
            if let Some(intent) = &description {
                tool_input.insert("description".to_string(), json!(intent));
            }
            let input = json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": serde_json::Value::Object(tool_input),
                "tool_use_id": tool_use_id,
            });

            prop_assert_eq!(
                HookEvent::from_json_str(&input.to_string(), CLAUDE).unwrap(),
                Some(HookEvent::Start {
                    command: NonNulStr::new(command).unwrap(),
                    intent: description,
                    tool_use_id,
                    cwd: None,
                    at: None,
                })
            );
        }

        /// Any Bash `PostToolUse` reports the exit code verbatim, for every i64.
        #[rstest]
        fn bash_post_tool_use_reports_exit_code(
            exit in any::<i64>(),
            tool_use_id in r"[^\p{Cc}]+",
        ) {
            let input = json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_response": {"exitCode": exit},
                "tool_use_id": tool_use_id,
            });

            prop_assert_eq!(
                HookEvent::from_json_str(&input.to_string(), CLAUDE).unwrap(),
                Some(HookEvent::End { tool_use_id, exit: Some(exit), transcript: None, duration: None })
            );
        }

        /// `PostToolUseFailure` records exit 1, whatever the response claims,
        /// unless its error says the exit code.
        #[rstest]
        fn failure_without_an_exit_code_in_its_error_exits_one(
            reported_exit in any::<i64>(),
            tool_use_id in r"[^\p{Cc}]+",
        ) {
            let input = json!({
                "hook_event_name": "PostToolUseFailure",
                "tool_name": "Bash",
                "tool_response": {"exitCode": reported_exit},
                "tool_use_id": tool_use_id,
            });

            prop_assert_eq!(
                HookEvent::from_json_str(&input.to_string(), CLAUDE).unwrap(),
                Some(HookEvent::End { tool_use_id, exit: Some(1), transcript: None, duration: None })
            );
        }

        /// Any tool other than a shell is skipped, whatever the event or fields.
        #[rstest]
        fn non_shell_tool_is_always_skipped(
            tool_name in r"[^\p{Cc}]+".prop_filter(
                "must not be a shell tool",
                |s| !matches!(
                    s.as_str(),
                    "Bash"
                        | "PowerShell"
                        | "run_terminal_command"
                        | "execute_bash"
                        | "execute_pwsh"
                ),
            ),
            event in proptest::sample::select(vec![
                "PreToolUse", "PostToolUse", "PostToolUseFailure", "Frobnicate",
            ]),
            tool_use_id in r"[^\p{Cc}]+",
        ) {
            let input = json!({
                "hook_event_name": event,
                "tool_name": tool_name,
                "tool_input": {"command": "ls"},
                "tool_response": {"exitCode": 0},
                "tool_use_id": tool_use_id,
            });

            prop_assert_eq!(HookEvent::from_json_str(&input.to_string(), CLAUDE).unwrap(), None);
        }
    }
}
