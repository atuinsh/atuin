//! Rolling in-memory context collector for active coding-agent sessions.
//!
//! Pure data structures and synchronous mutation helpers so RPC event ingestion
//! updates session context in microseconds without ever blocking callers.

/// Maximum number of recently edited file paths retained per session.
pub const MAX_EDITED_FILES: usize = 10;

/// Maximum age (5 minutes) during which `last_error` is considered active for search prioritization.
pub const ERROR_TTL_MS: i64 = 5 * 60 * 1_000;

const MAX_PROMPT_CHARS: usize = 800;
const MAX_ANSWER_CHARS: usize = 600;
const MAX_ERROR_CHARS: usize = 800;
const MAX_TARGET_CHARS: usize = 240;

/// Most recent tool failure observed in a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentError {
    pub tool: String,
    pub target: Option<String>,
    pub message: String,
    pub at_ms: i64,
}

/// Rolling per-session context snapshot fed into candidate retrieval and the judge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentContext {
    pub cwd: String,
    pub last_prompt: Option<String>,
    pub last_answer: Option<String>,
    pub edited_files: Vec<String>,
    pub last_error: Option<RecentError>,
    pub revision: u64,
    pub last_activity_at_ms: i64,
}

impl RecentContext {
    #[must_use]
    pub fn new(cwd: impl Into<String>, now_ms: i64) -> Self {
        Self {
            cwd: cwd.into(),
            last_prompt: None,
            last_answer: None,
            edited_files: Vec::new(),
            last_error: None,
            revision: 0,
            last_activity_at_ms: now_ms,
        }
    }

    /// Record a user prompt (ignores empty/whitespace-only text).
    ///
    /// Clears any older `last_error` so a resolved/stale command failure never dominates
    /// searches for a brand-new user task.
    pub fn record_prompt(&mut self, text: &str, now_ms: i64) {
        let trimmed = strip_nul(text);
        let trimmed = trimmed.trim();
        if trimmed.is_empty() {
            return;
        }
        self.last_prompt = Some(truncate_text(trimmed, MAX_PROMPT_CHARS));
        self.last_error = None;
        self.revision = self.revision.saturating_add(1);
        self.last_activity_at_ms = now_ms;
    }

    /// Record the assistant's latest completed answer (ignores empty text).
    pub fn record_answer(&mut self, answer: &str, now_ms: i64) {
        let trimmed = strip_nul(answer);
        let trimmed = trimmed.trim();
        if trimmed.is_empty() {
            return;
        }
        self.last_answer = Some(truncate_text(trimmed, MAX_ANSWER_CHARS));
        self.revision = self.revision.saturating_add(1);
        self.last_activity_at_ms = now_ms;
    }

    /// Record a recently edited file path (MRU order, deduplicated, capped at [`MAX_EDITED_FILES`]).
    pub fn record_edited_file(&mut self, file_path: &str, now_ms: i64) {
        let cleaned = strip_nul(file_path);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            return;
        }
        self.edited_files.retain(|existing| existing != trimmed);
        self.edited_files.insert(0, trimmed.to_owned());
        self.edited_files.truncate(MAX_EDITED_FILES);
        self.revision = self.revision.saturating_add(1);
        self.last_activity_at_ms = now_ms;
    }

    /// Record a failing tool execution (ignores empty or generic exit-code-only messages).
    pub fn record_tool_error(
        &mut self,
        tool: &str,
        target: Option<&str>,
        message: &str,
        now_ms: i64,
    ) {
        let cleaned_msg = strip_nul(message);
        let trimmed = cleaned_msg.trim();
        if trimmed.is_empty() || is_generic_exit_only_error(trimmed) {
            return;
        }
        let target = target
            .map(strip_nul)
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .map(|t| truncate_text(&t, MAX_TARGET_CHARS));
        let cleaned_tool = strip_nul(tool);
        self.last_error = Some(RecentError {
            tool: cleaned_tool.trim().to_owned(),
            target,
            message: truncate_text(trimmed, MAX_ERROR_CHARS),
            at_ms: now_ms,
        });
        self.revision = self.revision.saturating_add(1);
        self.last_activity_at_ms = now_ms;
    }

    /// Return `last_error` only if it is still fresh relative to `now_ms` (within [`ERROR_TTL_MS`]).
    #[must_use]
    pub fn active_error(&self, now_ms: i64) -> Option<&RecentError> {
        let err = self.last_error.as_ref()?;
        if now_ms > 0 && err.at_ms > 0 && now_ms.saturating_sub(err.at_ms) > ERROR_TTL_MS {
            return None;
        }
        Some(err)
    }

    /// Whether the session has accumulated any searchable signal yet.
    #[must_use]
    pub fn has_signal(&self) -> bool {
        self.last_prompt.is_some() || !self.edited_files.is_empty() || self.last_error.is_some()
    }
}

/// Strip NUL bytes so strings derived from hook payloads can never poison subprocess spawns or
/// prompt serialization.
#[must_use]
pub fn strip_nul(text: &str) -> String {
    if text.contains('\0') {
        text.replace('\0', "")
    } else {
        text.to_owned()
    }
}

/// Returns true when a tool failure message carries only a bare exit status (e.g. `"Exit code 1"`,
/// `"Command exited with code 1"`, `"exit status 2"`) and no substantive error diagnostic.
#[must_use]
pub fn is_generic_exit_only_error(message: &str) -> bool {
    let lower = message.trim().to_ascii_lowercase();
    let stripped = lower.trim_end_matches(['.', '!', ';']);
    if stripped.is_empty() {
        return true;
    }
    let prefixes = [
        "exit code ",
        "command exited with code ",
        "command exited with status ",
        "exited with code ",
        "exited with status ",
        "exit status ",
        "process exited with code ",
        "process exited with status ",
    ];
    for prefix in prefixes {
        if let Some(rest) = stripped.strip_prefix(prefix)
            && !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_digit() || c == '-')
        {
            return true;
        }
    }
    false
}

/// Trim `text`, strip NUL bytes, and truncate to at most `max_chars` Unicode scalar values,
/// appending `…` when clipped.
#[must_use]
pub fn truncate_text(text: &str, max_chars: usize) -> String {
    let no_nul = strip_nul(text);
    let cleaned = no_nul.trim();
    if cleaned.chars().count() <= max_chars {
        return cleaned.to_owned();
    }
    if max_chars == 0 {
        return String::from("…");
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = cleaned.chars().take(keep).collect();
    format!("{}…", prefix.trim_end())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn truncates_long_unicode_text_cleanly() {
        assert_eq!(truncate_text("  hello  ", 10), "hello");
        assert_eq!(truncate_text("abcdef", 4), "abc…");
        assert_eq!(truncate_text("αβγδε", 3), "αβ…");
    }

    #[rstest]
    fn records_edited_files_in_mru_order_and_caps_len() {
        let mut ctx = RecentContext::new("/repo", 100);
        assert!(!ctx.has_signal());

        for i in 0..12 {
            ctx.record_edited_file(&format!("src/file_{i}.rs"), 100 + i64::from(i));
        }
        assert_eq!(ctx.edited_files.len(), MAX_EDITED_FILES);
        assert_eq!(ctx.edited_files[0], "src/file_11.rs");

        // Re-editing an older file moves it to the front without duplicating it.
        ctx.record_edited_file("src/file_5.rs", 200);
        assert_eq!(ctx.edited_files.len(), MAX_EDITED_FILES);
        assert_eq!(ctx.edited_files[0], "src/file_5.rs");
        assert_eq!(ctx.edited_files.iter().filter(|f| f.as_str() == "src/file_5.rs").count(), 1);
    }

    #[rstest]
    fn ignores_blank_inputs_without_bumping_revision() {
        let mut ctx = RecentContext::new("/repo", 10);
        ctx.record_prompt("   ", 20);
        ctx.record_answer("\n\t", 21);
        ctx.record_edited_file(" ", 22);
        ctx.record_tool_error("Bash", Some("cargo test"), "  ", 23);
        assert_eq!(ctx.revision, 0);
        assert!(!ctx.has_signal());
    }
}
