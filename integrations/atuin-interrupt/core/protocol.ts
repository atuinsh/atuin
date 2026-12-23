/**
 * Shared Unix Domain Socket NDJSON IPC protocol contract between the local
 * Atuin Interrupt sidecar and all harness adapters (Antigravity, OpenCode, Codex, CLI ctl).
 */

import type { CandidateBundle, EvaluatorDecision, TriggerKind } from './evaluator'

export type HarnessName = 'claude-code' | 'agy' | 'opencode' | 'codex' | 'unknown'

export type IpcOp =
  | 'health'
  | 'event'
  | 'drain'
  | 'prepare'
  | 'verdict'
  | 'control'
  | 'shutdown'

export interface IpcRequest {
  op: IpcOp
  payload?: unknown
}

export interface IpcResponse<T = unknown> {
  ok: boolean
  data?: T
  error?: string
}

export interface PendingDelivery {
  id: string
  kind: 'toast' | 'interrupt'
  text: string
  markdown: string
  threadId?: string
  createdAt: number
}

export interface SessionEventPayload {
  sessionId: string
  harness: HarnessName
  type: 'session_start' | 'prompt' | 'tool_edit' | 'tool_error' | 'turn_complete'
  cwd?: string
  text?: string
  filePath?: string
  tool?: string
  target?: string
  error?: string
  isAborted?: boolean
  /**
   * When true, the caller (e.g. OpenCode) will perform the LLM judge step
   * itself via `prepare` + `verdict` IPC calls instead of asking the sidecar to
   * spawn a CLI judge process.
   */
  externalJudge?: boolean
  /** Optional AGY project / conversation metadata for `agentapi` push delivery. */
  meta?: {
    conversationId?: string
    projectId?: string
  }
}

export interface SessionEventResponse {
  ok: true
  queuedEvaluation: boolean
  pendingCount: number
}

export interface DrainResponse {
  ok: true
  deliveries: PendingDelivery[]
}

export interface PrepareRequest {
  sessionId: string
  harness: HarnessName
  trigger: TriggerKind
  cwd?: string
}

export interface PrepareResponse {
  ok: true
  shouldJudge: boolean
  reason?: string
  judgePrompt?: string
  bundle?: CandidateBundle
  usedOctavoTools?: boolean
}

export interface VerdictRequest {
  sessionId: string
  rawOutput?: string
  decision?: EvaluatorDecision
  usedOctavoTools?: boolean
}

export interface VerdictResponse {
  ok: true
  delivery: PendingDelivery | null
  debugLog?: string
}

export interface ControlRequest {
  sessionId?: string
  action: 'on' | 'off' | 'status'
}

export interface SessionMetrics {
  evaluationsRun: number
  retrieveLatencyMs: number
  judgeCalls: number
  judgeSkipped: number
  judgeLatencyMs: number
  judgeInputTokens: number
  judgeCacheReadTokens: number
  judgeOutputTokens: number
  judgeCostUsd: number
  toastsDelivered: number
  interruptsDelivered: number
  deliveredThreadIds: string[]
}

export interface ControlResponse {
  ok: true
  enabled: boolean
  text: string
  metrics?: SessionMetrics
}

export interface HealthResponse {
  ok: true
  pid: number
  version: string
  uptimeMs: number
  atuinMode: 'local' | 'octavo' | 'disconnected'
  orgSlugs: string[]
  sessions: number
  judgeBackend: string
}
