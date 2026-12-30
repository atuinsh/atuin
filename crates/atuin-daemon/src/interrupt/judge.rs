//! Isolated background fast-model judge runners.
//!
//! Spawns fast CLI judge subprocesses (`claude`, `agy`, `codex --disable hooks`, `opencode`)
//! with:
//! - `ATUIN_INTERRUPT_EVALUATOR=1` recursion guard on EVERY child process
//! - Strict timeouts + `kill_on_drop(true)` so a hung judge is killed cleanly and never leaks
//! - Per-backend JSON envelope parsing with token & cost extraction

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::{Duration, Instant};

use eyre::{Result, eyre};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use super::context::strip_nul;
use super::evaluator::{JUDGE_SYSTEM_PROMPT, JUDGE_THREAD_MARKER};
use super::state::HarnessName;

/// Environment variable set on every judge/push child process to prevent hook recursion.
pub const EVALUATOR_GUARD_ENV: &str = "ATUIN_INTERRUPT_EVALUATOR";

/// Directory name prefix used for isolated judge subprocess working directories.
/// Also recognized by `session_capture` so judge transcripts are never captured or uploaded.
pub const JUDGE_WORKDIR_PREFIX: &str = "atuin-judge-thread";

/// Detailed result returned by a single judge invocation.
#[derive(Debug, Clone, Default)]
pub struct JudgeResult {
    pub text: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub latency_ms: u64,
}

/// Pluggable judge backend trait (real [`CliJudgeBackend`] in production, mocks in tests).
pub trait JudgeBackend: Send + Sync {
    fn name(&self) -> &str;

    fn judge<'a>(
        &'a self,
        prompt: &'a str,
        harness: HarnessName,
    ) -> Pin<Box<dyn Future<Output = Result<JudgeResult>> + Send + 'a>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Auto,
    Agy,
    Claude,
    Opencode,
    Codex,
}

impl BackendKind {
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agy" | "antigravity" => Self::Agy,
            "claude" | "claude-code" => Self::Claude,
            "opencode" => Self::Opencode,
            "codex" => Self::Codex,
            _ => Self::Auto,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Agy => "agy",
            Self::Claude => "claude",
            Self::Opencode => "opencode",
            Self::Codex => "codex",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConcreteBackend {
    Agy,
    Claude,
    Opencode,
    Codex,
}

/// Configuration options for [`CliJudgeBackend`].
#[derive(Debug, Clone)]
pub struct CliJudgeConfig {
    pub backend: BackendKind,
    pub agy_bin: String,
    pub agy_model: String,
    pub claude_bin: String,
    pub claude_model: String,
    pub opencode_bin: String,
    pub opencode_model: String,
    pub codex_bin: String,
    pub codex_model: String,
    pub timeout: Duration,
}

impl CliJudgeConfig {
    #[must_use]
    pub fn from_settings_and_env(
        configured_backend: &str,
        configured_model: Option<&str>,
        timeout: Duration,
    ) -> Self {
        let env_str = |k: &str| {
            atuin_common::env::var(k).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
        };
        let backend_raw =
            env_str("ATUIN_INTERRUPT_JUDGE").unwrap_or_else(|| configured_backend.to_owned());
        let backend = BackendKind::parse(&backend_raw);
        let shared_model =
            env_str("ATUIN_INTERRUPT_MODEL").or_else(|| configured_model.map(str::to_owned));
        // Only apply a single untyped `model` override to the explicitly chosen backend (not
        // across unrelated fallback backends in `auto` mode, where e.g. `"haiku"` breaks Codex).
        let model_for = |target: BackendKind, env_key: &str, default: &str| -> String {
            env_str(env_key)
                .or_else(|| (backend == target).then(|| shared_model.clone()).flatten())
                .unwrap_or_else(|| default.to_owned())
        };

        let home = atuin_common::dirs::home_dir();
        let find_bin = |env_key: &str, rel: &[&str], fallback: &str| -> String {
            if let Some(explicit) = env_str(env_key) {
                return explicit;
            }
            let mut candidate = PathBuf::from(&home);
            for seg in rel {
                candidate.push(seg);
            }
            if candidate.exists() {
                return candidate.to_string_lossy().into_owned();
            }
            fallback.to_owned()
        };

        Self {
            backend,
            agy_bin: find_bin("ATUIN_INTERRUPT_AGY_BIN", &[".local", "bin", "agy"], "agy"),
            agy_model: model_for(
                BackendKind::Agy,
                "ATUIN_INTERRUPT_AGY_MODEL",
                "gemini-4-hydrogen-low",
            ),
            claude_bin: find_bin(
                "ATUIN_INTERRUPT_CLAUDE_BIN",
                &[".local", "bin", "claude"],
                "claude",
            ),
            claude_model: model_for(BackendKind::Claude, "ATUIN_INTERRUPT_CLAUDE_MODEL", "haiku"),
            opencode_bin: find_bin(
                "ATUIN_INTERRUPT_OPENCODE_BIN",
                &[".opencode", "bin", "opencode"],
                "opencode",
            ),
            opencode_model: model_for(
                BackendKind::Opencode,
                "ATUIN_INTERRUPT_OPENCODE_MODEL",
                "opencode-go/claude-haiku-5-5",
            ),
            codex_bin: find_bin("ATUIN_INTERRUPT_CODEX_BIN", &[".local", "bin", "codex"], "codex"),
            codex_model: model_for(BackendKind::Codex, "ATUIN_INTERRUPT_CODEX_MODEL", "gpt-6-luna"),
            timeout,
        }
    }
}

/// Fast-model judge runner invoking the user's installed harness CLIs with zero extra API keys.
#[derive(Debug, Clone)]
pub struct CliJudgeBackend {
    config: CliJudgeConfig,
}

impl CliJudgeBackend {
    #[must_use]
    pub const fn new(config: CliJudgeConfig) -> Self {
        Self { config }
    }

    fn pick_order(&self, harness: HarnessName) -> Vec<ConcreteBackend> {
        match self.config.backend {
            BackendKind::Agy => vec![ConcreteBackend::Agy],
            BackendKind::Claude => vec![ConcreteBackend::Claude],
            BackendKind::Opencode => vec![ConcreteBackend::Opencode],
            BackendKind::Codex => vec![ConcreteBackend::Codex],
            BackendKind::Auto => match harness {
                HarnessName::Agy | HarnessName::Unknown => vec![
                    ConcreteBackend::Agy,
                    ConcreteBackend::Claude,
                    ConcreteBackend::Opencode,
                    ConcreteBackend::Codex,
                ],
                HarnessName::ClaudeCode => vec![
                    ConcreteBackend::Claude,
                    ConcreteBackend::Agy,
                    ConcreteBackend::Opencode,
                    ConcreteBackend::Codex,
                ],
                HarnessName::Opencode => vec![
                    ConcreteBackend::Opencode,
                    ConcreteBackend::Claude,
                    ConcreteBackend::Agy,
                    ConcreteBackend::Codex,
                ],
                HarnessName::Codex => vec![
                    ConcreteBackend::Codex,
                    ConcreteBackend::Claude,
                    ConcreteBackend::Agy,
                    ConcreteBackend::Opencode,
                ],
            },
        }
    }

    async fn run_one(&self, backend: ConcreteBackend, raw_prompt: &str) -> Result<JudgeResult> {
        let start = Instant::now();
        let work_dir = ensure_judge_work_dir();
        let clean = strip_nul(raw_prompt);
        let prompt = if clean.trim_start().starts_with(JUDGE_THREAD_MARKER) {
            clean
        } else {
            format!("{JUDGE_THREAD_MARKER}\n{clean}")
        };

        match backend {
            ConcreteBackend::Agy => {
                // Run in the isolated `atuin-judge-thread-*` temp dir with `--sandbox` and
                // `--disable-slash-commands`, and prefix the prompt with `[atuin-judge-thread]` so
                // Atuin's session capture ignores the transcript before it can be stored or synced.
                let args = vec![
                    "--model".to_owned(),
                    self.config.agy_model.clone(),
                    "--disable-slash-commands".to_owned(),
                    "--sandbox".to_owned(),
                    "--output-format".to_owned(),
                    "json".to_owned(),
                    format!("-p={JUDGE_THREAD_MARKER}"),
                ];
                let out = run_isolated_with_stdin(
                    &self.config.agy_bin,
                    &args,
                    self.config.timeout,
                    Some(&work_dir),
                    Some(prompt.as_bytes()),
                )
                .await?;
                let latency_ms = elapsed_ms(start);
                Ok(extract_agy_detailed(&out, latency_ms))
            }
            ConcreteBackend::Claude => {
                // Separate static JUDGE_SYSTEM_PROMPT into `--system-prompt` with fixed isolated
                // cwd and `--setting-sources ""` so Claude Code hits its prompt cache across
                // sessions, and pass the dynamic snapshot over stdin (never argv).
                let without_marker =
                    prompt.strip_prefix(JUDGE_THREAD_MARKER).map_or(prompt.as_str(), str::trim);
                let user_prompt = without_marker
                    .strip_prefix(JUDGE_SYSTEM_PROMPT)
                    .map_or(without_marker, str::trim);
                let stdin_payload = format!("{JUDGE_THREAD_MARKER}\n{user_prompt}");
                let args = vec![
                    "-p".to_owned(),
                    "--model".to_owned(),
                    self.config.claude_model.clone(),
                    "--no-session-persistence".to_owned(),
                    "--disable-slash-commands".to_owned(),
                    "--setting-sources".to_owned(),
                    String::new(),
                    "--max-turns".to_owned(),
                    "1".to_owned(),
                    "--tools".to_owned(),
                    String::new(),
                    "--strict-mcp-config".to_owned(),
                    "--mcp-config".to_owned(),
                    r#"{"mcpServers":{}}"#.to_owned(),
                    "--system-prompt".to_owned(),
                    JUDGE_SYSTEM_PROMPT.to_owned(),
                    "--output-format".to_owned(),
                    "json".to_owned(),
                ];
                let out = run_isolated_with_stdin(
                    &self.config.claude_bin,
                    &args,
                    self.config.timeout,
                    Some(&work_dir),
                    Some(stdin_payload.as_bytes()),
                )
                .await?;
                let latency_ms = elapsed_ms(start);
                Ok(extract_claude_detailed(&out, latency_ms))
            }
            ConcreteBackend::Codex => {
                let dir_str = work_dir.to_string_lossy().into_owned();
                let mut args = vec![
                    "exec".to_owned(),
                    "--ephemeral".to_owned(),
                    "--skip-git-repo-check".to_owned(),
                    "--sandbox".to_owned(),
                    "read-only".to_owned(),
                    "--disable".to_owned(),
                    "hooks".to_owned(),
                    "--json".to_owned(),
                    "-c".to_owned(),
                    r#"model_reasoning_effort="low""#.to_owned(),
                    "-c".to_owned(),
                    "mcp_servers={}".to_owned(),
                    "-C".to_owned(),
                    dir_str,
                ];
                if !self.config.codex_model.is_empty() {
                    args.push("-m".to_owned());
                    args.push(self.config.codex_model.clone());
                }
                // Read prompt from stdin (`-`) so user context never appears in `/proc/*/cmdline`.
                args.push("-".to_owned());
                let out = run_isolated_with_stdin(
                    &self.config.codex_bin,
                    &args,
                    self.config.timeout,
                    Some(&work_dir),
                    Some(prompt.as_bytes()),
                )
                .await?;
                let latency_ms = elapsed_ms(start);
                Ok(extract_codex_detailed(&out, latency_ms))
            }
            ConcreteBackend::Opencode => {
                // `--standalone` avoids attaching to the user's shared background opencode
                // service so `ATUIN_INTERRUPT_EVALUATOR=1`, isolated cwd, and timeout kill apply;
                // prompt is passed on stdin and prefixed with `[atuin-judge-thread]`.
                let dir_str = work_dir.to_string_lossy().into_owned();
                let args = vec![
                    "run".to_owned(),
                    "--standalone".to_owned(),
                    "--archived".to_owned(),
                    "--dir".to_owned(),
                    dir_str,
                    "--format".to_owned(),
                    "json".to_owned(),
                    "--model".to_owned(),
                    self.config.opencode_model.clone(),
                ];
                let out = run_isolated_with_stdin(
                    &self.config.opencode_bin,
                    &args,
                    self.config.timeout,
                    Some(&work_dir),
                    Some(prompt.as_bytes()),
                )
                .await?;
                let latency_ms = elapsed_ms(start);
                Ok(JudgeResult {
                    text: extract_opencode_response(&out),
                    latency_ms,
                    ..JudgeResult::default()
                })
            }
        }
    }
}

impl JudgeBackend for CliJudgeBackend {
    fn name(&self) -> &str {
        self.config.backend.as_str()
    }

    fn judge<'a>(
        &'a self,
        prompt: &'a str,
        harness: HarnessName,
    ) -> Pin<Box<dyn Future<Output = Result<JudgeResult>> + Send + 'a>> {
        Box::pin(async move {
            let order = self.pick_order(harness);
            let mut last_err = None;
            for backend in order {
                match self.run_one(backend, prompt).await {
                    Ok(res) => return Ok(res),
                    Err(err) => {
                        tracing::debug!(?backend, ?err, "interrupt judge backend attempt failed");
                        last_err = Some(err);
                    }
                }
            }
            Err(last_err.unwrap_or_else(|| eyre!("no judge backend succeeded")))
        })
    }
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Dedicated empty working directory for judge subprocesses (`<tmp>/atuin-judge-thread-<pid>`).
fn ensure_judge_work_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{JUDGE_WORKDIR_PREFIX}-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    if dir.is_dir() {
        dir
    } else {
        std::env::temp_dir()
    }
}

/// Spawn a subprocess with `ATUIN_INTERRUPT_EVALUATOR=1`, `kill_on_drop(true)`, and a strict
/// wall-clock timeout. Returns stdout on exit 0.
pub async fn run_isolated(
    bin: &str,
    args: &[String],
    timeout: Duration,
    cwd: Option<&Path>,
) -> Result<String> {
    run_isolated_with_stdin(bin, args, timeout, cwd, None).await
}

/// Spawn an isolated judge subprocess, optionally streaming `stdin_bytes` to its stdin.
pub async fn run_isolated_with_stdin(
    bin: &str,
    args: &[String],
    timeout: Duration,
    cwd: Option<&Path>,
    stdin_bytes: Option<&[u8]>,
) -> Result<String> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env(EVALUATOR_GUARD_ENV, "1")
        .kill_on_drop(true);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }

    let mut child = cmd.spawn().map_err(|err| eyre!("failed to spawn judge `{bin}`: {err}"))?;
    let stdin = child.stdin.take();
    let output = tokio::time::timeout(timeout, async move {
        let write_stdin = async move {
            if let (Some(bytes), Some(mut stdin)) = (stdin_bytes, stdin) {
                let _ = stdin.write_all(bytes).await;
                let _ = stdin.shutdown().await;
            }
        };
        let ((), res) = tokio::join!(write_stdin, child.wait_with_output());
        res
    })
    .await
    .map_err(|_| eyre!("judge `{bin}` timed out after {}ms", timeout.as_millis()))?
    .map_err(|err| eyre!("judge `{bin}` wait failed: {err}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let snippet: String = stderr.chars().take(200).collect();
        return Err(eyre!("judge `{bin}` exited {:?}: {snippet}", output.status.code()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[must_use]
pub fn extract_agy_detailed(stdout: &str, latency_ms: u64) -> JudgeResult {
    for line in stdout.trim().lines().rev() {
        if let Ok(parsed) = serde_json::from_str::<Value>(line)
            && let Some(resp) = parsed.get("response").and_then(Value::as_str)
        {
            let usage = parsed.get("usage");
            let input_tokens =
                usage.and_then(|u| u.get("input_tokens")).and_then(Value::as_u64).unwrap_or(0);
            let cache_read_tokens =
                usage.and_then(|u| u.get("cache_read_tokens")).and_then(Value::as_u64).unwrap_or(0);
            let output_tokens =
                usage.and_then(|u| u.get("output_tokens")).and_then(Value::as_u64).unwrap_or(0);
            #[allow(clippy::cast_precision_loss)]
            let cost_usd = (input_tokens as f64 * 0.15
                + cache_read_tokens as f64 * 0.0375
                + output_tokens as f64 * 0.6)
                / 1_000_000.0;
            return JudgeResult {
                text: resp.to_owned(),
                input_tokens,
                cache_read_tokens,
                output_tokens,
                cost_usd,
                latency_ms,
            };
        }
    }
    JudgeResult {
        text: stdout.trim().to_owned(),
        latency_ms,
        ..JudgeResult::default()
    }
}

#[must_use]
pub fn extract_claude_detailed(stdout: &str, latency_ms: u64) -> JudgeResult {
    if let Ok(parsed) = serde_json::from_str::<Value>(stdout.trim())
        && let Some(result) = parsed.get("result").and_then(Value::as_str)
    {
        let usage = parsed.get("usage");
        let input_tokens =
            usage.and_then(|u| u.get("input_tokens")).and_then(Value::as_u64).unwrap_or(0)
                + usage
                    .and_then(|u| u.get("cache_creation_input_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
        let cache_read_tokens = usage
            .and_then(|u| u.get("cache_read_input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output_tokens =
            usage.and_then(|u| u.get("output_tokens")).and_then(Value::as_u64).unwrap_or(0);
        #[allow(clippy::cast_precision_loss)]
        let estimated_cost_usd = (input_tokens as f64 * 1.0
            + cache_read_tokens as f64 * 0.1
            + output_tokens as f64 * 5.0)
            / 1_000_000.0;
        let cost_usd =
            parsed.get("total_cost_usd").and_then(Value::as_f64).unwrap_or(estimated_cost_usd);
        let duration_ms = parsed.get("duration_ms").and_then(Value::as_u64).unwrap_or(latency_ms);
        return JudgeResult {
            text: result.to_owned(),
            input_tokens,
            cache_read_tokens,
            output_tokens,
            cost_usd,
            latency_ms: duration_ms,
        };
    }
    JudgeResult {
        text: stdout.trim().to_owned(),
        latency_ms,
        ..JudgeResult::default()
    }
}

#[must_use]
pub fn extract_codex_detailed(stdout: &str, latency_ms: u64) -> JudgeResult {
    let mut parts = Vec::new();
    let mut input_tokens = 0u64;
    let mut cache_read_tokens = 0u64;
    let mut output_tokens = 0u64;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        match row.get("type").and_then(Value::as_str) {
            Some("item.completed") => {
                if row.get("item").and_then(|i| i.get("type")).and_then(Value::as_str)
                    == Some("agent_message")
                    && let Some(text) =
                        row.get("item").and_then(|i| i.get("text")).and_then(Value::as_str)
                {
                    parts.push(text.to_owned());
                }
            }
            Some("turn.completed") => {
                if let Some(usage) = row.get("usage") {
                    input_tokens += usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    cache_read_tokens +=
                        usage.get("cached_input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    output_tokens +=
                        usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                }
            }
            _ => {}
        }
    }

    let uncached = input_tokens.saturating_sub(cache_read_tokens);
    #[allow(clippy::cast_precision_loss)]
    let cost_usd =
        (uncached as f64 * 0.25 + cache_read_tokens as f64 * 0.025 + output_tokens as f64 * 2.0)
            / 1_000_000.0;

    JudgeResult {
        text: if parts.is_empty() {
            stdout.trim().to_owned()
        } else {
            parts.join("\n")
        },
        input_tokens,
        cache_read_tokens,
        output_tokens,
        cost_usd,
        latency_ms,
    }
}

#[must_use]
pub fn extract_opencode_response(stdout: &str) -> String {
    let mut parts = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if row.get("part").and_then(|p| p.get("type")).and_then(Value::as_str) == Some("text")
            && let Some(text) = row.get("part").and_then(|p| p.get("text")).and_then(Value::as_str)
        {
            parts.push(text.to_owned());
        } else if let Some(text) = row.get("text").and_then(Value::as_str) {
            parts.push(text.to_owned());
        }
    }
    if parts.is_empty() {
        stdout.trim().to_owned()
    } else {
        parts.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn parses_claude_json_envelope() {
        let raw = r#"{"result":"{\"action\":\"silent\"}","total_cost_usd":0.00042,"duration_ms":310,"usage":{"input_tokens":400,"cache_read_input_tokens":1200,"output_tokens":12}}"#;
        let res = extract_claude_detailed(raw, 999);
        assert_eq!(res.text, r#"{"action":"silent"}"#);
        assert_eq!(res.input_tokens, 400);
        assert_eq!(res.cache_read_tokens, 1200);
        assert_eq!(res.output_tokens, 12);
        assert_eq!(res.latency_ms, 310);
    }

    #[rstest]
    fn parses_codex_ndjson_envelope() {
        let raw = concat!(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"action\":\"silent\"}"}}"#,
            "\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":500,"cached_input_tokens":300,"output_tokens":20}}"#,
        );
        let res = extract_codex_detailed(raw, 120);
        assert_eq!(res.text, r#"{"action":"silent"}"#);
        assert_eq!(res.input_tokens, 500);
        assert_eq!(res.cache_read_tokens, 300);
        assert_eq!(res.output_tokens, 20);
    }

    #[rstest]
    fn parses_agy_json_envelope() {
        let raw = r#"{"response":"{\"action\":\"silent\"}","usage":{"input_tokens":200,"cache_read_tokens":50,"output_tokens":10}}"#;
        let res = extract_agy_detailed(raw, 80);
        assert_eq!(res.text, r#"{"action":"silent"}"#);
        assert_eq!(res.input_tokens, 200);
    }

    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn agy_receives_private_context_only_on_stdin() {
        use std::os::unix::fs::PermissionsExt;

        let exe = std::env::current_exe().unwrap();
        let tmp = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let script = tmp.path().join("agy");
        std::fs::write(
            &script,
            r#"#!/bin/sh
case "$*" in *private-canary*) exit 1 ;; esac
grep -q private-canary || exit 2
echo '{"response":"ok"}'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut config = CliJudgeConfig::from_settings_and_env("agy", None, Duration::from_secs(3));
        config.agy_bin = script.to_string_lossy().into_owned();
        let result = CliJudgeBackend::new(config)
            .run_one(ConcreteBackend::Agy, "private-canary")
            .await
            .unwrap();
        assert_eq!(result.text, "ok");
    }

    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn run_isolated_sets_recursion_guard_and_enforces_timeout() {
        let out = run_isolated(
            "sh",
            &["-c".to_owned(), "printf %s \"$ATUIN_INTERRUPT_EVALUATOR\"".to_owned()],
            Duration::from_secs(2),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out, "1");

        let err = run_isolated(
            "sh",
            &["-c".to_owned(), "sleep 5".to_owned()],
            Duration::from_millis(80),
            None,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");

        // Large stdin payload (> OS pipe buffer) must still respect the timeout even if the
        // subprocess never reads stdin.
        let big_stdin = vec![b'x'; 256 * 1024];
        let start = Instant::now();
        let err = run_isolated_with_stdin(
            "sh",
            &["-c".to_owned(), "sleep 5".to_owned()],
            Duration::from_millis(80),
            None,
            Some(&big_stdin),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(start.elapsed() < Duration::from_millis(800));
    }
}
