/**
 * Shared multi-session sidecar orchestrator.
 *
 * Owns per-session `SessionState` (rolling context, dedupe, cooldown, kill
 * switch, pending delivery queue), persistent Atuin MCP candidate retrieval,
 * background judge execution, optional AGY App `agentapi send-message` push,
 * and 30-second periodic sweeps.
 */

import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'

import { recordAnswer, recordEditedFile, recordPrompt, recordToolError } from '../core/context'
import {
  buildJudgePrompt,
  parseEvaluatorDecision,
  type CandidateBundle,
  type TriggerKind,
} from '../core/evaluator'
import type {
  ControlRequest,
  ControlResponse,
  DrainResponse,
  HarnessName,
  PendingDelivery,
  PrepareRequest,
  PrepareResponse,
  SessionEventPayload,
  SessionEventResponse,
  SessionMetrics,
  VerdictRequest,
  VerdictResponse,
} from '../core/protocol'
import {
  applyEvaluatorDecision,
  createSessionState,
  DEFAULT_CONFIG,
  formatStatusReport,
  shouldRunEvaluation,
  type ModConfig,
  type SessionState,
} from '../core/state'

import type { JudgeBackend } from './judge'
import type { AtuinMcpClient } from './mcp-client'
import { retrieveCandidates } from './retrieve'

const SESSION_IDLE_TTL_MS = 4 * 60 * 60 * 1000 // 4 hours
const MAX_SESSIONS = 100

export interface SessionRecord {
  sessionId: string
  harness: HarnessName
  state: SessionState
  externalJudge: boolean
  pendingDeliveries: PendingDelivery[]
  metrics: SessionMetrics
  lastActiveAt: number
  meta?: {
    conversationId?: string
    projectId?: string
  }
}

export interface AgentApiPusher {
  push(conversationId: string, text: string): Promise<boolean>
}

export function createAgentApiPusher(agentapiBin = 'agentapi'): AgentApiPusher {
  return {
    push(conversationId: string, text: string): Promise<boolean> {
      return new Promise(resolve => {
        // Only attempt proactive push when running inside Antigravity App's managed
        // sidecar environment (where ANTIGRAVITY_LS_ADDRESS is populated).
        if (!process.env.ANTIGRAVITY_LS_ADDRESS) {
          resolve(false)
          return
        }
        try {
          const child = spawn(
            agentapiBin,
            ['send-message', '--title', 'Atuin Interrupt', conversationId, text],
            { stdio: 'ignore', env: { ...process.env, ATUIN_INTERRUPT_EVALUATOR: '1' } },
          )
          const timer = setTimeout(() => {
            try {
              child.kill('SIGKILL')
            } catch {
              // ignore
            }
            resolve(false)
          }, 5_000)
          timer.unref?.()
          child.on('error', () => {
            clearTimeout(timer)
            resolve(false)
          })
          child.on('close', code => {
            clearTimeout(timer)
            resolve(code === 0)
          })
        } catch {
          resolve(false)
        }
      })
    },
  }
}

export interface SidecarEngineOptions {
  mcp: AtuinMcpClient
  judge: JudgeBackend
  config?: Partial<ModConfig>
  now?: () => number
  pusher?: AgentApiPusher
  retriever?: (args: {
    client: AtuinMcpClient
    context: SessionState['recentContext']
    sessionId: string | null
    seenThreadIds: ReadonlySet<string>
  }) => Promise<{ bundle: CandidateBundle; usedOctavoTools: boolean }>
}

export class SidecarEngine {
  readonly #mcp: AtuinMcpClient
  readonly #judge: JudgeBackend
  readonly #config: ModConfig
  readonly #now: () => number
  readonly #pusher: AgentApiPusher
  readonly #retriever: NonNullable<SidecarEngineOptions['retriever']>
  readonly #sessions = new Map<string, SessionRecord>()
  #globalEnabled = true
  #sweepTimer: ReturnType<typeof setInterval> | null = null

  constructor(options: SidecarEngineOptions) {
    this.#mcp = options.mcp
    this.#judge = options.judge
    this.#config = { ...DEFAULT_CONFIG, ...options.config }
    this.#now = options.now ?? (() => Date.now())
    this.#pusher = options.pusher ?? createAgentApiPusher()
    this.#retriever = options.retriever ?? retrieveCandidates
  }

  get sessionCount(): number {
    return this.#sessions.size
  }

  get judgeName(): string {
    return this.#judge.name
  }

  startSweep(): void {
    if (this.#sweepTimer) return
    this.#sweepTimer = setInterval(() => {
      this.#evictIdleSessions(this.#now())
      for (const rec of this.#sessions.values()) {
        if (!rec.externalJudge) {
          void this.#runInternalEvaluation(rec, 'timer')
        }
      }
    }, this.#config.pollIntervalMs)
    this.#sweepTimer.unref?.()
  }

  #evictIdleSessions(now: number): void {
    for (const [id, rec] of this.#sessions.entries()) {
      if (now - rec.lastActiveAt > SESSION_IDLE_TTL_MS && rec.state.activeEvaluators.size === 0) {
        this.#sessions.delete(id)
      }
    }
    if (this.#sessions.size > MAX_SESSIONS) {
      const oldest = Array.from(this.#sessions.values())
        .filter(r => r.state.activeEvaluators.size === 0)
        .sort((a, b) => a.lastActiveAt - b.lastActiveAt)
      while (this.#sessions.size > MAX_SESSIONS && oldest.length > 0) {
        const drop = oldest.shift()
        if (drop) this.#sessions.delete(drop.sessionId)
      }
    }
  }

  stopSweep(): void {
    if (this.#sweepTimer) {
      clearInterval(this.#sweepTimer)
      this.#sweepTimer = null
    }
  }

  #getOrCreate(
    sessionId: string,
    harness: HarnessName,
    cwd?: string,
    externalJudge = false,
  ): SessionRecord {
    const now = this.#now()
    let rec = this.#sessions.get(sessionId)
    if (!rec) {
      const state = createSessionState(cwd ?? '', now)
      state.sessionId = sessionId
      state.enabled = this.#globalEnabled
      rec = {
        sessionId,
        harness,
        state,
        externalJudge,
        pendingDeliveries: [],
        lastActiveAt: now,
        metrics: {
          evaluationsRun: 0,
          retrieveLatencyMs: 0,
          judgeCalls: 0,
          judgeSkipped: 0,
          judgeLatencyMs: 0,
          judgeInputTokens: 0,
          judgeCacheReadTokens: 0,
          judgeOutputTokens: 0,
          judgeCostUsd: 0,
          toastsDelivered: 0,
          interruptsDelivered: 0,
          deliveredThreadIds: [],
        },
      }
      this.#sessions.set(sessionId, rec)
      if (this.#sessions.size > MAX_SESSIONS) {
        this.#evictIdleSessions(now)
      }
    } else {
      rec.lastActiveAt = now
      if (cwd) rec.state.recentContext.cwd = cwd
      if (externalJudge) rec.externalJudge = true
    }
    return rec
  }

  handleEvent(payload: SessionEventPayload): SessionEventResponse {
    const now = this.#now()
    const rec = this.#getOrCreate(
      payload.sessionId,
      payload.harness,
      payload.cwd,
      payload.externalJudge === true,
    )
    if (payload.meta) {
      rec.meta = { ...rec.meta, ...payload.meta }
    }

    let trigger: TriggerKind | null = null

    switch (payload.type) {
      case 'session_start':
        if (payload.cwd) rec.state.recentContext.cwd = payload.cwd
        break
      case 'prompt':
        if (payload.text && !payload.text.startsWith('[ATUIN INTERRUPT]')) {
          recordPrompt(rec.state.recentContext, payload.text, now)
          trigger = 'turn_complete'
        }
        break
      case 'tool_edit':
        if (payload.filePath) {
          recordEditedFile(rec.state.recentContext, payload.filePath, now)
        }
        break
      case 'tool_error':
        if (payload.tool && payload.error) {
          recordToolError(rec.state.recentContext, payload.tool, payload.target, payload.error, now)
          trigger = 'tool_error'
        }
        break
      case 'turn_complete':
        if (payload.text) {
          recordAnswer(rec.state.recentContext, payload.text, now)
        }
        if (!payload.isAborted) {
          trigger = 'turn_complete'
        }
        break
    }

    let queuedEvaluation = false
    if (trigger && !rec.externalJudge) {
      const gate = shouldRunEvaluation(rec.state, this.#config, trigger, now)
      if (gate.run) {
        queuedEvaluation = true
        // Fire-and-forget: never block the HTTP caller!
        void this.#runInternalEvaluation(rec, trigger)
      }
    }

    return {
      ok: true,
      queuedEvaluation,
      pendingCount: rec.pendingDeliveries.length,
    }
  }

  drain(sessionId: string): DrainResponse {
    const rec = this.#sessions.get(sessionId)
    if (!rec || rec.pendingDeliveries.length === 0) {
      return { ok: true, deliveries: [] }
    }
    const deliveries = rec.pendingDeliveries.splice(0, rec.pendingDeliveries.length)
    return { ok: true, deliveries }
  }

  async prepare(req: PrepareRequest): Promise<PrepareResponse> {
    const now = this.#now()
    const rec = this.#getOrCreate(req.sessionId, req.harness, req.cwd, true)
    const gate = shouldRunEvaluation(rec.state, this.#config, req.trigger, now)
    if (!gate.run) {
      return { ok: true, shouldJudge: false, reason: gate.reason }
    }

    const evalId = `ext-${randomUUID().slice(0, 8)}`
    rec.state.activeEvaluators.set(evalId, {
      startedAt: now,
      trigger: req.trigger,
      toolCalls: 0,
      usedOctavoTools: false,
    })

    try {
      const { bundle, usedOctavoTools } = await this.#retriever({
        client: this.#mcp,
        context: rec.state.recentContext,
        sessionId: rec.sessionId,
        seenThreadIds: rec.state.seenThreadIds,
      })

      rec.state.lastEvaluatedRevision = rec.state.recentContext.revision
      rec.state.lastEvaluatedAt = now
      rec.state.evaluationsRun += 1

      if (bundle.threads.length === 0 && bundle.history.length === 0) {
        rec.state.activeEvaluators.delete(evalId)
        return { ok: true, shouldJudge: false, reason: 'no_candidates', bundle, usedOctavoTools }
      }

      const run = rec.state.activeEvaluators.get(evalId)
      if (run) run.usedOctavoTools = usedOctavoTools

      const judgePrompt = buildJudgePrompt(
        {
          trigger: req.trigger,
          sessionId: rec.sessionId,
          orgSlugs: this.#mcp.orgSlugs,
          seenThreadIds: rec.state.seenThreadIds,
          context: rec.state.recentContext,
        },
        bundle,
      )

      return {
        ok: true,
        shouldJudge: true,
        judgePrompt,
        bundle,
        usedOctavoTools,
      }
    } catch (err) {
      rec.state.activeEvaluators.delete(evalId)
      const message = err instanceof Error ? err.message : String(err)
      return { ok: true, shouldJudge: false, reason: `retrieve_error: ${message}` }
    }
  }

  recordVerdict(req: VerdictRequest): VerdictResponse {
    const now = this.#now()
    const rec = this.#sessions.get(req.sessionId)
    if (!rec) {
      return { ok: true, delivery: null, debugLog: 'unknown session' }
    }

    // Clear external evaluator in-flight entries
    let inferredOctavo = req.usedOctavoTools === true
    for (const [id, run] of rec.state.activeEvaluators.entries()) {
      if (id.startsWith('ext-')) {
        if (run.usedOctavoTools) inferredOctavo = true
        rec.state.activeEvaluators.delete(id)
      }
    }

    const parsed = req.decision ?? parseEvaluatorDecision(req.rawOutput ?? '')
    const decision =
      parsed.action !== 'silent' && inferredOctavo && !parsed.inspectTool
        ? { ...parsed, inspectTool: 'get_thread' as const }
        : parsed

    const plan = applyEvaluatorDecision(rec.state, this.#config, decision, now)
    if (plan.kind === 'silent') {
      return { ok: true, delivery: null, ...(plan.debugLog ? { debugLog: plan.debugLog } : {}) }
    }

    if (plan.kind === 'interrupt') {
      rec.state.interruptsDelivered += 1
    }

    const delivery = this.#makeDelivery(plan.kind, plan.text, decision.threadId, now)
    return { ok: true, delivery }
  }

  control(req: ControlRequest): ControlResponse {
    const now = this.#now()
    const target = req.sessionId ? this.#sessions.get(req.sessionId) : undefined

    if (req.action === 'off') {
      if (target) {
        target.state.enabled = false
        target.pendingDeliveries = []
      } else {
        this.#globalEnabled = false
        for (const rec of this.#sessions.values()) {
          rec.state.enabled = false
          rec.pendingDeliveries = []
        }
      }
      return {
        ok: true,
        enabled: false,
        text: target
          ? `Atuin background interrupts turned OFF for session ${target.sessionId}.`
          : 'Atuin background interrupts turned OFF globally.',
      }
    }

    if (req.action === 'on') {
      if (target) {
        target.state.enabled = true
      } else {
        this.#globalEnabled = true
        for (const rec of this.#sessions.values()) {
          rec.state.enabled = true
        }
      }
      return {
        ok: true,
        enabled: true,
        text: target
          ? `Atuin background interrupts turned ON for session ${target.sessionId}.`
          : 'Atuin background interrupts turned ON globally.',
      }
    }

    if (target) {
      const report = formatStatusReport(target.state, this.#config, now)
      return {
        ok: true,
        enabled: target.state.enabled,
        text: `${report}\nSidecar: atuin=${this.#mcp.mode}, orgs=${this.#mcp.orgSlugs.join(',') || '(local)'}, queued=${target.pendingDeliveries.length}`,
        metrics: {
          ...target.metrics,
          evaluationsRun: target.state.evaluationsRun,
          toastsDelivered: target.state.toastsDelivered,
          interruptsDelivered: target.state.interruptsDelivered,
          deliveredThreadIds: [...target.metrics.deliveredThreadIds],
        },
      }
    }

    const lines = [
      `Atuin interrupts (sidecar): ${this.#globalEnabled ? 'on' : 'off'}`,
      `Atuin MCP: ${this.#mcp.mode} (orgs: ${this.#mcp.orgSlugs.join(', ') || 'local-only'})`,
      `Active sessions: ${this.#sessions.size}`,
    ]
    for (const rec of this.#sessions.values()) {
      lines.push(
        `  - ${rec.sessionId} [${rec.harness}]: ${rec.state.enabled ? 'on' : 'off'}, ${rec.state.evaluationsRun} run, ${rec.state.toastsDelivered} toast, ${rec.state.interruptsDelivered} interrupt, queued=${rec.pendingDeliveries.length}`,
      )
    }
    return {
      ok: true,
      enabled: this.#globalEnabled,
      text: lines.join('\n'),
    }
  }

  #makeDelivery(
    kind: 'toast' | 'interrupt',
    text: string,
    threadId: string | undefined,
    now: number,
  ): PendingDelivery {
    const markdown =
      kind === 'interrupt'
        ? `**[Atuin Interrupt]**\n\n${text}`
        : `**[Atuin FYI]** ${text}`
    return {
      id: randomUUID(),
      kind,
      text,
      markdown,
      ...(threadId ? { threadId } : {}),
      createdAt: now,
    }
  }

  async #runInternalEvaluation(rec: SessionRecord, trigger: TriggerKind): Promise<void> {
    const now = this.#now()
    const gate = shouldRunEvaluation(rec.state, this.#config, trigger, now)
    if (!gate.run) return

    const evalId = `int-${randomUUID().slice(0, 8)}`
    rec.state.activeEvaluators.set(evalId, {
      startedAt: now,
      trigger,
      toolCalls: 0,
      usedOctavoTools: false,
    })

    try {
      const r0 = performance.now()
      const { bundle, usedOctavoTools } = await this.#retriever({
        client: this.#mcp,
        context: rec.state.recentContext,
        sessionId: rec.sessionId,
        seenThreadIds: rec.state.seenThreadIds,
      })
      rec.metrics.retrieveLatencyMs += Math.round(performance.now() - r0)

      rec.state.lastEvaluatedRevision = rec.state.recentContext.revision
      rec.state.lastEvaluatedAt = now
      rec.state.evaluationsRun += 1

      // Fast path: zero candidates -> zero LLM tokens spent!
      if (bundle.threads.length === 0 && bundle.history.length === 0) {
        rec.metrics.judgeSkipped += 1
        return
      }

      const judgePrompt = buildJudgePrompt(
        {
          trigger,
          sessionId: rec.sessionId,
          orgSlugs: this.#mcp.orgSlugs,
          seenThreadIds: rec.state.seenThreadIds,
          context: rec.state.recentContext,
        },
        bundle,
      )

      const j0 = performance.now()
      let rawOutput: string
      if (this.#judge.judgeDetailed) {
        const detailed = await this.#judge.judgeDetailed(judgePrompt, rec.harness)
        rawOutput = detailed.text
        rec.metrics.judgeCalls += 1
        rec.metrics.judgeLatencyMs += detailed.latencyMs
        rec.metrics.judgeInputTokens += detailed.inputTokens
        rec.metrics.judgeCacheReadTokens += detailed.cacheReadTokens
        rec.metrics.judgeOutputTokens += detailed.outputTokens
        rec.metrics.judgeCostUsd += detailed.costUsd
      } else {
        rawOutput = await this.#judge.judge(judgePrompt, rec.harness)
        rec.metrics.judgeCalls += 1
        rec.metrics.judgeLatencyMs += Math.round(performance.now() - j0)
      }

      const parsed = parseEvaluatorDecision(rawOutput)
      const decision =
        parsed.action !== 'silent' && usedOctavoTools && !parsed.inspectTool
          ? { ...parsed, inspectTool: 'get_thread' as const }
          : parsed

      const doneAt = this.#now()
      const plan = applyEvaluatorDecision(rec.state, this.#config, decision, doneAt)
      if (plan.kind === 'silent') return

      // Antigravity and Codex hooks have no out-of-band UI toast surface; injecting a
      // medium-signal `toast` into prompt context breaks prompt prefix caching and adds
      // latency/cost without warranting an interruption, so keep them strictly interrupt-only.
      if (plan.kind === 'toast' && (rec.harness === 'agy' || rec.harness === 'codex')) {
        return
      }

      if (decision.threadId) {
        rec.metrics.deliveredThreadIds.push(decision.threadId)
      }
      const delivery = this.#makeDelivery(plan.kind, plan.text, decision.threadId, doneAt)
      if (plan.kind === 'interrupt') {
        rec.state.interruptsDelivered += 1
        // If running inside Antigravity App with `agentapi`, try proactive push first;
        // otherwise queue for immediate injection on next PreInvocation/Stop hook.
        const convId = rec.meta?.conversationId ?? rec.sessionId
        if (rec.harness === 'agy') {
          const pushed = await this.#pusher.push(convId, delivery.text)
          if (pushed) return
        }
      }

      rec.pendingDeliveries.push(delivery)
    } catch {
      // Never crash the sidecar on transient retrieval or judge errors
    } finally {
      rec.state.activeEvaluators.delete(evalId)
    }
  }
}
