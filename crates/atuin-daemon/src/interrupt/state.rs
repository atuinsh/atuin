//! Per-session in-memory state, dedupe, 4-minute cooldown, kill switch,
//! bounded delivery queue, and trigger gating.

use std::collections::{HashMap, HashSet, VecDeque};

use atuin_client::settings::Interrupt as InterruptSettings;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::context::RecentContext;
use super::evaluator::{
    CandidateBundle, EvaluatorAction, EvaluatorDecision, TriggerKind, format_interrupt_prompt,
    format_toast_summary,
};

/// Idle sessions older than 4 hours (with no active evaluators) are evicted on sweep.
pub const SESSION_IDLE_TTL_MS: i64 = 4 * 60 * 60 * 1_000;

/// Maximum tracked sessions kept in daemon memory.
pub const MAX_SESSIONS: usize = 100;

/// Stale evaluator runs older than 180 seconds are pruned so a stuck run never wedges a session
/// while still giving a full multi-backend fallback chain (e.g. 4 x 30s) room to finish.
pub const DEFAULT_STALE_RUN_MS: i64 = 180_000;

/// Normalized harness identifier used across daemon RPCs and judge selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessName {
    ClaudeCode,
    Agy,
    Opencode,
    Codex,
    Unknown,
}

impl HarnessName {
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claude_code" => Self::ClaudeCode,
            "agy" | "antigravity" => Self::Agy,
            "opencode" => Self::Opencode,
            "codex" => Self::Codex,
            _ => Self::Unknown,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Agy => "agy",
            Self::Opencode => "opencode",
            Self::Codex => "codex",
            Self::Unknown => "unknown",
        }
    }

    /// CLI harnesses without an out-of-band UI toast surface must drop medium-signal `toast`s
    /// so prompt prefix caching is never invalidated mid-turn by FYI noise.
    #[must_use]
    pub const fn is_interrupt_only_cli(self) -> bool {
        matches!(self, Self::ClaudeCode | Self::Agy | Self::Codex | Self::Opencode)
    }
}

/// Resolved runtime configuration for the interrupt engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineConfig {
    pub poll_interval_ms: i64,
    pub cooldown_ms: i64,
    pub stale_run_ms: i64,
    pub idle_window_ms: i64,
    pub min_trigger_gap_ms: i64,
    pub judge_timeout_ms: u64,
    pub max_concurrent_judges: usize,
    pub max_pending_deliveries: usize,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self::from_settings(&InterruptSettings::default())
    }
}

impl EngineConfig {
    #[must_use]
    pub fn from_settings(settings: &InterruptSettings) -> Self {
        let nonzero_secs_to_ms = |secs: u64, fallback_ms: i64| -> i64 {
            if secs == 0 {
                return fallback_ms;
            }
            i64::try_from(secs.saturating_mul(1_000)).unwrap_or(fallback_ms)
        };
        let secs_to_ms = |secs: u64, fallback_ms: i64| -> i64 {
            i64::try_from(secs.saturating_mul(1_000)).unwrap_or(fallback_ms)
        };
        let judge_timeout_ms = settings.judge_timeout_secs.max(1).saturating_mul(1_000);
        // Keep stale-run pruning safely above a worst-case 4-backend fallback chain.
        let stale_run_ms = i64::try_from(judge_timeout_ms.saturating_mul(4).saturating_add(60_000))
            .unwrap_or(DEFAULT_STALE_RUN_MS)
            .max(DEFAULT_STALE_RUN_MS);
        Self {
            poll_interval_ms: nonzero_secs_to_ms(settings.poll_interval_secs, 30_000),
            cooldown_ms: secs_to_ms(settings.cooldown_secs, 240_000),
            stale_run_ms,
            idle_window_ms: nonzero_secs_to_ms(settings.idle_window_secs, 600_000),
            min_trigger_gap_ms: secs_to_ms(settings.min_trigger_gap_secs, 10_000),
            judge_timeout_ms,
            max_concurrent_judges: settings.max_concurrent_judges.max(1),
            max_pending_deliveries: settings.max_pending_deliveries.max(1),
        }
    }
}

/// Delivery severity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryKind {
    Toast,
    Interrupt,
    AgentMessage,
}

/// Queued delivery ready to be drained by a harness hook or external plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDelivery {
    pub id: String,
    pub kind: DeliveryKind,
    pub text: String,
    pub markdown: String,
    pub thread_id: Option<String>,
    pub created_at_ms: i64,
}

impl PendingDelivery {
    #[must_use]
    pub fn new(
        kind: DeliveryKind,
        text: String,
        thread_id: Option<String>,
        created_at_ms: i64,
    ) -> Self {
        let markdown = match kind {
            DeliveryKind::Interrupt => format!("**[Atuin Interrupt]**\n\n{text}"),
            DeliveryKind::Toast => format!("**[Atuin FYI]** {text}"),
            DeliveryKind::AgentMessage => text.clone(),
        };
        Self {
            id: Uuid::now_v7().to_string(),
            kind,
            text,
            markdown,
            thread_id,
            created_at_ms,
        }
    }
}

/// In-flight background evaluation tracked for a session.
#[derive(Debug, Clone)]
pub struct ActiveEvaluatorRun {
    pub cancellation: tokio_util::sync::CancellationToken,
    pub started_at_ms: i64,
    pub trigger: TriggerKind,
    pub used_octavo_tools: bool,
    pub prepared_bundle: Option<CandidateBundle>,
}

/// Per-session observability metrics.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionMetrics {
    pub evaluations_run: u64,
    pub retrieve_latency_ms: u64,
    pub judge_calls: u64,
    pub judge_skipped: u64,
    pub judge_latency_ms: u64,
    pub judge_input_tokens: u64,
    pub judge_cache_read_tokens: u64,
    pub judge_output_tokens: u64,
    pub judge_cost_usd: f64,
    pub toasts_delivered: u64,
    pub interrupts_delivered: u64,
    pub delivered_thread_ids: Vec<String>,
}

/// Core per-session state machine (rolling context, dedupe, cooldown, active runs).
#[derive(Debug, Clone)]
pub struct SessionState {
    pub enabled: bool,
    pub session_id: String,
    pub seen_thread_ids: HashSet<String>,
    pub last_interrupt_at_ms: Option<i64>,
    pub recent_context: RecentContext,
    pub active_evaluators: HashMap<String, ActiveEvaluatorRun>,
    pub last_evaluated_revision: Option<u64>,
    pub last_evaluated_at_ms: Option<i64>,
    pub evaluations_run: u64,
    pub toasts_delivered: u64,
    pub interrupts_delivered: u64,
}

impl SessionState {
    #[must_use]
    pub fn new(
        session_id: impl Into<String>,
        cwd: impl Into<String>,
        enabled: bool,
        now_ms: i64,
    ) -> Self {
        Self {
            enabled,
            session_id: session_id.into(),
            seen_thread_ids: HashSet::new(),
            last_interrupt_at_ms: None,
            recent_context: RecentContext::new(cwd, now_ms),
            active_evaluators: HashMap::new(),
            last_evaluated_revision: None,
            last_evaluated_at_ms: None,
            evaluations_run: 0,
            toasts_delivered: 0,
            interrupts_delivered: 0,
        }
    }

    pub fn prune_stale_evaluators(&mut self, config: &EngineConfig, now_ms: i64) {
        self.active_evaluators.retain(|_, run| {
            let live = now_ms - run.started_at_ms < config.stale_run_ms;
            if !live {
                run.cancellation.cancel();
            }
            live
        });
    }

    pub fn cancel_evaluators(&mut self) {
        for (_, run) in self.active_evaluators.drain() {
            run.cancellation.cancel();
        }
    }

    #[must_use]
    pub fn has_seen_thread(&self, thread_id: Option<&str>) -> bool {
        thread_id.is_some_and(|id| self.seen_thread_ids.contains(id.trim()))
    }

    pub fn mark_thread_seen(&mut self, thread_id: Option<&str>) {
        if let Some(id) = thread_id.map(str::trim).filter(|id| !id.is_empty()) {
            self.seen_thread_ids.insert(id.to_owned());
        }
    }

    #[must_use]
    pub fn cooldown_remaining_ms(&self, config: &EngineConfig, now_ms: i64) -> i64 {
        let Some(last) = self.last_interrupt_at_ms else {
            return 0;
        };
        (config.cooldown_ms - (now_ms - last)).max(0)
    }

    #[must_use]
    pub fn is_in_cooldown(&self, config: &EngineConfig, now_ms: i64) -> bool {
        self.cooldown_remaining_ms(config, now_ms) > 0
    }
}

/// Optional harness-specific routing metadata (e.g. Antigravity conversation/project IDs).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionMeta {
    pub conversation_id: Option<String>,
    pub project_id: Option<String>,
}

/// Full session record owned by [`super::InterruptEngine`].
#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub session_id: String,
    pub harness: HarnessName,
    pub state: SessionState,
    pub external_judge: bool,
    pub pending_deliveries: VecDeque<PendingDelivery>,
    pub metrics: SessionMetrics,
    pub last_active_at_ms: i64,
    pub meta: SessionMeta,
}

impl SessionRecord {
    #[must_use]
    pub fn new(
        session_id: impl Into<String>,
        harness: HarnessName,
        cwd: impl Into<String>,
        enabled: bool,
        external_judge: bool,
        now_ms: i64,
    ) -> Self {
        let session_id = session_id.into();
        let state = SessionState::new(session_id.clone(), cwd, enabled, now_ms);
        Self {
            session_id,
            harness,
            state,
            external_judge,
            pending_deliveries: VecDeque::new(),
            metrics: SessionMetrics::default(),
            last_active_at_ms: now_ms,
            meta: SessionMeta::default(),
        }
    }

    /// Push a delivery while enforcing the per-session pending queue cap (dropping oldest first).
    pub fn push_pending(&mut self, delivery: PendingDelivery, max_pending: usize) {
        let cap = max_pending.max(1);
        while self.pending_deliveries.len() >= cap {
            self.pending_deliveries.pop_front();
        }
        self.pending_deliveries.push_back(delivery);
    }
}

/// Gate result for [`should_run_evaluation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvaluationGate {
    Run,
    Skip(&'static str),
}

/// Decide whether a session should run a background evaluation right now.
pub fn should_run_evaluation(
    state: &mut SessionState,
    config: &EngineConfig,
    harness: HarnessName,
    trigger: TriggerKind,
    now_ms: i64,
) -> EvaluationGate {
    if !state.enabled {
        return EvaluationGate::Skip("disabled");
    }

    state.prune_stale_evaluators(config, now_ms);
    if !state.active_evaluators.is_empty() {
        return EvaluationGate::Skip("in_flight");
    }

    if !state.recent_context.has_signal() {
        return EvaluationGate::Skip("no_context");
    }

    // For interrupt-only CLI harnesses (which drop medium-signal toasts), no delivery is possible
    // during interrupt cooldown, so skip retrieval and judge execution up front.
    if harness.is_interrupt_only_cli() && state.is_in_cooldown(config, now_ms) {
        return EvaluationGate::Skip("cooldown");
    }

    if trigger == TriggerKind::Timer
        && state.recent_context.last_activity_at_ms > 0
        && now_ms - state.recent_context.last_activity_at_ms > config.idle_window_ms
    {
        return EvaluationGate::Skip("idle");
    }

    // Other sessions can publish matches while our local context stays unchanged.
    if matches!(trigger, TriggerKind::TurnComplete | TriggerKind::Timer)
        && let Some(last_at) = state.last_evaluated_at_ms
        && state.last_evaluated_revision == Some(state.recent_context.revision)
        && now_ms - last_at < config.min_trigger_gap_ms
    {
        return EvaluationGate::Skip("debounced");
    }

    EvaluationGate::Run
}

/// Returns true if `thread_id` identifies the active session (exact match, or prefix match when
/// the shorter identifier is at least 8 characters, case-insensitive).
#[must_use]
pub fn is_own_thread_id(thread_id: Option<&str>, session_id: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (thread_id, session_id) else {
        return false;
    };
    let a = a.trim().to_ascii_lowercase();
    let b = b.trim().to_ascii_lowercase();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let (shorter, longer) = if a.len() <= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    shorter.len() >= 8 && longer.starts_with(shorter.as_str())
}

/// Delivery plan produced after applying guardrails to a parsed verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryPlan {
    Silent {
        debug_log: Option<String>,
    },
    Toast {
        text: String,
    },
    Interrupt {
        text: String,
    },
}

/// Apply enablement, self-session exclusion, thread deduplication, and 4-minute interrupt cooldown
/// to a parsed [`EvaluatorDecision`], mutating session state accordingly.
///
/// `extra_ids` lists any alternate identifiers (e.g. harness-native session ID, matched child ID,
/// Hub UUID) for the same candidate thread so self-exclusion and cross-source dedupe treat them
/// identically. When `supports_toast` is false (CLI harnesses without a toast surface), a `Toast`
/// verdict degrades cleanly to `Silent` without marking the thread seen or bumping counters.
pub fn apply_evaluator_decision(
    state: &mut SessionState,
    config: &EngineConfig,
    decision: &EvaluatorDecision,
    supports_toast: bool,
    extra_ids: &[String],
    now_ms: i64,
) -> DeliveryPlan {
    if !state.enabled || decision.action == EvaluatorAction::Silent {
        return DeliveryPlan::Silent { debug_log: None };
    }

    if decision.action == EvaluatorAction::Toast && !supports_toast {
        return DeliveryPlan::Silent {
            debug_log: Some(
                "Dropped medium-signal toast for interrupt-only harness without marking seen."
                    .to_owned(),
            ),
        };
    }

    let mut all_ids: Vec<&str> = Vec::with_capacity(1 + extra_ids.len());
    if let Some(tid) = decision.thread_id.as_deref() {
        all_ids.push(tid);
    }
    for id in extra_ids {
        if !id.is_empty() {
            all_ids.push(id.as_str());
        }
    }

    if all_ids.iter().any(|id| is_own_thread_id(Some(id), Some(&state.session_id))) {
        return DeliveryPlan::Silent {
            debug_log: Some("Ignored self-session thread reference from evaluator.".to_owned()),
        };
    }

    if all_ids.iter().any(|id| state.has_seen_thread(Some(id))) {
        return DeliveryPlan::Silent {
            debug_log: Some(format!(
                "Skipped duplicate thread {}.",
                decision.thread_id.as_deref().unwrap_or("unknown")
            )),
        };
    }

    if decision.action == EvaluatorAction::Toast {
        for id in &all_ids {
            state.mark_thread_seen(Some(id));
        }
        state.toasts_delivered = state.toasts_delivered.saturating_add(1);
        return DeliveryPlan::Toast {
            text: format_toast_summary(decision),
        };
    }

    if state.is_in_cooldown(config, now_ms) {
        return DeliveryPlan::Silent {
            debug_log: Some(format!(
                "Skipped interrupt for {}: cooldown active.",
                decision.thread_id.as_deref().unwrap_or("unknown")
            )),
        };
    }

    for id in &all_ids {
        state.mark_thread_seen(Some(id));
    }
    state.last_interrupt_at_ms = Some(now_ms);
    DeliveryPlan::Interrupt {
        text: format_interrupt_prompt(decision),
    }
}

/// Render a human-readable single-session status report.
#[must_use]
pub fn format_status_report(
    state: &SessionState,
    config: &EngineConfig,
    now_ms: i64,
    queued: usize,
) -> String {
    let mode = if state.enabled {
        "on"
    } else {
        "off"
    };
    let remaining_ms = state.cooldown_remaining_ms(config, now_ms);
    let remaining_sec = (remaining_ms + 999) / 1_000;
    let cooldown_text = if remaining_sec > 0 {
        format!("{remaining_sec}s remaining")
    } else {
        "ready".to_owned()
    };
    let in_flight = if state.active_evaluators.is_empty() {
        "idle"
    } else {
        "running"
    };
    let cwd = if state.recent_context.cwd.is_empty() {
        "(unset)"
    } else {
        &state.recent_context.cwd
    };
    let edited_count = state.recent_context.edited_files.len();
    let error_text = state.recent_context.last_error.as_ref().map_or("none", |e| e.tool.as_str());

    [
        format!("Atuin interrupts: {mode}"),
        format!(
            "Background check: {in_flight} ({} run, {} toast, {} interrupt)",
            state.evaluations_run, state.toasts_delivered, state.interrupts_delivered
        ),
        format!(
            "Dedupe & cooldown: {} seen thread(s), cooldown {cooldown_text}, queued: {queued}",
            state.seen_thread_ids.len()
        ),
        format!("Context: cwd={cwd}, edited={edited_count} file(s), lastError={error_text}"),
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::interrupt::evaluator::InspectTool;

    fn interrupt_decision(id: &str) -> EvaluatorDecision {
        EvaluatorDecision {
            action: EvaluatorAction::Interrupt,
            thread_id: Some(id.to_owned()),
            author: Some("ellie".to_owned()),
            org_slug: Some("atuin".to_owned()),
            harness: Some("claude-code".to_owned()),
            timestamp: Some("2026-10-01".to_owned()),
            summary: Some("Already fixed this bug".to_owned()),
            inspect_tool: Some(InspectTool::GetThread),
        }
    }

    #[rstest]
    #[case::exact("sess-12345678", "sess-12345678", true)]
    #[case::case_insensitive("SESS-12345678", "sess-12345678", true)]
    #[case::prefix_8_chars("0199abcd", "0199abcd-1234-5678", true)]
    #[case::short_prefix_not_matched("0199abc", "0199abcd-1234-5678", false)]
    #[case::different("aaaa1111", "bbbb2222", false)]
    fn own_thread_id_detection(#[case] a: &str, #[case] b: &str, #[case] expected: bool) {
        assert_eq!(is_own_thread_id(Some(a), Some(b)), expected);
    }

    #[rstest]
    fn enforces_self_exclusion_dedupe_and_four_minute_cooldown() {
        let cfg = EngineConfig::default();
        let mut state = SessionState::new("0199self-session-id", "/repo", true, 1_000);

        // Self-exclusion blocks active session ID and its 8+ char prefix.
        assert!(matches!(
            apply_evaluator_decision(
                &mut state,
                &cfg,
                &interrupt_decision("0199self-session-id"),
                true,
                &[],
                1_000
            ),
            DeliveryPlan::Silent { .. }
        ));
        assert!(matches!(
            apply_evaluator_decision(
                &mut state,
                &cfg,
                &interrupt_decision("0199self"),
                true,
                &[],
                1_000
            ),
            DeliveryPlan::Silent { .. }
        ));
        // Self-exclusion also catches a Hub UUID whose native extra_id matches the active session.
        assert!(matches!(
            apply_evaluator_decision(
                &mut state,
                &cfg,
                &interrupt_decision("0199hub-uuid-different"),
                true,
                &["0199self-session-id".to_owned()],
                1_000
            ),
            DeliveryPlan::Silent { .. }
        ));

        // First real interrupt succeeds and marks both primary and extra IDs seen.
        assert!(matches!(
            apply_evaluator_decision(
                &mut state,
                &cfg,
                &interrupt_decision("thread-A"),
                true,
                &["native-A".to_owned()],
                10_000
            ),
            DeliveryPlan::Interrupt { .. }
        ));

        // Duplicate thread is rejected by either primary or alternate ID even after cooldown.
        assert!(matches!(
            apply_evaluator_decision(
                &mut state,
                &cfg,
                &interrupt_decision("thread-A"),
                true,
                &[],
                500_000
            ),
            DeliveryPlan::Silent { .. }
        ));
        assert!(matches!(
            apply_evaluator_decision(
                &mut state,
                &cfg,
                &interrupt_decision("native-A"),
                true,
                &[],
                500_000
            ),
            DeliveryPlan::Silent { .. }
        ));

        // Different thread within 4-minute cooldown is suppressed.
        assert!(matches!(
            apply_evaluator_decision(
                &mut state,
                &cfg,
                &interrupt_decision("thread-B"),
                true,
                &[],
                10_000 + 239_999
            ),
            DeliveryPlan::Silent { .. }
        ));

        // Toast on interrupt-only harness (supports_toast=false) degrades to Silent without
        // marking seen or bumping toasts_delivered.
        let toast = EvaluatorDecision {
            action: EvaluatorAction::Toast,
            thread_id: Some("thread-toast".to_owned()),
            ..interrupt_decision("thread-toast")
        };
        assert!(matches!(
            apply_evaluator_decision(&mut state, &cfg, &toast, false, &[], 10_000 + 60_000),
            DeliveryPlan::Silent { .. }
        ));
        assert_eq!(state.toasts_delivered, 0);
        assert!(!state.has_seen_thread(Some("thread-toast")));

        // Toast on toast-supporting harness is NOT blocked by interrupt cooldown.
        assert!(matches!(
            apply_evaluator_decision(&mut state, &cfg, &toast, true, &[], 10_000 + 60_000),
            DeliveryPlan::Toast { .. }
        ));
        assert_eq!(state.toasts_delivered, 1);

        // After 4-minute cooldown, a new interrupt thread is allowed.
        assert!(matches!(
            apply_evaluator_decision(
                &mut state,
                &cfg,
                &interrupt_decision("thread-B"),
                true,
                &[],
                10_000 + 240_000
            ),
            DeliveryPlan::Interrupt { .. }
        ));
    }

    #[rstest]
    fn trigger_gating_respects_kill_switch_idle_cooldown_and_debounce() {
        let cfg = EngineConfig::default();
        let mut state = SessionState::new("s1", "/repo", false, 0);
        assert_eq!(
            should_run_evaluation(
                &mut state,
                &cfg,
                HarnessName::ClaudeCode,
                TriggerKind::TurnComplete,
                1_000
            ),
            EvaluationGate::Skip("disabled")
        );

        state.enabled = true;
        assert_eq!(
            should_run_evaluation(
                &mut state,
                &cfg,
                HarnessName::ClaudeCode,
                TriggerKind::TurnComplete,
                1_000
            ),
            EvaluationGate::Skip("no_context")
        );

        state.recent_context.record_prompt("fix daemon crash", 1_000);
        assert_eq!(
            should_run_evaluation(
                &mut state,
                &cfg,
                HarnessName::ClaudeCode,
                TriggerKind::TurnComplete,
                1_000
            ),
            EvaluationGate::Run
        );

        // Debounce unchanged revision on TurnComplete within 10s.
        state.last_evaluated_revision = Some(state.recent_context.revision);
        state.last_evaluated_at_ms = Some(1_000);
        assert_eq!(
            should_run_evaluation(
                &mut state,
                &cfg,
                HarnessName::ClaudeCode,
                TriggerKind::TurnComplete,
                5_000
            ),
            EvaluationGate::Skip("debounced")
        );
        // A later sweep can find new matches for the same revision.
        assert_eq!(
            should_run_evaluation(
                &mut state,
                &cfg,
                HarnessName::ClaudeCode,
                TriggerKind::Timer,
                35_000
            ),
            EvaluationGate::Run
        );
        // ToolError bypasses TurnComplete debounce.
        assert_eq!(
            should_run_evaluation(
                &mut state,
                &cfg,
                HarnessName::ClaudeCode,
                TriggerKind::ToolError,
                5_000
            ),
            EvaluationGate::Run
        );
        // Interrupt-only CLI harnesses skip evaluations during cooldown; toast-capable harnesses run.
        state.last_interrupt_at_ms = Some(10_000);
        assert_eq!(
            should_run_evaluation(
                &mut state,
                &cfg,
                HarnessName::ClaudeCode,
                TriggerKind::ToolError,
                20_000
            ),
            EvaluationGate::Skip("cooldown")
        );
        assert_eq!(
            should_run_evaluation(
                &mut state,
                &cfg,
                HarnessName::Opencode,
                TriggerKind::ToolError,
                20_000
            ),
            EvaluationGate::Skip("cooldown")
        );
        state.last_interrupt_at_ms = None;
        // Timer pauses after idle_window_ms (10 min).
        state.recent_context.record_edited_file("src/main.rs", 2_000);
        assert_eq!(
            should_run_evaluation(
                &mut state,
                &cfg,
                HarnessName::ClaudeCode,
                TriggerKind::Timer,
                2_000 + cfg.idle_window_ms + 1
            ),
            EvaluationGate::Skip("idle")
        );
    }

    #[rstest]
    fn bounded_pending_queue_evicts_oldest() {
        let mut rec = SessionRecord::new("s1", HarnessName::Codex, "/repo", true, false, 0);
        for i in 0..5 {
            rec.push_pending(
                PendingDelivery::new(DeliveryKind::Interrupt, format!("msg-{i}"), None, i),
                3,
            );
        }
        let texts: Vec<_> = rec.pending_deliveries.iter().map(|d| d.text.as_str()).collect();
        assert_eq!(texts, vec!["msg-2", "msg-3", "msg-4"]);
    }
}
