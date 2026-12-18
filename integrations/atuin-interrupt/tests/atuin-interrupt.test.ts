import type { On } from 'claude-code'
import { expect, mock, test } from 'claude-code/testing'

import {
  formatInterruptPrompt,
  isAtuinReadOnlyTool,
  isOctavoThreadTool,
  parseEvaluatorDecision,
} from '../core/evaluator'
import {
  applyEvaluatorDecision,
  createSessionState,
  decideEvaluatorToolCheck,
  DEFAULT_CONFIG,
  isRetryableDropReason,
} from '../core/state'

interface HarnessSpies {
  clock: ReturnType<typeof mock.clock>
  registeredCommands: Array<{ name: string; description?: string; argumentHint?: string }>
  registeredAgents: Array<{ name: string; model?: string; maxTurns?: number }>
  spawned: Array<{ prompt: string; model?: string; description?: string }>
  toasts: string[]
  logs: string[]
}

function userPrompt(text: string) {
  return { text, wait: false, origin: { kind: 'composer' as const } }
}

function irqCommand(args: string) {
  return {
    command: 'atuin-irq',
    args,
    origin: { kind: 'composer' as const },
    presentation: { isFullscreen: false, columns: 100 },
  }
}

function setupHarness(
  on: On,
  opts?: { sessionId?: string; cwd?: string; startNow?: number },
): HarnessSpies {
  const clock = mock.clock(on, { now: opts?.startNow ?? 1_000_000 })
  const sessionId = opts?.sessionId ?? 'sess-current-12345678'
  const cwd = opts?.cwd ?? '/workspace/project'

  const spies: HarnessSpies = {
    clock,
    registeredCommands: [],
    registeredAgents: [],
    spawned: [],
    toasts: [],
    logs: [],
  }

  on('session.start', () => ({ cwd }))
  on('session.id', () => ({ value: sessionId }))
  on('session.cwd', () => ({ value: cwd }))
  on('command.register', (_$, e) => {
    spies.registeredCommands.push({
      name: e.name,
      description: e.description,
      argumentHint: e.argumentHint,
    })
    return { value: { command: e.name } }
  })
  on('agent.register', (_$, e) => {
    spies.registeredAgents.push({
      name: e.name,
      model: e.model,
      maxTurns: e.maxTurns,
    })
    return { value: { agent: `atuin-interrupt:${e.name}` } }
  })
  on('agent.spawn', (_$, e) => {
    spies.spawned.push({
      prompt: e.prompt,
      model: e.model,
      description: e.description,
    })
    return { model: e.model ?? 'haiku' }
  })
  on('ui.toast', (_$, e) => {
    if (typeof e.text === 'string') spies.toasts.push(e.text)
    return { value: undefined }
  })
  on('ui.log', (_$, e) => {
    spies.logs.push(e.text)
    return { value: undefined }
  })
  on('mcp.call', () => ({
    value: {
      content: [{ type: 'text', text: JSON.stringify({ orgs: [{ name: 'Atuin', slug: 'atuin' }] }) }],
      isError: false,
    },
  }))
  on('turn.complete', () => ({ text: '' }))
  on('prompt.submit', (_$, e) => ({ text: e.text }))

  return spies
}

async function settleBackground(clock: ReturnType<typeof mock.clock>): Promise<void> {
  for (let i = 0; i < 6; i += 1) {
    await clock.settle()
  }
}

test('registers /atuin-irq, registers hidden haiku evaluator, and toggles cleanly', async ($, on) => {
  const spies = setupHarness(on)

  await $.session.start({ surface: 'terminal', isInteractive: true, cwd: '/workspace/project' })

  expect(spies.registeredCommands).toHaveLength(1)
  expect(spies.registeredCommands[0]?.name).toBe('atuin-irq')
  expect(spies.registeredCommands[0]?.argumentHint).toBe('[on|off|status]')
  expect(spies.registeredAgents).toHaveLength(1)
  expect(spies.registeredAgents[0]?.name).toBe('evaluator')
  expect(spies.registeredAgents[0]?.model).toBe('haiku')

  // Internal evaluator agent is hidden from the main model's Agent tool list
  const offer = await $.agent.offer({
    agent: 'atuin-interrupt:evaluator',
    description: 'Internal evaluator',
    source: 'plugin',
    provider: { plugin: 'atuin-interrupt', tier: 'user' },
  })
  expect(offer.isOffered).toBe(false)

  const statusOn = await $.command.run(irqCommand('status'))
  expect(statusOn.isTextDisplayOnly).toBe(true)
  expect(statusOn.text).toContain('Atuin interrupts: on')

  const turnedOff = await $.command.run(irqCommand('off'))
  expect(turnedOff.isTextDisplayOnly).toBe(true)
  expect(turnedOff.text).toContain('OFF')

  // No background check spawns while turned off
  await $.prompt.submit(userPrompt('Fix the failing migration'))
  await $.turn.complete({
    turnId: 't-1',
    reason: 'answer',
    answer: 'Checked migration.',
    durationMs: 120,
    isAborted: false,
  })
  await settleBackground(spies.clock)
  expect(spies.spawned).toHaveLength(0)

  const turnedOn = await $.command.run(irqCommand('on'))
  expect(turnedOn.text).toContain('ON')

  const badArg = await $.command.run(irqCommand('bogus'))
  expect(badArg.text).toContain('Usage: /atuin-irq [on|off|status]')
})

test('collects rolling context on prompt, edits, and failing tools without blocking next(e)', async ($, on) => {
  const spies = setupHarness(on)
  on('tool.call', (_$, e) => {
    if (e.tool === 'Bash') {
      return {
        result: { stdout: '', stderr: 'error[E0308]: mismatched types' },
        text: 'error[E0308]: mismatched types',
        isError: true,
      }
    }
    return { result: 'ok' }
  })

  await $.session.start({ surface: 'terminal', isInteractive: true, cwd: '/workspace/project' })
  await $.prompt.submit(userPrompt('Refactor the MCP search handler'))
  await $.tool.call({
    tool: 'Edit',
    file_path: 'atuin/crates/atuin-ai/src/mcp.rs',
    old_string: 'old',
    new_string: 'new',
  })
  const bashResult = await $.tool.call({ tool: 'Bash', command: 'cargo test -p atuin-ai' })
  await settleBackground(spies.clock)

  expect(bashResult.isError).toBe(true)
  expect(spies.spawned).toHaveLength(1)
  const firstSpawn = spies.spawned[0]
  expect(firstSpawn?.model).toBe('haiku')
  expect(firstSpawn?.prompt).toContain('trigger: tool_error')
  expect(firstSpawn?.prompt).toContain('excludeSessionId: sess-current-12345678')
  expect(firstSpawn?.prompt).toContain('sharedOrgSlugs: atuin')
  expect(firstSpawn?.prompt).toContain('atuin/crates/atuin-ai/src/mcp.rs')
  expect(firstSpawn?.prompt).toContain('cargo test -p atuin-ai')
  expect(firstSpawn?.prompt).toContain('error[E0308]: mismatched types')
})

test('triggers background checks on turn.complete and 30s periodic timer', async ($, on) => {
  const spies = setupHarness(on)

  await $.session.start({ surface: 'terminal', isInteractive: true, cwd: '/workspace/project' })
  await $.prompt.submit(userPrompt('Check search ranking'))
  await $.turn.complete({
    turnId: 't-1',
    reason: 'answer',
    answer: 'Inspected ranking.rs.',
    durationMs: 100,
    isAborted: false,
  })
  await settleBackground(spies.clock)

  expect(spies.spawned).toHaveLength(1)
  expect(spies.spawned[0]?.prompt).toContain('trigger: turn_complete')
  expect(spies.spawned[0]?.prompt).toContain('Inspected ranking.rs.')

  // Advance periodic timer by 30s
  await spies.clock.advance(30_000)
  await settleBackground(spies.clock)

  expect(spies.spawned).toHaveLength(2)
  expect(spies.spawned[1]?.prompt).toContain('trigger: timer')
})

test('passes through unrelated subagent reports unchanged', async ($, on) => {
  setupHarness(on)
  on('agent.report', (_$, e) => ({ text: e.text }))

  await $.session.start({ surface: 'terminal', isInteractive: true, cwd: '/workspace/project' })

  const otherReport = await $.agent.report({
    agentId: 'other-subagent-99',
    subagentType: 'Explore',
    provider: { plugin: 'engine', tier: 'core' },
    status: 'completed',
    text: 'Found 3 files.',
  })
  expect(otherReport.text).toBe('Found 3 files.')
  expect(otherReport.consumed).toBeUndefined()
})

test('enforces read-only Atuin MCP allowlist, Octavo detection, and 4-call budget', () => {
  const state = createSessionState('/workspace/project', 1_000)
  state.activeEvaluators.set('eval-1', {
    startedAt: 1_000,
    trigger: 'tool_error',
    toolCalls: 0,
    usedOctavoTools: false,
  })

  // Main-loop and unrelated subagent calls pass through untouched
  expect(decideEvaluatorToolCheck(state, DEFAULT_CONFIG, undefined, 'Bash')).toEqual({
    kind: 'passthrough',
  })
  expect(decideEvaluatorToolCheck(state, DEFAULT_CONFIG, 'other-agent', 'Bash')).toEqual({
    kind: 'passthrough',
  })

  // Non-Atuin tools are denied for our evaluator
  const bashVerdict = decideEvaluatorToolCheck(state, DEFAULT_CONFIG, 'eval-1', 'Bash')
  expect(bashVerdict.kind).toBe('deny')

  // ToolSearch is allowed without spending the 4-call MCP budget
  expect(decideEvaluatorToolCheck(state, DEFAULT_CONFIG, 'eval-1', 'ToolSearch')).toEqual({
    kind: 'allow_if_not_denied',
  })

  // Up to 4 read-only Atuin MCP calls are allowed and Octavo usage is detected
  for (let i = 0; i < 4; i += 1) {
    const verdict = decideEvaluatorToolCheck(
      state,
      DEFAULT_CONFIG,
      'eval-1',
      'mcp__atuin__search_threads',
    )
    expect(verdict).toEqual({ kind: 'allow_if_not_denied' })
  }
  expect(state.activeEvaluators.get('eval-1')?.usedOctavoTools).toBe(true)

  // 5th call hits the hard cap
  const fifth = decideEvaluatorToolCheck(
    state,
    DEFAULT_CONFIG,
    'eval-1',
    'mcp__atuin__get_thread',
  )
  expect(fifth.kind).toBe('deny')
  if (fifth.kind === 'deny') {
    expect(fifth.reason).toContain('budget exhausted')
  }
})

test('applies toast, grounded interrupt, dedupe, self-exclusion, cooldown, and Esc-drop retry matching', () => {
  const state = createSessionState('/workspace/project', 1_000_000)
  state.sessionId = 'sess-current-12345678'

  // Self-session reference is suppressed
  const selfPlan = applyEvaluatorDecision(
    state,
    DEFAULT_CONFIG,
    {
      action: 'interrupt',
      threadId: 'sess-current-1234',
      harness: 'claude-code',
      timestamp: '2026-12-09T06:00Z',
      summary: 'Self reference.',
    },
    1_001_000,
  )
  expect(selfPlan.kind).toBe('silent')

  // Toast delivery marks thread seen without starting cooldown
  const toastPlan = applyEvaluatorDecision(
    state,
    DEFAULT_CONFIG,
    {
      action: 'toast',
      threadId: 'thr-toast-1',
      harness: 'codex',
      timestamp: '2026-12-09T03:00Z',
      summary: 'Earlier thread touched search/ranking.rs.',
    },
    1_002_000,
  )
  expect(toastPlan.kind).toBe('toast')
  if (toastPlan.kind === 'toast') {
    expect(toastPlan.text).toContain('thr-toast-1')
  }

  // Same threadId is deduplicated
  const dupPlan = applyEvaluatorDecision(
    state,
    DEFAULT_CONFIG,
    {
      action: 'interrupt',
      threadId: 'thr-toast-1',
      harness: 'codex',
      timestamp: '2026-12-09T03:00Z',
      summary: 'Duplicate.',
    },
    1_003_000,
  )
  expect(dupPlan.kind).toBe('silent')

  // Interrupt delivers formatted pointer and starts 4-min cooldown
  const irqPlan = applyEvaluatorDecision(
    state,
    DEFAULT_CONFIG,
    {
      action: 'interrupt',
      threadId: 'thr-fix-998877',
      harness: 'claude-code',
      timestamp: '2026-12-09T04:12Z',
      summary: 'Setting SSL_CERT_FILE fixed the TLS handshake timeout.',
    },
    1_004_000,
  )
  expect(irqPlan.kind).toBe('interrupt')
  if (irqPlan.kind === 'interrupt') {
    expect(irqPlan.text).toContain('[ATUIN INTERRUPT] Relevant prior context found')
    expect(irqPlan.text).toContain('atuin_threads_read(session_id="thr-fix-998877")')
  }

  // Another interrupt within cooldown is suppressed
  const cooledPlan = applyEvaluatorDecision(
    state,
    DEFAULT_CONFIG,
    {
      action: 'interrupt',
      threadId: 'thr-second-222',
      harness: 'pi',
      timestamp: '2026-12-09T05:00Z',
      summary: 'Blocked by cooldown.',
    },
    1_050_000,
  )
  expect(cooledPlan.kind).toBe('silent')

  // After cooldown elapses (240s), the thread can interrupt
  const afterCooldown = applyEvaluatorDecision(
    state,
    DEFAULT_CONFIG,
    {
      action: 'interrupt',
      threadId: 'thr-second-222',
      harness: 'pi',
      timestamp: '2026-12-09T05:00Z',
      summary: 'Allowed after cooldown.',
      inspectTool: 'get_thread',
    },
    1_250_000,
  )
  expect(afterCooldown.kind).toBe('interrupt')
  if (afterCooldown.kind === 'interrupt') {
    expect(afterCooldown.text).toContain('get_thread(thread_id="thr-second-222")')
  }

  // Esc/Stop and queue-removal drop reasons are recognized for retry
  expect(isRetryableDropReason('the session was stopped and nobody has sent input since')).toBe(true)
  expect(isRetryableDropReason('the prompt was removed from the queue before it ran')).toBe(true)
  expect(isRetryableDropReason('the run reached its --max-turns limit')).toBe(false)
})

test('parses strict and fenced evaluator JSON safely and validates tool allowlist', () => {
  expect(parseEvaluatorDecision('not json at all')).toEqual({ action: 'silent' })
  expect(parseEvaluatorDecision('{"action":"interrupt","summary":"missing id"}')).toEqual({
    action: 'silent',
  })

  const fenced = parseEvaluatorDecision(
    '```json\n{"action":"interrupt","threadId":"t-42","author":"tayIor","orgSlug":"atuin","harness":"codex","timestamp":"2026-12-09","summary":"Line 1\\nLine 2","inspectTool":"get_thread"}\n```',
  )
  expect(fenced).toEqual({
    action: 'interrupt',
    threadId: 't-42',
    author: 'tayIor',
    orgSlug: 'atuin',
    harness: 'codex',
    timestamp: '2026-12-09',
    summary: 'Line 1 Line 2',
    inspectTool: 'get_thread',
  })
  const formatted = formatInterruptPrompt(fenced)
  expect(formatted).toContain('tayIor via codex')
  expect(formatted).toContain('get_thread(thread_id="t-42")')
  expect(formatted).toContain('org:atuin')

  expect(isAtuinReadOnlyTool('mcp__atuin__atuin_threads_search')).toBe(true)
  expect(isAtuinReadOnlyTool('mcp__plugin_atuin-interrupt_atuin__atuin_threads_read')).toBe(true)
  expect(isAtuinReadOnlyTool('mcp__atuin__search_threads')).toBe(true)
  expect(isAtuinReadOnlyTool('mcp__atuin__atuin_submit_feedback')).toBe(false)
  expect(isAtuinReadOnlyTool('Bash')).toBe(false)
  expect(isAtuinReadOnlyTool('ToolSearch')).toBe(true)

  expect(isOctavoThreadTool('mcp__atuin__search_threads')).toBe(true)
  expect(isOctavoThreadTool('mcp__atuin__atuin_threads_search')).toBe(false)
})
