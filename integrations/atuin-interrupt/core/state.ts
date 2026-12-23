/**
 * Per-session in-memory state, dedupe, cooldown, trigger gating, and
 * Esc/Stop refusal detection for the Atuin Interrupt mod.
 */

import { createRecentContext, hasSignal, type RecentContext } from './context'
import {
  countsTowardToolBudget,
  formatInterruptPrompt,
  formatToastSummary,
  isAtuinReadOnlyTool,
  isOctavoThreadTool,
  type EvaluatorDecision,
  type TriggerKind,
} from './evaluator'

export interface ModConfig {
  pollIntervalMs: number
  cooldownMs: number
  maxToolCalls: number
  staleRunMs: number
  idleWindowMs: number
  minTriggerGapMs: number
}

export const DEFAULT_CONFIG: ModConfig = {
  pollIntervalMs: 30_000,
  cooldownMs: 240_000, // 4 minutes (within the 3–5 min spec window)
  maxToolCalls: 4,
  staleRunMs: 90_000,
  idleWindowMs: 600_000, // pause timer polls after 10 min of session inactivity
  minTriggerGapMs: 10_000,
}

export interface ActiveEvaluatorRun {
  startedAt: number
  trigger: TriggerKind
  toolCalls: number
  usedOctavoTools: boolean
}

export interface SessionState {
  enabled: boolean
  sessionId: string | null
  orgSlugs: string[]
  orgSlugsChecked: boolean
  evaluatorSubagentType: string | null
  seenThreadIds: Set<string>
  lastInterruptAt: number | null
  pendingText: string | null
  recentContext: RecentContext
  activeEvaluators: Map<string, ActiveEvaluatorRun>
  ownedEvaluatorIds: Set<string>
  lastEvaluatedRevision: number
  lastEvaluatedAt: number | null
  evaluationsRun: number
  toastsDelivered: number
  interruptsDelivered: number
}

export function resolveConfig(
  options?: Readonly<Record<string, string | number | boolean | readonly string[]>>,
): ModConfig {
  const readPositiveInt = (key: string, fallback: number): number => {
    const raw = options?.[key]
    if (typeof raw === 'number' && Number.isFinite(raw) && raw > 0) {
      return Math.floor(raw)
    }
    return fallback
  }

  return {
    pollIntervalMs: readPositiveInt('pollIntervalMs', DEFAULT_CONFIG.pollIntervalMs),
    cooldownMs: readPositiveInt('cooldownMs', DEFAULT_CONFIG.cooldownMs),
    maxToolCalls: readPositiveInt('maxToolCalls', DEFAULT_CONFIG.maxToolCalls),
    staleRunMs: readPositiveInt('staleRunMs', DEFAULT_CONFIG.staleRunMs),
    idleWindowMs: readPositiveInt('idleWindowMs', DEFAULT_CONFIG.idleWindowMs),
    minTriggerGapMs: readPositiveInt('minTriggerGapMs', DEFAULT_CONFIG.minTriggerGapMs),
  }
}

export function createSessionState(cwd = '', now = 0): SessionState {
  return {
    enabled: true,
    sessionId: null,
    orgSlugs: [],
    orgSlugsChecked: false,
    evaluatorSubagentType: null,
    seenThreadIds: new Set<string>(),
    lastInterruptAt: null,
    pendingText: null,
    recentContext: createRecentContext(cwd, now),
    activeEvaluators: new Map<string, ActiveEvaluatorRun>(),
    ownedEvaluatorIds: new Set<string>(),
    lastEvaluatedRevision: -1,
    lastEvaluatedAt: null,
    evaluationsRun: 0,
    toastsDelivered: 0,
    interruptsDelivered: 0,
  }
}

export function pruneStaleEvaluators(state: SessionState, config: ModConfig, now: number): void {
  for (const [agentId, run] of state.activeEvaluators.entries()) {
    if (now - run.startedAt >= config.staleRunMs) {
      state.activeEvaluators.delete(agentId)
    }
  }
}

export function shouldRunEvaluation(
  state: SessionState,
  config: ModConfig,
  trigger: TriggerKind,
  now: number,
): { run: true } | { run: false; reason: string } {
  if (!state.enabled) {
    return { run: false, reason: 'disabled' }
  }

  pruneStaleEvaluators(state, config, now)
  if (state.activeEvaluators.size > 0) {
    return { run: false, reason: 'in_flight' }
  }

  if (!hasSignal(state.recentContext)) {
    return { run: false, reason: 'no_context' }
  }

  if (trigger === 'timer') {
    if (
      state.recentContext.lastActivityAt > 0 &&
      now - state.recentContext.lastActivityAt > config.idleWindowMs
    ) {
      return { run: false, reason: 'idle' }
    }
    return { run: true }
  }

  if (
    trigger === 'turn_complete' &&
    state.lastEvaluatedAt !== null &&
    state.recentContext.revision === state.lastEvaluatedRevision &&
    now - state.lastEvaluatedAt < config.minTriggerGapMs
  ) {
    return { run: false, reason: 'debounced' }
  }

  return { run: true }
}

/**
 * Returns true if `threadId` identifies the active session (exact match, or
 * prefix match when the shorter identifier is at least 8 characters).
 */
export function isOwnThreadId(threadId: string | undefined, sessionId: string | null): boolean {
  if (!threadId || !sessionId) return false
  const a = threadId.trim().toLowerCase()
  const b = sessionId.trim().toLowerCase()
  if (!a || !b) return false
  if (a === b) return true
  const shorter = a.length <= b.length ? a : b
  const longer = a.length <= b.length ? b : a
  return shorter.length >= 8 && longer.startsWith(shorter)
}

export function hasSeenThread(state: SessionState, threadId: string | undefined): boolean {
  if (!threadId) return false
  return state.seenThreadIds.has(threadId.trim())
}

export function markThreadSeen(state: SessionState, threadId: string | undefined): void {
  if (!threadId) return
  const normalized = threadId.trim()
  if (normalized) state.seenThreadIds.add(normalized)
}

export function cooldownRemainingMs(state: SessionState, config: ModConfig, now: number): number {
  if (state.lastInterruptAt === null) return 0
  const elapsed = now - state.lastInterruptAt
  return Math.max(0, config.cooldownMs - elapsed)
}

export function isInCooldown(state: SessionState, config: ModConfig, now: number): boolean {
  return cooldownRemainingMs(state, config, now) > 0
}

export function isRetryableDropReason(reason: string): boolean {
  const lower = reason.toLowerCase()
  return (
    lower.includes('the session was stopped') ||
    lower.includes('removed from the queue')
  )
}

export type ToolCheckVerdict =
  | { kind: 'passthrough' }
  | { kind: 'deny'; reason: string }
  | { kind: 'allow_if_not_denied' }

/**
 * Decides how `tool.check` should handle a call for an evaluator subagent:
 * passes through non-evaluator calls, denies non-Atuin tools, enforces the
 * per-check MCP call cap, and promotes `ask` -> `allow` for read-only Atuin tools.
 */
export function decideEvaluatorToolCheck(
  state: SessionState,
  config: ModConfig,
  agentId: string | undefined,
  tool: string,
): ToolCheckVerdict {
  if (!agentId) return { kind: 'passthrough' }
  const run = state.activeEvaluators.get(agentId)
  if (!run) return { kind: 'passthrough' }

  if (!isAtuinReadOnlyTool(tool)) {
    return {
      kind: 'deny',
      reason: 'Atuin background evaluator may only call read-only Atuin MCP tools.',
    }
  }

  if (countsTowardToolBudget(tool)) {
    if (run.toolCalls >= config.maxToolCalls) {
      return {
        kind: 'deny',
        reason: `Tool call budget exhausted (max ${config.maxToolCalls}). Return your strict JSON verdict now.`,
      }
    }
    run.toolCalls += 1
    if (isOctavoThreadTool(tool)) {
      run.usedOctavoTools = true
    }
  }

  return { kind: 'allow_if_not_denied' }
}

export type DeliveryPlan =
  | { kind: 'silent'; debugLog?: string }
  | { kind: 'toast'; text: string }
  | { kind: 'interrupt'; text: string }

/**
 * Applies session enablement, self-session exclusion, thread dedupe, and
 * interrupt cooldown to a parsed evaluator verdict, updating state accordingly.
 */
export function applyEvaluatorDecision(
  state: SessionState,
  config: ModConfig,
  decision: EvaluatorDecision,
  now: number,
): DeliveryPlan {
  if (!state.enabled || decision.action === 'silent') {
    return { kind: 'silent' }
  }

  if (isOwnThreadId(decision.threadId, state.sessionId)) {
    return { kind: 'silent', debugLog: 'Ignored self-session thread reference from evaluator.' }
  }

  if (hasSeenThread(state, decision.threadId)) {
    return { kind: 'silent', debugLog: `Skipped duplicate thread ${decision.threadId}.` }
  }

  if (decision.action === 'toast') {
    markThreadSeen(state, decision.threadId)
    state.toastsDelivered += 1
    return { kind: 'toast', text: formatToastSummary(decision) }
  }

  if (isInCooldown(state, config, now)) {
    return {
      kind: 'silent',
      debugLog: `Skipped interrupt for ${decision.threadId}: cooldown active.`,
    }
  }

  markThreadSeen(state, decision.threadId)
  state.lastInterruptAt = now
  return { kind: 'interrupt', text: formatInterruptPrompt(decision) }
}

export function formatStatusReport(state: SessionState, config: ModConfig, now: number): string {
  const mode = state.enabled ? 'on' : 'off'
  const remainingSec = Math.ceil(cooldownRemainingMs(state, config, now) / 1000)
  const cooldownText = remainingSec > 0 ? `${remainingSec}s remaining` : 'ready'
  const inFlight = state.activeEvaluators.size > 0 ? 'running' : 'idle'
  const pending = state.pendingText !== null ? '1 queued for retry' : 'none'
  const editedCount = state.recentContext.editedFiles.length
  const errorText = state.recentContext.lastError ? state.recentContext.lastError.tool : 'none'

  return [
    `Atuin interrupts: ${mode}`,
    `Background check: ${inFlight} (${state.evaluationsRun} run, ${state.toastsDelivered} toast, ${state.interruptsDelivered} interrupt)`,
    `Dedupe & cooldown: ${state.seenThreadIds.size} seen thread(s), cooldown ${cooldownText}, retry buffer: ${pending}`,
    `Context: cwd=${state.recentContext.cwd || '(unset)'}, edited=${editedCount} file(s), lastError=${errorText}`,
  ].join('\n')
}
