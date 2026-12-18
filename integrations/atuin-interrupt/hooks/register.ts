/**
 * Non-Blocking Atuin Interrupt Mod (Claude Code)
 *
 * Runs Haiku in a background subagent with read-only access to local Atuin MCP
 * (`atuin mcp`), evaluates recent session context without ever blocking a turn
 * or tool call, and delivers silent / toast / interrupt verdicts with dedupe,
 * cooldown, Esc-drop retry, and an instant `/atuin-irq` kill switch.
 */

import type { EngineInterface, On, PluginOptions } from 'claude-code'

import {
  extractEditedPath,
  extractErrorMessage,
  extractToolTarget,
  recordAnswer,
  recordEditedFile,
  recordPrompt,
  recordToolError,
} from '../core/context'
import {
  buildEvaluationPrompt,
  buildStandalonePrompt,
  EVALUATOR_SYSTEM_PROMPT,
  parseEvaluatorDecision,
  parseOrgSlugs,
  type TriggerKind,
} from '../core/evaluator'
import {
  applyEvaluatorDecision,
  createSessionState,
  decideEvaluatorToolCheck,
  DEFAULT_CONFIG,
  formatStatusReport,
  isRetryableDropReason,
  resolveConfig,
  shouldRunEvaluation,
  type ModConfig,
  type SessionState,
} from '../core/state'

const EVALUATOR_AGENT_SHORT_NAME = 'evaluator'
const COMMAND_NAME = 'atuin-irq'

// Per-session in-memory state (module top-level so static validation allows
// passing `$` to top-level helper functions declared below).
let config: ModConfig = DEFAULT_CONFIG
let state: SessionState = createSessionState()
let pollTimer: { cancel(): void } | null = null
let spawning = false
let discoveringOrgs = false

async function readClockNow($: EngineInterface): Promise<number> {
  try {
    return await $.clock.now()
  } catch {
    return Date.now()
  }
}

async function discoverOrgSlugs($: EngineInterface): Promise<void> {
  if (state.orgSlugsChecked || discoveringOrgs) return
  discoveringOrgs = true
  try {
    let sawServer = false
    for (const server of ['atuin', 'plugin:atuin-interrupt:atuin']) {
      try {
        const res = await $.mcp.call(server, 'list_orgs', {})
        sawServer = true
        if (res.isError) continue
        const text = res.content
          .map(block => (block.type === 'text' ? block.text : ''))
          .join('\n')
        const slugs = parseOrgSlugs(text)
        if (slugs.length > 0) {
          state.orgSlugs = slugs
          state.orgSlugsChecked = true
          return
        }
      } catch (error) {
        const msg = error instanceof Error ? error.message : String(error)
        if (!msg.includes('servers with tools: none')) {
          sawServer = true
        }
      }
    }
    if (sawServer) {
      state.orgSlugsChecked = true
    }
  } finally {
    discoveringOrgs = false
  }
}

async function refreshSessionMetadata($: EngineInterface): Promise<void> {
  if (state.sessionId === null) {
    try {
      state.sessionId = await $.session.id()
    } catch {
      // Session id unavailable in minimal test stubs
    }
  }
  try {
    const cwd = await $.session.cwd()
    if (cwd) state.recentContext.cwd = cwd
  } catch {
    // Keep last known cwd from session.start
  }
}

/**
 * Submits an interrupt prompt without blocking any hook, stashing the text in
 * `state.pendingText` if the user stopped the turn (Esc/Stop) or removed it
 * from the queue.
 */
async function submitInterruptPrompt($: EngineInterface, text: string): Promise<void> {
  let reason = ''
  try {
    const result = await $.prompt.submit({ text })
    reason = result?.drop ?? ''
  } catch (error) {
    reason = error instanceof Error ? error.message : String(error)
  }

  if (reason && isRetryableDropReason(reason)) {
    state.pendingText = text
    $.ui.log('Interrupt deferred after session stop; will retry on next turn.', { to: 'debug' })
    return
  }

  if (reason) {
    $.ui.log(`Interrupt prompt dropped: ${reason}`, { to: 'debug' })
    return
  }

  state.interruptsDelivered += 1
}

/**
 * Spawns a background Haiku evaluator subagent via `$.agent.spawn`.
 * Never awaited by any hook so turns and tool calls are never blocked.
 */
async function runBackgroundCheck($: EngineInterface, trigger: TriggerKind): Promise<void> {
  if (spawning) return
  spawning = true
  try {
    const now = await readClockNow($)
    const gate = shouldRunEvaluation(state, config, trigger, now)
    if (!gate.run) return

    await refreshSessionMetadata($)

    const snapshot = {
      trigger,
      sessionId: state.sessionId,
      orgSlugs: state.orgSlugs,
      seenThreadIds: state.seenThreadIds,
      context: state.recentContext,
    }

    const spawnArgs = state.evaluatorSubagentType
      ? {
          subagentType: state.evaluatorSubagentType,
          model: 'haiku',
          description: 'Atuin background context check',
          prompt: buildEvaluationPrompt(snapshot),
        }
      : {
          model: 'haiku',
          description: 'Atuin background context check',
          prompt: buildStandalonePrompt(snapshot),
        }

    const spawned = await $.agent.spawn(spawnArgs)
    if (spawned.deny || !spawned.agentId) {
      $.ui.log(
        `Background check skipped: ${spawned.deny ?? `missing agentId (${JSON.stringify(spawned)})`}`,
        { to: 'debug' },
      )
      return
    }

    state.ownedEvaluatorIds.add(spawned.agentId)
    state.activeEvaluators.set(spawned.agentId, {
      startedAt: now,
      trigger,
      toolCalls: 0,
      usedOctavoTools: false,
    })
    state.lastEvaluatedRevision = state.recentContext.revision
    state.lastEvaluatedAt = now
    state.evaluationsRun += 1
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error)
    $.ui.log(`Background check error: ${message}`, { to: 'debug' })
  } finally {
    spawning = false
  }
}

/**
 * Processes a finished evaluator subagent's output exactly once (whether
 * delivered first via `agent.report` or `turn.complete`).
 */
async function handleEvaluatorResult(
  $: EngineInterface,
  agentId: string,
  rawOutput: string,
): Promise<void> {
  const run = state.activeEvaluators.get(agentId)
  if (!run) return
  state.activeEvaluators.delete(agentId)

  const parsed = parseEvaluatorDecision(rawOutput)
  const decision =
    parsed.action !== 'silent' && run.usedOctavoTools
      ? { ...parsed, inspectTool: 'get_thread' as const }
      : parsed
  const now = await readClockNow($)
  const plan = applyEvaluatorDecision(state, config, decision, now)

  if (plan.kind === 'silent') {
    if (plan.debugLog) $.ui.log(plan.debugLog, { to: 'debug' })
    return
  }

  if (plan.kind === 'toast') {
    $.ui.toast(plan.text)
    return
  }

  // Fire-and-forget: `$.prompt.submit` waits until Claude is idle.
  void submitInterruptPrompt($, plan.text)
}

async function initializeSession($: EngineInterface, cwd: string): Promise<void> {
  const now = await readClockNow($)
  if (pollTimer !== null) {
    pollTimer.cancel()
    pollTimer = null
  }
  state = createSessionState(cwd, now)

  try {
    state.sessionId = await $.session.id()
  } catch {
    state.sessionId = null
  }

  try {
    const registered = await $.agent.register({
      name: EVALUATOR_AGENT_SHORT_NAME,
      description: 'Internal background Atuin evaluator for atuin-interrupt.',
      prompt: EVALUATOR_SYSTEM_PROMPT,
      model: 'haiku',
      maxTurns: config.maxToolCalls + 2,
      omitClaudeMd: true,
      background: true,
      mcpServers: ['atuin'],
    })
    state.evaluatorSubagentType = registered.agent
  } catch {
    // Fall back cleanly to inline-prompt `$.agent.spawn({ model: 'haiku', ... })`
    state.evaluatorSubagentType = null
  }

  pollTimer = $.clock.every(config.pollIntervalMs, () => {
    void runBackgroundCheck($, 'timer')
  })

  try {
    await $.command.register({
      name: COMMAND_NAME,
      description: 'Toggle or inspect Atuin background interrupts',
      argumentHint: '[on|off|status]',
    })
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error)
    $.ui.log(`Could not register /${COMMAND_NAME}: ${message}`, { to: 'debug' })
  }
}

async function handleToggleCommand(
  $: EngineInterface,
  rawArgs: string,
): Promise<{ text: string; isTextDisplayOnly: true }> {
  const arg = rawArgs.trim().toLowerCase()
  const now = await readClockNow($)

  if (arg === 'off') {
    state.enabled = false
    state.pendingText = null
    return {
      text: 'Atuin background interrupts turned OFF for this session.',
      isTextDisplayOnly: true,
    }
  }

  if (arg === 'on') {
    state.enabled = true
    return {
      text: 'Atuin background interrupts turned ON for this session.',
      isTextDisplayOnly: true,
    }
  }

  if (arg === '' || arg === 'status') {
    return {
      text: formatStatusReport(state, config, now),
      isTextDisplayOnly: true,
    }
  }

  return {
    text: `Usage: /${COMMAND_NAME} [on|off|status]`,
    isTextDisplayOnly: true,
  }
}

export function register(on: On, options?: PluginOptions): void {
  config = resolveConfig(options)
  state = createSessionState()

  on('session.start', async ($, e, next) => {
    await initializeSession($, e.cwd)
    return next(e)
  })

  // Keep our internal evaluator subagent hidden from the main model's Agent tool list.
  on('agent.offer', { agent: 'atuin-interrupt:evaluator' }, () => ({ isOffered: false }))

  // Capture the user's latest prompt without ever blocking submission.
  on('prompt.submit', async ($, e, next) => {
    if (!e.command && !e.isMeta && e.origin.kind !== 'plugin') {
      const now = await readClockNow($)
      recordPrompt(state.recentContext, e.text, now)
      if (!state.orgSlugsChecked) {
        // Fire-and-forget: MCP servers are connected by first prompt, and this
        // completes in the background while Turn 1 runs.
        void discoverOrgSlugs($)
      }
    }
    return next(e)
  })

  // Guard and auto-allow read-only Atuin MCP calls inside our own evaluator subagent,
  // enforcing the 4-call budget without ever popping a permission prompt or loosening deny rules.
  on('tool.check', async ($, e, next) => {
    const verdict = decideEvaluatorToolCheck(state, config, e.agentId, e.tool)
    if (verdict.kind === 'passthrough') return next(e)
    if (verdict.kind === 'deny') {
      return { decision: 'deny', reason: verdict.reason }
    }

    const decided = await next(e)
    if (decided.decision === 'deny' || e.ceiling === 'deny') return decided
    return { decision: 'allow' }
  })

  // Collect recently edited files and failing tool errors from the main loop.
  // Never awaits any background work before returning the tool result.
  on('tool.call', async ($, e, next) => {
    if (e.agentId !== undefined) return next(e)

    const eventRecord = e as unknown as Record<string, unknown>
    const editedPath = extractEditedPath(e.tool, eventRecord)
    if (editedPath !== null) {
      const now = await readClockNow($)
      recordEditedFile(state.recentContext, editedPath, now)
    }

    const result = await next(e)

    const errorMessage = extractErrorMessage(result)
    if (errorMessage !== null) {
      const now = await readClockNow($)
      const target = extractToolTarget(e.tool, eventRecord)
      recordToolError(state.recentContext, e.tool, target, errorMessage, now)
      // Fire-and-forget: never block tool completion.
      void runBackgroundCheck($, 'tool_error')
    }

    return result
  })

  // Consume our own background evaluator's completion report so silent/toast runs
  // never wake or pollute the main conversation with a task notification.
  // Checks `ownedEvaluatorIds` (not just `activeEvaluators`) because `turn.complete`
  // can fire milliseconds before `agent.report` and already remove it from activeEvaluators.
  on('agent.report', async ($, e, next) => {
    if (!state.ownedEvaluatorIds.has(e.agentId)) return next(e)
    const output = e.status === 'completed' ? e.text : ''
    void handleEvaluatorResult($, e.agentId, output)
    return { consumed: 'atuin-interrupt background evaluation handled internally' }
  })

  // On turn.complete:
  // 1) If it's our evaluator subagent finishing (e.g. before/without agent.report),
  //    process its verdict.
  // 2) If it's the main session, retry any Esc/Stop-dropped interrupt (unawaited),
  //    update rolling context, and trigger a fire-and-forget background check.
  on('turn.complete', async ($, e, next) => {
    if (e.agentId !== undefined) {
      if (state.activeEvaluators.has(e.agentId)) {
        const output = e.isAborted ? '' : e.answer
        void handleEvaluatorResult($, e.agentId, output)
      }
      return next(e)
    }

    if (state.pendingText !== null && !e.isAborted) {
      const retryText = state.pendingText
      state.pendingText = null
      // Not awaited: `$.prompt.submit` waits until Claude is idle and starts a new turn.
      void submitInterruptPrompt($, retryText)
    }

    const now = await readClockNow($)
    if (e.answer) {
      recordAnswer(state.recentContext, e.answer, now)
    }

    if (!e.isAborted) {
      void runBackgroundCheck($, 'turn_complete')
    }

    return next(e)
  })

  on('command.run', { command: COMMAND_NAME }, async ($, e) => {
    return handleToggleCommand($, e.args)
  })
}
