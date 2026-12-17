//! `[interrupt]`: background context interrupts powered by local and Hub threads + shell history.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Default cooldown between `interrupt` deliveries (4 minutes).
pub const DEFAULT_COOLDOWN_SECS: u64 = 240;

/// Default periodic sweep interval (30 seconds).
pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 30;

/// Default session idle window after which timer sweeps pause (10 minutes).
pub const DEFAULT_IDLE_WINDOW_SECS: u64 = 600;

/// Default minimum gap before re-evaluating unchanged context on `turn_complete` (10 seconds).
pub const DEFAULT_MIN_TRIGGER_GAP_SECS: u64 = 10;

/// Default maximum time a background judge subprocess is allowed to run (30 seconds).
pub const DEFAULT_JUDGE_TIMEOUT_SECS: u64 = 30;

/// Default maximum number of concurrent judge subprocesses across all sessions.
pub const DEFAULT_MAX_CONCURRENT_JUDGES: usize = 2;

/// Default maximum number of queued deliveries retained per session.
pub const DEFAULT_MAX_PENDING_DELIVERIES: usize = 8;

/// `[interrupt]`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(default)]
pub struct Interrupt {
    /// Whether Atuin Interrupt is enabled in the daemon and harness hooks.
    /// Off by default so existing users are unaffected until they opt in.
    pub enabled: bool,

    /// Which fast-model CLI judge backend to use: `"auto"`, `"claude"`, `"agy"`, `"codex"`,
    /// or `"opencode"`. `"auto"` picks the active harness first and falls back across others.
    pub judge_backend: String,

    /// Optional override for the fast judge model name. Unset uses the backend's fast default.
    pub model: Option<String>,

    /// Minimum seconds between high-signal `interrupt` deliveries in a session (default: 240s).
    /// Medium-signal `toast` deliveries are unaffected.
    pub cooldown_secs: u64,

    /// Seconds between periodic background sweeps over active sessions (default: 30s).
    pub poll_interval_secs: u64,

    /// Seconds of session inactivity before periodic timer sweeps pause (default: 600s).
    pub idle_window_secs: u64,

    /// Minimum seconds between repeated `turn_complete` evaluations with unchanged context
    /// (default: 10s).
    pub min_trigger_gap_secs: u64,

    /// Timeout in seconds for each isolated judge subprocess (default: 30s).
    pub judge_timeout_secs: u64,

    /// Maximum number of concurrent background judge subprocesses (default: 2).
    pub max_concurrent_judges: usize,

    /// Maximum number of queued deliveries buffered per session (default: 8).
    pub max_pending_deliveries: usize,
}

impl Default for Interrupt {
    fn default() -> Self {
        Self {
            enabled: false,
            judge_backend: "auto".to_owned(),
            model: None,
            cooldown_secs: DEFAULT_COOLDOWN_SECS,
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
            idle_window_secs: DEFAULT_IDLE_WINDOW_SECS,
            min_trigger_gap_secs: DEFAULT_MIN_TRIGGER_GAP_SECS,
            judge_timeout_secs: DEFAULT_JUDGE_TIMEOUT_SECS,
            max_concurrent_judges: DEFAULT_MAX_CONCURRENT_JUDGES,
            max_pending_deliveries: DEFAULT_MAX_PENDING_DELIVERIES,
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn empty_table_uses_defaults() {
        let parsed: Interrupt = toml::from_str("").unwrap();
        assert_eq!(parsed, Interrupt::default());
        assert!(!parsed.enabled);
        assert_eq!(parsed.judge_backend, "auto");
        assert_eq!(parsed.cooldown_secs, 240);
        assert_eq!(parsed.max_concurrent_judges, 2);
        assert_eq!(parsed.max_pending_deliveries, 8);
    }

    #[rstest]
    fn parses_every_field() {
        let parsed: Interrupt = toml::from_str(
            r#"
            enabled = true
            judge_backend = "claude"
            model = "haiku"
            cooldown_secs = 180
            poll_interval_secs = 45
            idle_window_secs = 900
            min_trigger_gap_secs = 15
            judge_timeout_secs = 20
            max_concurrent_judges = 4
            max_pending_deliveries = 12
            "#,
        )
        .unwrap();
        assert!(parsed.enabled);
        assert_eq!(parsed.judge_backend, "claude");
        assert_eq!(parsed.model.as_deref(), Some("haiku"));
        assert_eq!(parsed.cooldown_secs, 180);
        assert_eq!(parsed.poll_interval_secs, 45);
        assert_eq!(parsed.idle_window_secs, 900);
        assert_eq!(parsed.min_trigger_gap_secs, 15);
        assert_eq!(parsed.judge_timeout_secs, 20);
        assert_eq!(parsed.max_concurrent_judges, 4);
        assert_eq!(parsed.max_pending_deliveries, 12);
    }
}
