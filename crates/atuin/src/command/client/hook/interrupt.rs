//! Unified thin harness hook integration for Atuin Interrupt across
//! Claude Code, Codex, and Antigravity (`agy`).
//!
//! Guarantees:
//! - Short-circuits immediately when `ATUIN_INTERRUPT_EVALUATOR=1` (zero recursion).
//! - Inactive unless background interrupts or local thread messaging are enabled.
//! - Strictly non-blocking (<10ms typical, hard bounded IPC timeout) and fails open (`{}`).
//! - Drops medium-signal `toast`s on CLI harnesses to preserve prompt prefix caching.
//! - Enforces single-shot `Stop` continuation guards (`stop_hook_active` / `continuationActive`).

use std::path::Path;
use std::time::Duration;

use atuin_client::ai_session::HarnessKind;
use atuin_client::settings::Settings;
use atuin_common::harnesstools::{AnyHarness, Harness as _, codex};
use atuin_daemon::InterruptClient;
use atuin_daemon::grpc::ai::interrupt::pb::live_hook::Stage;
use atuin_daemon::grpc::ai::interrupt::pb::{
    DeliveryKind, DrainRequest, EventKind, IngestEventRequest, LiveHook, PendingDelivery,
};
use atuin_daemon::service::ActiveService;
use serde_json::{Value, json};

/// Environment variable set on every background judge subprocess to prevent recursion.
pub const EVALUATOR_GUARD_ENV: &str = "ATUIN_INTERRUPT_EVALUATOR";

/// Fast-path timeout for `PreToolUse` / mid-turn `PreInvocation` drains.
const FAST_RPC_TIMEOUT: Duration = Duration::from_millis(250);

/// Slightly larger timeout for `SessionStart` / `UserPromptSubmit` / `Stop` hooks.
const STANDARD_RPC_TIMEOUT: Duration = Duration::from_millis(500);

const FILE_EDIT_TOOLS: &[&str] = &[
    "edit",
    "write",
    "multiedit",
    "notebookedit",
    "edit_file",
    "write_file",
    "replace_file_content",
    "multi_replace_file_content",
    "write_to_file",
    "create_file",
    "str_replace_editor",
];

const APPLY_PATCH_TOOLS: &[&str] = &["apply_patch", "applypatch"];

const SHELL_TOOLS: &[&str] = &["bash", "shell", "shell_command", "exec_command", "local_shell"];

fn env_string(key: &str) -> Option<String> {
    atuin_common::env::var(key).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Returns `true` when invoked inside a background judge subprocess.
#[must_use]
pub fn is_evaluator_subprocess() -> bool {
    env_string(EVALUATOR_GUARD_ENV).as_deref() == Some("1")
}

/// Returns `true` if Atuin Interrupt hook handling is opted in via config or environment override.
#[must_use]
pub fn is_interrupt_opted_in(settings: &Settings) -> bool {
    settings.interrupt.enabled || env_string("ATUIN_INTERRUPT_ENABLED").as_deref() == Some("1")
}

/// Supported interrupt harness flavors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptHarness {
    ClaudeCode,
    Codex,
    Antigravity,
    Opencode,
}

impl InterruptHarness {
    #[must_use]
    pub const fn from_any(harness: AnyHarness) -> Option<Self> {
        match harness {
            AnyHarness::ClaudeCode(_) => Some(Self::ClaudeCode),
            AnyHarness::Codex(_) => Some(Self::Codex),
            AnyHarness::Opencode(_) => Some(Self::Opencode),
            AnyHarness::Antigravity(_) => Some(Self::Antigravity),
            _ => None,
        }
    }

    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Antigravity => "agy",
            Self::Opencode => "opencode",
        }
    }

    #[must_use]
    const fn default_session_id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-default",
            Self::Codex => "codex-default",
            Self::Antigravity => "agy-default",
            Self::Opencode => "opencode-default",
        }
    }
}

/// Timeout budget for the daemon RPCs issued by a hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookLatencyBudget {
    FastPath,
    Standard,
}

/// Parsed, pure action plan derived from a harness hook JSON payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookPlan {
    pub harness: InterruptHarness,
    pub event_name: String,
    pub session_id: String,
    pub events: Vec<IngestEventRequest>,
    pub should_drain: bool,
    pub budget: HookLatencyBudget,
    pub allow_autostart: bool,
    pub stop_guard_active: bool,
}

/// Parse file paths touched by a Codex `apply_patch` payload.
#[must_use]
pub fn parse_apply_patch_paths(patch_text: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in patch_text.lines() {
        let rest = line
            .strip_prefix("*** Update File: ")
            .or_else(|| line.strip_prefix("*** Add File: "))
            .or_else(|| line.strip_prefix("*** Delete File: "))
            .or_else(|| line.strip_prefix("*** Move to: "));
        if let Some(raw) = rest {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !paths.iter().any(|p| p == trimmed) {
                paths.push(trimmed.to_owned());
            }
        }
    }
    paths
}

/// Extract edited file paths from a tool invocation across Claude Code, Codex, and Antigravity.
#[must_use]
pub fn extract_edited_paths(tool_name: &str, tool_input: Option<&Value>) -> Vec<String> {
    let lower = tool_name.to_ascii_lowercase();
    let Some(input) = tool_input else {
        return Vec::new();
    };

    if APPLY_PATCH_TOOLS.contains(&lower.as_str()) {
        if let Some(s) = input.as_str() {
            return parse_apply_patch_paths(s);
        }
        if let Some(obj) = input.as_object() {
            for key in ["command", "input", "patch", "diff", "text"] {
                if let Some(s) = obj.get(key).and_then(Value::as_str) {
                    let found = parse_apply_patch_paths(s);
                    if !found.is_empty() {
                        return found;
                    }
                }
            }
        }
        return Vec::new();
    }

    if !FILE_EDIT_TOOLS.contains(&lower.as_str()) {
        return Vec::new();
    }

    let Some(obj) = input.as_object() else {
        return Vec::new();
    };
    for key in ["file_path", "path", "Path", "TargetFile", "AbsolutePath", "notebook_path"] {
        if let Some(val) = obj.get(key).and_then(Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return vec![trimmed.to_owned()];
            }
        }
    }
    Vec::new()
}

/// Extract a concise target string (command, path, query, URL) from a tool input.
#[must_use]
pub fn extract_tool_target(tool_name: &str, tool_input: Option<&Value>) -> Option<String> {
    let input = tool_input?;
    let lower = tool_name.to_ascii_lowercase();
    if let Some(s) = input.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        if APPLY_PATCH_TOOLS.contains(&lower.as_str())
            && let Some(first) = parse_apply_patch_paths(trimmed).into_iter().next()
        {
            return Some(first);
        }
        return Some(trimmed.chars().take(240).collect());
    }
    if APPLY_PATCH_TOOLS.contains(&lower.as_str())
        && let Some(first) = extract_edited_paths(tool_name, Some(input)).into_iter().next()
    {
        return Some(first);
    }
    let obj = input.as_object()?;
    for key in [
        "command",
        "cmd",
        "CommandLine",
        "file_path",
        "path",
        "Path",
        "TargetFile",
        "query",
        "Query",
        "url",
    ] {
        if let Some(val) = obj.get(key).and_then(Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Extract an error message from a Claude Code / Codex `PostToolUse` or `PostToolUseFailure` payload.
#[must_use]
pub fn extract_tool_error(
    harness: InterruptHarness,
    tool_name: &str,
    payload: &Value,
) -> Option<String> {
    if let Some(explicit) = payload.get("error").and_then(Value::as_str)
        && !explicit.trim().is_empty()
    {
        return Some(explicit.trim().to_owned());
    }

    if let Some(resp) = payload.get("tool_response").and_then(Value::as_object) {
        let exit_code =
            resp.get("exit_code").or_else(|| resp.get("exitCode")).and_then(Value::as_i64);
        if let Some(code) = exit_code
            && code != 0
        {
            let msg = resp
                .get("stderr")
                .or_else(|| resp.get("error"))
                .or_else(|| resp.get("output"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(|| format!("Exit code {code}"), str::to_owned);
            return Some(msg);
        }

        let is_err = resp
            .get("isError")
            .or_else(|| resp.get("is_error"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if is_err {
            if let Some(s) = resp
                .get("error")
                .or_else(|| resp.get("text"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(s.to_owned());
            }
            return Some("Tool call returned an error.".to_owned());
        }

        if let Some(s) =
            resp.get("error").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        {
            return Some(s.to_owned());
        }
    }

    // Codex Bash PostToolUse sends raw stdout/stderr as a string and records exit_code in
    // its JSONL transcript.
    if harness == InterruptHarness::Codex
        && SHELL_TOOLS.contains(&tool_name.to_ascii_lowercase().as_str())
        && let (Some(transcript), Some(tool_use_id)) = (
            payload.get("transcript_path").and_then(Value::as_str),
            payload.get("tool_use_id").and_then(Value::as_str),
        )
        && let Some(code) = codex::session::command_exit_code(Path::new(transcript), tool_use_id)
        && code != 0
    {
        let output = payload
            .get("tool_response")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        return Some(
            output.map_or_else(|| format!("Command exited with code {code}"), str::to_owned),
        );
    }

    None
}

fn non_empty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn base_event(
    harness: InterruptHarness,
    session_id: &str,
    cwd: Option<&str>,
    kind: EventKind,
    conversation_id: Option<String>,
    project_id: Option<String>,
) -> IngestEventRequest {
    IngestEventRequest {
        session_id: session_id.to_owned(),
        harness: harness.wire_name().to_owned(),
        kind: kind as i32,
        cwd: cwd.map(str::to_owned),
        text: None,
        file_path: None,
        tool: None,
        target: None,
        error: None,
        is_aborted: false,
        external_judge: false,
        conversation_id,
        project_id,
    }
}

/// Build a pure [`HookPlan`] from raw hook JSON input.
#[must_use]
pub fn plan_hook(harness: InterruptHarness, payload: &Value, background: bool) -> HookPlan {
    match harness {
        InterruptHarness::Antigravity => plan_antigravity_hook(payload),
        InterruptHarness::ClaudeCode | InterruptHarness::Codex | InterruptHarness::Opencode => {
            plan_session_hook(harness, payload, background)
        }
    }
}

fn plan_session_hook(harness: InterruptHarness, payload: &Value, background: bool) -> HookPlan {
    let event_name = non_empty_str(payload, "hook_event_name")
        .or_else(|| non_empty_str(payload, "hookEventName"))
        .unwrap_or("")
        .to_owned();
    let session_id = non_empty_str(payload, "session_id")
        .unwrap_or_else(|| harness.default_session_id())
        .to_owned();
    let cwd = non_empty_str(payload, "cwd");
    // Subagents in Claude Code and Codex fire tool hooks with the parent's `session_id` plus a
    // non-empty `agent_id`. Never let a subagent destructively drain the main agent's interrupts.
    let is_subagent = non_empty_str(payload, "agent_id").is_some();

    let mut plan = HookPlan {
        harness,
        event_name: event_name.clone(),
        session_id: session_id.clone(),
        events: Vec::new(),
        should_drain: false,
        budget: HookLatencyBudget::Standard,
        allow_autostart: false,
        stop_guard_active: false,
    };

    if is_subagent {
        plan.stop_guard_active = event_name == "Stop";
        return plan;
    }
    // Messaging needs only the hook lifecycle. Skip parsing edits and reading
    // command failures from the transcript unless background evaluation needs them.
    match event_name.as_str() {
        "SessionStart" | "UserPromptSubmit" => plan.allow_autostart = true,
        "PreToolUse" | "PostToolUse" | "PostToolUseFailure" => {
            plan.budget = HookLatencyBudget::FastPath;
        }
        "Stop" => {
            plan.stop_guard_active =
                payload.get("stop_hook_active").and_then(Value::as_bool).unwrap_or(false);
        }
        _ => return plan,
    }
    if !background || plan.stop_guard_active {
        return plan;
    }
    plan.should_drain =
        matches!(event_name.as_str(), "UserPromptSubmit" | "PreToolUse" | "PostToolUse" | "Stop");
    match event_name.as_str() {
        "SessionStart" => {
            plan.events.push(base_event(
                harness,
                &session_id,
                cwd,
                EventKind::SessionStart,
                None,
                None,
            ));
        }
        "UserPromptSubmit" => {
            if let Some(prompt) = non_empty_str(payload, "prompt") {
                let mut ev = base_event(harness, &session_id, cwd, EventKind::Prompt, None, None);
                ev.text = Some(prompt.to_owned());
                plan.events.push(ev);
            }
        }
        "PostToolUse" | "PostToolUseFailure" => {
            let tool_name = non_empty_str(payload, "tool_name").unwrap_or("unknown");
            let tool_input = payload.get("tool_input");

            for file_path in extract_edited_paths(tool_name, tool_input) {
                let mut ev = base_event(harness, &session_id, cwd, EventKind::ToolEdit, None, None);
                ev.file_path = Some(file_path);
                plan.events.push(ev);
            }

            if let Some(err) = extract_tool_error(harness, tool_name, payload) {
                let mut ev =
                    base_event(harness, &session_id, cwd, EventKind::ToolError, None, None);
                ev.tool = Some(tool_name.to_owned());
                ev.target = extract_tool_target(tool_name, tool_input);
                ev.error = Some(err);
                plan.events.push(ev);
            }
        }
        "Stop" => {
            let mut ev = base_event(harness, &session_id, cwd, EventKind::TurnComplete, None, None);
            ev.text = non_empty_str(payload, "last_assistant_message").map(str::to_owned);
            plan.events.push(ev);
        }
        _ => {}
    }

    plan
}

fn plan_antigravity_post_tool_use(
    payload: &Value,
    session_id: &str,
    cwd: Option<&str>,
    conv_id: Option<String>,
    project_id: Option<String>,
) -> Vec<IngestEventRequest> {
    let mut events = Vec::new();
    let tool_call = payload.get("toolCall");
    let tool_name = tool_call.and_then(|tc| non_empty_str(tc, "name")).unwrap_or("unknown");
    let args = tool_call.and_then(|tc| tc.get("args"));

    for file_path in extract_edited_paths(tool_name, args) {
        let mut ev = base_event(
            InterruptHarness::Antigravity,
            session_id,
            cwd,
            EventKind::ToolEdit,
            conv_id.clone(),
            project_id.clone(),
        );
        ev.file_path = Some(file_path);
        events.push(ev);
    }

    if let Some(err) = non_empty_str(payload, "error") {
        let mut ev = base_event(
            InterruptHarness::Antigravity,
            session_id,
            cwd,
            EventKind::ToolError,
            conv_id,
            project_id,
        );
        ev.tool = Some(tool_name.to_owned());
        ev.target = extract_tool_target(tool_name, args);
        ev.error = Some(err.to_owned());
        events.push(ev);
    }
    events
}

fn plan_antigravity_hook(payload: &Value) -> HookPlan {
    let event_name = non_empty_str(payload, "hookEventName").unwrap_or("").to_owned();
    let session_id = non_empty_str(payload, "conversationId")
        .unwrap_or_else(|| InterruptHarness::Antigravity.default_session_id())
        .to_owned();
    let cwd = non_empty_str(payload, "cwd").or_else(|| {
        payload
            .get("workspacePaths")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    });
    let conv_id = Some(session_id.clone());
    let project_id = env_string("ANTIGRAVITY_PROJECT_ID");

    let mut plan = HookPlan {
        harness: InterruptHarness::Antigravity,
        event_name: event_name.clone(),
        session_id: session_id.clone(),
        events: Vec::new(),
        should_drain: false,
        budget: HookLatencyBudget::Standard,
        allow_autostart: false,
        stop_guard_active: false,
    };

    match event_name.as_str() {
        "SessionStart" => {
            plan.allow_autostart = true;
            plan.events.push(base_event(
                InterruptHarness::Antigravity,
                &session_id,
                cwd,
                EventKind::SessionStart,
                conv_id,
                project_id,
            ));
        }
        "PreInvocation" => {
            let invocation_num = payload.get("invocationNum").and_then(Value::as_u64).unwrap_or(0);
            plan.should_drain = true;
            if invocation_num == 0 {
                plan.allow_autostart = true;
                if let Some(input) = non_empty_str(payload, "lastUserInput") {
                    let mut ev = base_event(
                        InterruptHarness::Antigravity,
                        &session_id,
                        cwd,
                        EventKind::Prompt,
                        conv_id,
                        project_id,
                    );
                    ev.text = Some(input.to_owned());
                    plan.events.push(ev);
                }
            } else {
                plan.budget = HookLatencyBudget::FastPath;
            }
        }
        "PostToolUse" => {
            plan.budget = HookLatencyBudget::FastPath;
            plan.events =
                plan_antigravity_post_tool_use(payload, &session_id, cwd, conv_id, project_id);
        }
        "Stop" => {
            let reason = non_empty_str(payload, "terminationReason").unwrap_or("");
            let is_aborted = reason == "USER_CANCELED";
            let continuation_active =
                payload.get("continuationActive").and_then(Value::as_bool).unwrap_or(false);
            plan.stop_guard_active = is_aborted || continuation_active || reason != "NO_TOOL_CALL";

            let mut ev = base_event(
                InterruptHarness::Antigravity,
                &session_id,
                cwd,
                EventKind::TurnComplete,
                conv_id,
                project_id,
            );
            ev.is_aborted = is_aborted;
            plan.events.push(ev);

            if !plan.stop_guard_active {
                plan.should_drain = true;
            }
        }
        _ => {}
    }

    plan
}

/// Only main turns with a real session id can collect messages. A guarded Stop
/// retires the address without asking the harness to continue a second time.
fn live_hook(plan: &HookPlan, payload: &Value) -> Option<LiveHook> {
    non_empty_str(payload, "session_id")?;
    if non_empty_str(payload, "agent_id").is_some() {
        return None;
    }
    let harness = match plan.harness {
        InterruptHarness::ClaudeCode => HarnessKind::ClaudeCode,
        InterruptHarness::Codex => HarnessKind::Codex,
        _ => return None,
    };
    let stage = match plan.event_name.as_str() {
        "UserPromptSubmit" => Stage::Prompt,
        "PreToolUse" | "PostToolUse" => Stage::Tool,
        "Stop" if !plan.stop_guard_active => Stage::Stop,
        "Stop" | "SessionStart" => Stage::Close,
        _ => return None,
    };
    Some(LiveHook {
        harness: harness as i32,
        stage: stage as i32,
        cwd: non_empty_str(payload, "cwd").unwrap_or_default().to_owned(),
        prompt: if stage == Stage::Prompt {
            // Skip large pastes. Cutting a secret in half before redaction could expose it.
            non_empty_str(payload, "prompt").filter(|p| p.len() <= 16 * 1024).map(str::to_owned)
        } else {
            None
        },
    })
}

/// Deliver agent messages and high-signal interrupts. Dropping toasts preserves prompt caching.
#[must_use]
pub fn format_hook_output(
    harness: InterruptHarness,
    event_name: &str,
    deliveries: &[PendingDelivery],
    stop_guard_active: bool,
) -> Value {
    let interrupts: Vec<&str> = deliveries
        .iter()
        .filter(|d| matches!(d.kind(), DeliveryKind::Interrupt | DeliveryKind::AgentMessage))
        .map(|d| d.text.trim())
        .filter(|t| !t.is_empty())
        .collect();

    if interrupts.is_empty() {
        return json!({});
    }

    match harness {
        InterruptHarness::ClaudeCode | InterruptHarness::Codex | InterruptHarness::Opencode => {
            match event_name {
                "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => json!({
                    "hookSpecificOutput": {
                        "hookEventName": event_name,
                        "additionalContext": interrupts.join("\n\n"),
                    }
                }),
                "Stop" if !stop_guard_active => json!({
                    "decision": "block",
                    "reason": interrupts.join("\n\n"),
                }),
                _ => json!({}),
            }
        }
        InterruptHarness::Antigravity => match event_name {
            "PreInvocation" => {
                let steps: Vec<Value> = interrupts
                    .into_iter()
                    .map(|text| json!({ "systemMessage": { "systemMessage": text } }))
                    .collect();
                json!({ "injectSteps": steps })
            }
            "Stop" if !stop_guard_active => json!({
                "decision": "continue",
                "reason": interrupts.join("\n\n"),
            }),
            _ => json!({}),
        },
    }
}

/// Return the daemon's hook response when the user enabled interrupts or messaging.
///
/// Strictly bounded by a short timeout and fails open with `{}` so a stopped/busy daemon can
/// NEVER stall or break a harness turn.
pub async fn handle_hook(
    agent: AnyHarness,
    author: &str,
    raw_input: &str,
    settings: &Settings,
) -> Option<Value> {
    let harness = InterruptHarness::from_any(agent)?;
    let background = is_interrupt_opted_in(settings);
    // Other agents can run Claude Code's hooks under their own names.
    let messaging = settings.threads.messaging
        && author == agent.name()
        && matches!(harness, InterruptHarness::ClaudeCode | InterruptHarness::Codex);
    if !background && !messaging {
        return None;
    }
    let Ok(payload) = serde_json::from_str::<Value>(raw_input) else {
        return Some(json!({}));
    };
    if harness == InterruptHarness::Opencode && non_empty_str(&payload, "session_id").is_none() {
        return Some(json!({}));
    }
    let plan = plan_hook(harness, &payload, background);
    let live = if messaging {
        live_hook(&plan, &payload)
    } else {
        None
    };
    if live.is_none() && !plan.should_drain && plan.events.is_empty() {
        return Some(json!({}));
    }

    let timeout = match plan.budget {
        HookLatencyBudget::FastPath => FAST_RPC_TIMEOUT,
        HookLatencyBudget::Standard => STANDARD_RPC_TIMEOUT,
    };

    let res = tokio::time::timeout(timeout, async {
        if plan.allow_autostart && settings.daemon.autostart {
            let _ = ActiveService::ready(settings).await;
        }
        let Ok(mut client) = InterruptClient::from_settings(settings).await else {
            return Vec::new();
        };

        for ev in plan.events {
            let _ = client.ingest_event(ev).await;
        }

        if plan.should_drain || live.is_some() {
            client
                .drain_hook(DrainRequest {
                    session_id: plan.session_id,
                    include_toasts: false,
                    live,
                    skip_interrupts: !plan.should_drain,
                })
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        }
    })
    .await
    .unwrap_or_default();

    Some(format_hook_output(plan.harness, &plan.event_name, &res, plan.stop_guard_active))
}

#[cfg(test)]
mod tests {
    use atuin_common::env::MockEnv;
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    fn interrupt_delivery(text: &str) -> PendingDelivery {
        PendingDelivery {
            id: "d1".to_owned(),
            kind: DeliveryKind::Interrupt as i32,
            text: text.to_owned(),
            markdown: text.to_owned(),
            thread_id: Some("t1".to_owned()),
            created_at_ms: 1,
        }
    }

    fn toast_delivery(text: &str) -> PendingDelivery {
        PendingDelivery {
            id: "d2".to_owned(),
            kind: DeliveryKind::Toast as i32,
            text: text.to_owned(),
            markdown: text.to_owned(),
            thread_id: Some("t2".to_owned()),
            created_at_ms: 2,
        }
    }

    #[rstest]
    fn recursion_guard_env_short_circuits() {
        let env = MockEnv::install();
        assert!(!is_evaluator_subprocess());
        env.set(EVALUATOR_GUARD_ENV, "1");
        assert!(is_evaluator_subprocess());
    }

    #[rstest]
    fn parses_codex_apply_patch_paths() {
        let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@ -1 +1 @@\n*** Add File: \
                     src/b.rs\n*** Move to: src/c.rs\n*** End Patch";
        assert_eq!(parse_apply_patch_paths(patch), vec!["src/a.rs", "src/b.rs", "src/c.rs"]);
    }

    #[rstest]
    #[case::claude(InterruptHarness::ClaudeCode)]
    #[case::codex(InterruptHarness::Codex)]
    #[case::opencode(InterruptHarness::Opencode)]
    fn formats_claude_and_codex_hook_outputs_and_drops_toasts(#[case] harness: InterruptHarness) {
        let deliveries = vec![toast_delivery("fyi"), interrupt_delivery("[ATUIN INTERRUPT] hit")];

        let pre = format_hook_output(harness, "PreToolUse", &deliveries, false);
        assert_eq!(pre["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(pre["hookSpecificOutput"]["additionalContext"], "[ATUIN INTERRUPT] hit");

        let prompt = format_hook_output(harness, "UserPromptSubmit", &deliveries, false);
        assert_eq!(prompt["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");

        let stop = format_hook_output(harness, "Stop", &deliveries, false);
        assert_eq!(stop, json!({"decision": "block", "reason": "[ATUIN INTERRUPT] hit"}));

        // Single-shot Stop loop guard prevents infinite continuation!
        let guarded = format_hook_output(harness, "Stop", &deliveries, true);
        assert_eq!(guarded, json!({}));

        // Toast-only deliveries produce empty `{}` (never breaks prompt prefix cache).
        let toast_only = format_hook_output(harness, "PreToolUse", &[toast_delivery("fyi")], false);
        assert_eq!(toast_only, json!({}));
    }

    #[rstest]
    fn formats_antigravity_hook_outputs_and_stop_guard() {
        let deliveries = vec![toast_delivery("fyi"), interrupt_delivery("[ATUIN INTERRUPT] agy")];

        let pre =
            format_hook_output(InterruptHarness::Antigravity, "PreInvocation", &deliveries, false);
        assert_eq!(
            pre,
            json!({
                "injectSteps": [{ "systemMessage": { "systemMessage": "[ATUIN INTERRUPT] agy" } }]
            })
        );

        let stop = format_hook_output(InterruptHarness::Antigravity, "Stop", &deliveries, false);
        assert_eq!(stop, json!({"decision": "continue", "reason": "[ATUIN INTERRUPT] agy"}));

        let guarded = format_hook_output(InterruptHarness::Antigravity, "Stop", &deliveries, true);
        assert_eq!(guarded, json!({}));
    }

    #[rstest]
    fn plans_antigravity_post_tool_use_fast_path_and_stop_guards() {
        // Read-only tool with no error emits zero events (fast-path skip).
        let read_payload = json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-1",
            "toolCall": { "name": "read_file", "args": { "Path": "/repo/foo.rs" } }
        });
        let read_plan = plan_hook(InterruptHarness::Antigravity, &read_payload, true);
        assert_eq!(read_plan.events, []);
        assert!(!read_plan.should_drain);

        // Edit tool emits ToolEdit.
        let edit_payload = json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-1",
            "toolCall": { "name": "edit_file", "args": { "Path": "/repo/foo.rs" } }
        });
        let edit_plan = plan_hook(InterruptHarness::Antigravity, &edit_payload, true);
        assert_eq!(edit_plan.events.len(), 1);
        assert_eq!(edit_plan.events[0].kind, EventKind::ToolEdit as i32);
        assert_eq!(edit_plan.events[0].file_path.as_deref(), Some("/repo/foo.rs"));

        // Stop with continuationActive=true disables drain (single-shot guard).
        let stop_payload = json!({
            "hookEventName": "Stop",
            "conversationId": "conv-1",
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": true
        });
        let stop_plan = plan_hook(InterruptHarness::Antigravity, &stop_payload, true);
        assert!(stop_plan.stop_guard_active);
        assert!(!stop_plan.should_drain);
    }

    #[rstest]
    fn plans_claude_and_codex_user_prompt_and_stop() {
        let prompt = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-9",
            "cwd": "/repo",
            "prompt": "Fix the wal_checkpoint bug"
        });
        let plan = plan_hook(InterruptHarness::ClaudeCode, &prompt, true);
        assert!(plan.should_drain);
        assert!(plan.allow_autostart);
        assert_eq!(plan.events.len(), 1);
        assert_eq!(plan.events[0].kind, EventKind::Prompt as i32);

        let stop_active = json!({
            "hook_event_name": "Stop",
            "session_id": "sess-9",
            "stop_hook_active": true
        });
        let stop_plan = plan_hook(InterruptHarness::Codex, &stop_active, true);
        assert!(stop_plan.stop_guard_active);
        assert!(!stop_plan.should_drain);
        assert_eq!(stop_plan.events, []);
    }

    #[rstest]
    #[case::prompt(json!({"hook_event_name": "UserPromptSubmit", "session_id": "s", "prompt": "hi"}), Some(Stage::Prompt))]
    #[case::edit(json!({"hook_event_name": "PostToolUse", "session_id": "s", "tool_name": "Edit", "tool_input": {"file_path": "x"}}), Some(Stage::Tool))]
    #[case::stop(json!({"hook_event_name": "Stop", "session_id": "s"}), Some(Stage::Stop))]
    #[case::guarded(json!({"hook_event_name": "Stop", "session_id": "s", "stop_hook_active": true}), Some(Stage::Close))]
    #[case::start(json!({"hook_event_name": "SessionStart", "session_id": "s"}), Some(Stage::Close))]
    #[case::anonymous(json!({"hook_event_name": "PreToolUse"}), None)]
    #[case::subagent(json!({"hook_event_name": "Stop", "session_id": "s", "agent_id": "sub"}), None)]
    #[case::failure(json!({"hook_event_name": "PostToolUseFailure", "session_id": "s"}), None)]
    fn messaging_alone_skips_interrupt_events(
        #[case] payload: Value,
        #[case] stage: Option<Stage>,
    ) {
        let plan = plan_hook(InterruptHarness::Codex, &payload, false);
        assert!(!plan.should_drain);
        assert!(plan.events.is_empty());
        assert_eq!(live_hook(&plan, &payload).map(|hook| hook.stage()), stage);
    }

    #[rstest]
    fn subagent_hooks_do_not_drain_parent_session_interrupts() {
        let subagent_pre = json!({
            "hook_event_name": "PreToolUse",
            "session_id": "parent-sess-1",
            "agent_id": "subagent-abc",
            "tool_name": "Bash",
            "tool_input": { "command": "ls" }
        });
        let plan = plan_hook(InterruptHarness::ClaudeCode, &subagent_pre, true);
        assert!(!plan.should_drain);

        let child = json!({
            "hook_event_name": "PostToolUse",
            "session_id": "parent-sess-1",
            "agent_id": "subagent-abc",
            "cwd": "/private",
            "tool_name": "Edit",
            "tool_input": { "file_path": "private.txt" }
        });
        let plan = plan_hook(InterruptHarness::ClaudeCode, &child, true);
        assert!(plan.events.is_empty());
        assert!(!plan.should_drain);

        let subagent_stop = json!({
            "hook_event_name": "Stop",
            "session_id": "parent-sess-1",
            "agent_id": "subagent-abc"
        });
        let stop_plan = plan_hook(InterruptHarness::Codex, &subagent_stop, true);
        assert!(stop_plan.stop_guard_active);
        assert!(!stop_plan.should_drain);
    }

    #[rstest]
    fn stop_joins_multiple_queued_interrupts() {
        let deliveries = vec![
            PendingDelivery {
                id: "1".to_owned(),
                kind: DeliveryKind::Interrupt as i32,
                text: "[ATUIN INTERRUPT] first".to_owned(),
                markdown: String::new(),
                thread_id: Some("t1".to_owned()),
                created_at_ms: 1,
            },
            PendingDelivery {
                id: "2".to_owned(),
                kind: DeliveryKind::Interrupt as i32,
                text: "[ATUIN INTERRUPT] second".to_owned(),
                markdown: String::new(),
                thread_id: Some("t2".to_owned()),
                created_at_ms: 2,
            },
        ];
        let claude_stop =
            format_hook_output(InterruptHarness::ClaudeCode, "Stop", &deliveries, false);
        assert_eq!(
            claude_stop,
            json!({
                "decision": "block",
                "reason": "[ATUIN INTERRUPT] first\n\n[ATUIN INTERRUPT] second"
            })
        );
        let agy_stop =
            format_hook_output(InterruptHarness::Antigravity, "Stop", &deliveries, false);
        assert_eq!(
            agy_stop,
            json!({
                "decision": "continue",
                "reason": "[ATUIN INTERRUPT] first\n\n[ATUIN INTERRUPT] second"
            })
        );
    }
}
