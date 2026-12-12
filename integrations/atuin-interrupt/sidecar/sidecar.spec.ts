import { afterEach, describe, expect, test } from 'bun:test'
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'

import type { CandidateBundle } from '../core/evaluator'
import { SidecarClient } from './client'
import type { JudgeBackend } from './judge'
import { AtuinMcpClient } from './mcp-client'
import { extractSearchQuery, retrieveCandidates } from './retrieve'
import { startSidecarServer, type RunningSidecar } from './server'

const ROOT = resolve(import.meta.dir, '..')
const tempDirs: string[] = []
const runningSidecars: RunningSidecar[] = []

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix))
  tempDirs.push(dir)
  return dir
}

afterEach(async () => {
  while (runningSidecars.length > 0) {
    const s = runningSidecars.pop()
    if (s) await s.close()
  }
  while (tempDirs.length > 0) {
    const d = tempDirs.pop()
    if (d) rmSync(d, { recursive: true, force: true })
  }
})

function fakeMcpClient(mode: 'local' | 'octavo' = 'octavo', orgSlugs: string[] = ['atuin']): AtuinMcpClient {
  return {
    get mode() {
      return mode
    },
    get orgSlugs() {
      return orgSlugs
    },
    hasTool: () => true,
    ensureConnected: async () => {},
    callTool: async () => ({ text: '{}', isError: false }),
    close: async () => {},
  } as unknown as AtuinMcpClient
}

async function waitUntil(fn: () => Promise<boolean>, timeoutMs = 2000): Promise<boolean> {
  const start = Date.now()
  while (Date.now() - start < timeoutMs) {
    if (await fn()) return true
    await new Promise(r => setTimeout(r, 20))
  }
  return false
}

describe('extractSearchQuery', () => {
  test('extracts distinctive technical keywords while stripping filler words and preambles', () => {
    const q = extractSearchQuery(
      'I am starting from scratch to design and implement a brand-new Atuin key recovery command for users who lose their encryption key.',
      3,
    )
    expect(q).toBe('Atuin recovery encryption')

    const q2 = extractSearchQuery('Help me fix the Vestaboard bottom numbers display layout', 3)
    expect(q2).toContain('Vestaboard')
    expect(q2.split(' ')).toHaveLength(3)
  })

  test('returns empty string for blank or stopword-only prompts', () => {
    expect(extractSearchQuery('')).toBe('')
    expect(extractSearchQuery('please just fix this now')).toBe('')
  })
})

describe('AtuinMcpClient + retrieveCandidates (real stdio JSON-RPC)', () => {
  test('connects to mock Octavo MCP server, discovers orgSlugs, searches personal+org, and fetches tail', async () => {
    const dir = makeTempDir('atuin-mcp-mock-')
    const serverScript = join(dir, 'mock-mcp.mjs')
    writeFileSync(
      serverScript,
      `
      import { createInterface } from 'node:readline';
      const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
      const respond = (id, result) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, result }) + '\\n');
      rl.on('line', line => {
        const msg = JSON.parse(line);
        if (msg.method === 'initialize') {
          respond(msg.id, { protocolVersion: '2025-03-26', capabilities: { tools: {} }, serverInfo: { name: 'atuin', version: 'test' } });
        } else if (msg.method === 'tools/list') {
          respond(msg.id, { tools: [{ name: 'search_threads' }, { name: 'get_thread' }, { name: 'list_orgs' }, { name: 'atuin_history' }] });
        } else if (msg.method === 'tools/call') {
          const { name, arguments: args } = msg.params;
          if (name === 'list_orgs') {
            respond(msg.id, { content: [{ type: 'text', text: JSON.stringify({ orgs: [{ name: 'Atuin', slug: 'atuin' }] }) }], isError: false });
          } else if (name === 'search_threads' && args.org_slug === 'atuin') {
            respond(msg.id, {
              content: [{
                type: 'text',
                text: JSON.stringify({
                  hits: [
                    { thread_id: 'self-session-1234', author: 'ellie', harness: 'agy', last_active_at: '2026-12-09T07:00Z', title: 'Self', preview: 'own' },
                    { thread_id: 'thr-team-01', author: 'tayIor', harness: 'claude-code', last_active_at: '2026-12-09T06:26Z', title: 'Atuin key recovery', preview: 'atuin login --reset-store' },
                  ]
                })
              }],
              isError: false,
            });
          } else if (name === 'search_threads') {
            respond(msg.id, { content: [{ type: 'text', text: JSON.stringify({ hits: [] }) }], isError: false });
          } else if (name === 'get_thread') {
            respond(msg.id, {
              content: [{
                type: 'text',
                text: JSON.stringify({ messages: [{ role: 'assistant', text: 'Implemented feat/login-reset-store using DELETE /api/v0/store.' }] })
              }],
              isError: false,
            });
          } else if (name === 'atuin_history') {
            respond(msg.id, { content: [{ type: 'text', text: '## #1. (History ID: hist-1):\\n\`cargo test key_recovery\` exit code: 0' }], isError: false });
          }
        }
      });
      `,
    )

    const client = new AtuinMcpClient({ atuinPath: process.execPath, args: [serverScript] })
    try {
      await client.ensureConnected()
      expect(client.mode).toBe('octavo')
      expect(client.orgSlugs).toEqual(['atuin'])

      const { bundle, usedOctavoTools } = await retrieveCandidates({
        client,
        sessionId: 'self-session-1234',
        seenThreadIds: new Set(),
        context: {
          cwd: '/work/atuin',
          lastPrompt: 'Implement Atuin key recovery command',
          lastAnswer: null,
          editedFiles: [],
          lastError: null,
          revision: 1,
          lastActivityAt: Date.now(),
        },
      })

      expect(usedOctavoTools).toBe(true)
      expect(bundle.threads).toHaveLength(1)
      expect(bundle.threads[0]?.threadId).toBe('thr-team-01')
      expect(bundle.threads[0]?.author).toBe('tayIor')
      expect(bundle.threads[0]?.orgSlug).toBe('atuin')
      expect(bundle.threads[0]?.tailExcerpt).toContain('feat/login-reset-store')
      expect(bundle.history).toHaveLength(1)
      expect(bundle.history[0]?.command).toBe('cargo test key_recovery')
    } finally {
      await client.close()
    }
  })
})

describe('Sidecar server Unix socket IPC, internal & external judge, dedupe, cooldown, and control', () => {
  test('binds 0600 Unix socket, recovers stale socket, skips judge when no candidates, and delivers/deduplicates interrupts', async () => {
    const dir = makeTempDir('atuin-sidecar-test-')
    const socketPath = join(dir, 'sidecar.sock')
    // Pre-create a stale file at the socket path to verify safe stale-socket cleanup
    writeFileSync(socketPath, '', 'utf8')
    let nowMs = 1_000_000
    let judgeCalls = 0
    let currentBundle: CandidateBundle = { queries: [], threads: [], history: [] }
    let nextJudgeReply = '{"action":"silent"}'

    const judge: JudgeBackend = {
      name: 'mock-judge',
      async judge() {
        judgeCalls += 1
        return nextJudgeReply
      },
    }

    const sidecar = await startSidecarServer({
      socketPath,
      mcp: fakeMcpClient('octavo', ['atuin']),
      judge,
      now: () => nowMs,
      enableSweep: false,
      retriever: async () => ({ bundle: currentBundle, usedOctavoTools: true }),
      pusher: { push: async () => false },
    })
    runningSidecars.push(sidecar)

    // Verify Unix socket is owner-only (0600)
    const st = statSync(socketPath)
    expect(st.isSocket()).toBe(true)
    expect(st.mode & 0o777).toBe(0o600)

    const client = new SidecarClient({ socketPath })
    const health = await client.health()
    expect(health?.ok).toBe(true)
    expect(health?.atuinMode).toBe('octavo')
    expect(health?.orgSlugs).toEqual(['atuin'])

    // 1) Zero candidates -> judge is NOT invoked
    await client.postEvent({
      sessionId: 'agy-sess-1',
      harness: 'agy',
      type: 'prompt',
      cwd: '/work',
      text: 'Something completely unrelated with no hits',
    })
    await new Promise(r => setTimeout(r, 80))
    expect(judgeCalls).toBe(0)

    // 2) Candidate match -> judge returns interrupt -> queued & drained once
    nowMs += 15_000
    currentBundle = {
      queries: ['key recovery'],
      threads: [
        {
          threadId: 'thr-team-99',
          author: 'tayIor',
          orgSlug: 'atuin',
          harness: 'claude-code',
          timestamp: '2026-12-09T06:26Z',
          title: 'Atuin key recovery',
          snippet: 'atuin login --reset-store',
          inspectTool: 'get_thread',
        },
      ],
      history: [],
    }
    nextJudgeReply = JSON.stringify({
      action: 'interrupt',
      threadId: 'thr-team-99',
      author: 'tayIor',
      orgSlug: 'atuin',
      harness: 'claude-code',
      timestamp: '2026-12-09T06:26Z',
      summary: 'Taylor already built feat/login-reset-store.',
      inspectTool: 'get_thread',
    })

    await client.postEvent({
      sessionId: 'agy-sess-1',
      harness: 'agy',
      type: 'prompt',
      cwd: '/work',
      text: 'Design Atuin key recovery',
    })

    let drainedDeliveries: Array<{ kind: string; text: string }> = []
    const gotDelivery = await waitUntil(async () => {
      const d = await client.drain('agy-sess-1')
      if (d && d.deliveries.length > 0) {
        drainedDeliveries = d.deliveries
        return true
      }
      return false
    })
    expect(gotDelivery).toBe(true)
    expect(judgeCalls).toBe(1)
    expect(drainedDeliveries).toHaveLength(1)
    expect(drainedDeliveries[0]?.kind).toBe('interrupt')
    expect(drainedDeliveries[0]?.text).toContain('[ATUIN INTERRUPT]')
    expect(drainedDeliveries[0]?.text).toContain('tayIor via claude-code')
    expect(drainedDeliveries[0]?.text).toContain('get_thread(thread_id="thr-team-99")')
    expect(drainedDeliveries[0]?.text).toContain('org:atuin')

    // Drain is idempotent (now empty)
    const secondDrain = await client.drain('agy-sess-1')
    expect(secondDrain?.deliveries).toEqual([])

    // 3) Same threadId on next turn is deduplicated
    nowMs += 300_000
    await client.postEvent({
      sessionId: 'agy-sess-1',
      harness: 'agy',
      type: 'prompt',
      cwd: '/work',
      text: 'Still working on key recovery',
    })
    await new Promise(r => setTimeout(r, 80))
    const dupDrain = await client.drain('agy-sess-1')
    expect(dupDrain?.deliveries).toEqual([])

    // 4) Control off suppresses future evaluations
    const offRes = await client.control({ sessionId: 'agy-sess-1', action: 'off' })
    expect(offRes?.enabled).toBe(false)
    const beforeCalls = judgeCalls
    nowMs += 300_000
    await client.postEvent({
      sessionId: 'agy-sess-1',
      harness: 'agy',
      type: 'prompt',
      cwd: '/work',
      text: 'Another prompt while disabled',
    })
    await new Promise(r => setTimeout(r, 80))
    expect(judgeCalls).toBe(beforeCalls)
  })

  test('supports OpenCode external-judge prepare/verdict flow with cooldown and toast', async () => {
    const dir = makeTempDir('atuin-sidecar-ext-')
    const socketPath = join(dir, 'sidecar.sock')
    let nowMs = 2_000_000

    const sidecar = await startSidecarServer({
      socketPath,
      mcp: fakeMcpClient('octavo', ['atuin']),
      judge: { name: 'unused', judge: async () => '{"action":"silent"}' },
      now: () => nowMs,
      enableSweep: false,
      retriever: async () => ({
        usedOctavoTools: true,
        bundle: {
          queries: ['vestaboard'],
          threads: [
            {
              threadId: 'thr-oc-1',
              harness: 'claude-code',
              timestamp: '2026-12-09T04:35Z',
              snippet: 'PostHog fetch succeeded.',
              inspectTool: 'get_thread',
            },
          ],
          history: [],
        },
      }),
    })
    runningSidecars.push(sidecar)

    const client = new SidecarClient({ socketPath })
    await client.postEvent({
      sessionId: 'oc-sess-1',
      harness: 'opencode',
      type: 'prompt',
      cwd: '/work',
      text: 'Debug vestaboard bottom numbers',
      externalJudge: true,
    })

    const prep = await client.prepare({
      sessionId: 'oc-sess-1',
      harness: 'opencode',
      trigger: 'turn_complete',
      cwd: '/work',
    })
    expect(prep?.shouldJudge).toBe(true)
    expect(prep?.judgePrompt).toContain('thr-oc-1')

    const verdict = await client.recordVerdict({
      sessionId: 'oc-sess-1',
      usedOctavoTools: true,
      rawOutput: JSON.stringify({
        action: 'interrupt',
        threadId: 'thr-oc-1',
        harness: 'claude-code',
        timestamp: '2026-12-09T04:35Z',
        summary: 'PostHog fetch already succeeded.',
      }),
    })
    expect(verdict?.delivery?.kind).toBe('interrupt')
    expect(verdict?.delivery?.text).toContain('get_thread(thread_id="thr-oc-1")')

    // Within cooldown, another interrupt is suppressed, while toast still works
    nowMs += 20_000
    await client.postEvent({
      sessionId: 'oc-sess-1',
      harness: 'opencode',
      type: 'tool_error',
      cwd: '/work',
      tool: 'shell',
      error: 'exit 1',
      externalJudge: true,
    })
    const prep2 = await client.prepare({
      sessionId: 'oc-sess-1',
      harness: 'opencode',
      trigger: 'tool_error',
      cwd: '/work',
    })
    expect(prep2?.shouldJudge).toBe(true)

    const toastVerdict = await client.recordVerdict({
      sessionId: 'oc-sess-1',
      rawOutput: JSON.stringify({
        action: 'toast',
        threadId: 'thr-oc-2',
        harness: 'codex',
        timestamp: '2026-12-09T03:00Z',
        summary: 'Check journalctl --user -u linegoup-vestaboard.service.',
      }),
    })
    expect(toastVerdict?.delivery?.kind).toBe('toast')
    expect(toastVerdict?.delivery?.text).toContain('thr-oc-2')
  })

  test('pushes proactively via agentapi for AGY App and falls back to queue if push returns false', async () => {
    const dir = makeTempDir('atuin-sidecar-push-')
    const socketPath = join(dir, 'sidecar.sock')
    const pushed: Array<{ id: string; text: string }> = []

    const sidecar = await startSidecarServer({
      socketPath,
      mcp: fakeMcpClient('local', []),
      judge: {
        name: 'mock',
        judge: async () =>
          JSON.stringify({
            action: 'interrupt',
            threadId: 'thr-push-1',
            harness: 'claude-code',
            timestamp: '2026-12-09T06:00Z',
            summary: 'Use --locked for cargo build.',
          }),
      },
      enableSweep: false,
      retriever: async () => ({
        usedOctavoTools: false,
        bundle: {
          queries: ['cargo'],
          threads: [
            {
              threadId: 'thr-push-1',
              harness: 'claude-code',
              timestamp: '2026-12-09T06:00Z',
              snippet: 'Use --locked',
              inspectTool: 'atuin_threads_read',
            },
          ],
          history: [],
        },
      }),
      pusher: {
        push: async (id, text) => {
          pushed.push({ id, text })
          return true
        },
      },
    })
    runningSidecars.push(sidecar)

    const client = new SidecarClient({ socketPath })
    await client.postEvent({
      sessionId: 'conv-abc',
      harness: 'agy',
      type: 'prompt',
      cwd: '/work',
      text: 'Fix cargo build error',
      meta: { conversationId: 'conv-abc' },
    })

    const ok = await waitUntil(async () => pushed.length === 1)
    expect(ok).toBe(true)
    expect(pushed[0]?.id).toBe('conv-abc')
    expect(pushed[0]?.text).toContain('atuin_threads_read(session_id="thr-push-1")')

    // Since proactive push succeeded, pending queue stays empty (no duplicate injection)
    const drained = await client.drain('conv-abc')
    expect(drained?.deliveries).toEqual([])
  })
})

describe('Antigravity hook.mjs and ctl.mjs subprocesses', () => {
  const hookScript = join(ROOT, 'agy', 'bin', 'hook.mjs')
  const ctlScript = join(ROOT, 'agy', 'bin', 'ctl.mjs')

  function runHook(
    payload: Record<string, unknown>,
    env: Record<string, string>,
  ): Promise<Record<string, unknown>> {
    return new Promise((resolve, reject) => {
      const child = spawn('node', [hookScript], {
        env: { ...process.env, ...env },
        stdio: ['pipe', 'pipe', 'pipe'],
      })
      let stdout = ''
      let stderr = ''
      child.stdout.setEncoding('utf8')
      child.stderr.setEncoding('utf8')
      child.stdout.on('data', chunk => {
        stdout += chunk
      })
      child.stderr.on('data', chunk => {
        stderr += chunk
      })
      child.on('error', reject)
      child.on('close', code => {
        if (code !== 0) {
          reject(new Error(`hook.mjs exited ${code}: ${stderr}`))
          return
        }
        try {
          resolve(JSON.parse(stdout || '{}') as Record<string, unknown>)
        } catch (err) {
          reject(err)
        }
      })
      child.stdin.end(JSON.stringify(payload))
    })
  }

  function runCtl(
    args: string[],
    env: Record<string, string>,
  ): Promise<{ code: number; stdout: string; stderr: string }> {
    return new Promise((resolve, reject) => {
      const child = spawn('node', [ctlScript, ...args], {
        env: { ...process.env, ...env },
        stdio: ['ignore', 'pipe', 'pipe'],
      })
      let stdout = ''
      let stderr = ''
      child.stdout.setEncoding('utf8')
      child.stderr.setEncoding('utf8')
      child.stdout.on('data', chunk => {
        stdout += chunk
      })
      child.stderr.on('data', chunk => {
        stderr += chunk
      })
      child.on('error', reject)
      child.on('close', code => resolve({ code: code ?? -1, stdout, stderr }))
    })
  }

  test('short-circuits immediately when ATUIN_INTERRUPT_EVALUATOR=1', async () => {
    const out = await runHook(
      { hookEventName: 'PreInvocation', conversationId: 'c-1', invocationNum: 0, lastUserInput: 'hi' },
      { ATUIN_INTERRUPT_EVALUATOR: '1', ATUIN_INTERRUPT_SOCKET: '/nonexistent/sidecar.sock' },
    )
    expect(out).toEqual({})
  })

  test('delivers interrupt on PreInvocation, handles Stop continuation guard, and toggles via ctl.mjs', async () => {
    const dir = makeTempDir('atuin-agy-hook-')
    const socketPath = join(dir, 'sidecar.sock')
    let nowMs = 5_000_000

    const sidecar = await startSidecarServer({
      socketPath,
      mcp: fakeMcpClient('octavo', ['atuin']),
      judge: {
        name: 'mock',
        judge: async () => {
          await new Promise(r => setTimeout(r, 80))
          return JSON.stringify({
            action: 'interrupt',
            threadId: 'thr-agy-77',
            author: 'tayIor',
            orgSlug: 'atuin',
            harness: 'claude-code',
            timestamp: '2026-12-09T06:26Z',
            summary: 'Already implemented on feat/login-reset-store.',
            inspectTool: 'get_thread',
          })
        },
      },
      now: () => nowMs,
      enableSweep: false,
      retriever: async () => ({
        usedOctavoTools: true,
        bundle: {
          queries: ['key recovery'],
          threads: [
            {
              threadId: 'thr-agy-77',
              author: 'tayIor',
              orgSlug: 'atuin',
              harness: 'claude-code',
              timestamp: '2026-12-09T06:26Z',
              snippet: 'feat/login-reset-store',
              inspectTool: 'get_thread',
            },
          ],
          history: [],
        },
      }),
      pusher: { push: async () => false },
    })
    runningSidecars.push(sidecar)

    const env = { ATUIN_INTERRUPT_SOCKET: socketPath }

    // 1) SessionStart
    expect(
      await runHook({ hookEventName: 'SessionStart', conversationId: 'agy-1', cwd: '/work' }, env),
    ).toEqual({})

    // 2) PreInvocation(0) triggers background evaluation and returns immediately
    expect(
      await runHook(
        {
          hookEventName: 'PreInvocation',
          conversationId: 'agy-1',
          cwd: '/work',
          invocationNum: 0,
          lastUserInput: 'Build Atuin key recovery',
        },
        env,
      ),
    ).toEqual({})

    // Wait for background evaluation to enqueue delivery
    const ready = await waitUntil(async () => {
      const st = await new SidecarClient({ socketPath }).control({
        sessionId: 'agy-1',
        action: 'status',
      })
      return st?.text.includes('queued=1') ?? false
    })
    expect(ready).toBe(true)

    // 3) Next PreInvocation drains and emits valid protojson injectSteps
    const injected = await runHook(
      { hookEventName: 'PreInvocation', conversationId: 'agy-1', cwd: '/work', invocationNum: 1 },
      env,
    )
    const steps = injected.injectSteps as Array<{
      systemMessage: { systemMessage: string }
    }>
    expect(Array.isArray(steps)).toBe(true)
    expect(steps).toHaveLength(1)
    expect(steps[0]?.systemMessage.systemMessage).toContain('[ATUIN INTERRUPT]')
    expect(steps[0]?.systemMessage.systemMessage).toContain('thr-agy-77')

    // 4) PostToolUse records edits and errors without blocking
    expect(
      await runHook(
        {
          hookEventName: 'PostToolUse',
          conversationId: 'agy-1',
          cwd: '/work',
          toolCall: { id: 't1', name: 'edit_file', args: { Path: '/work/src/main.rs' } },
        },
        env,
      ),
    ).toEqual({})

    // 5) Stop with continuationActive=true never loops
    expect(
      await runHook(
        {
          hookEventName: 'Stop',
          conversationId: 'agy-1',
          cwd: '/work',
          terminationReason: 'NO_TOOL_CALL',
          continuationActive: true,
        },
        env,
      ),
    ).toEqual({})

    // 6) ctl.mjs reports status and toggles off/on
    const statusOut = await runCtl(['status', '--session', 'agy-1'], env)
    expect(statusOut.code).toBe(0)
    expect(statusOut.stdout).toContain('Atuin interrupts: on')
    expect(statusOut.stdout).toContain('edited=1 file(s)')

    const offOut = await runCtl(['off', '--session', 'agy-1'], env)
    expect(offOut.code).toBe(0)
    expect(offOut.stdout).toContain('turned OFF')

    const onOut = await runCtl(['on', '--session', 'agy-1'], env)
    expect(onOut.code).toBe(0)
    expect(onOut.stdout).toContain('turned ON')
  })

  test('drops medium-signal toast for AGY so prompt cache is never broken mid-turn', async () => {
    const dir = makeTempDir('atuin-agy-no-toast-')
    const socketPath = join(dir, 'sidecar.sock')
    const sidecar = await startSidecarServer({
      socketPath,
      mcp: fakeMcpClient('octavo', ['atuin']),
      judge: {
        name: 'mock-toast',
        judge: async () =>
          JSON.stringify({
            action: 'toast',
            threadId: 'thr-fyi-1',
            harness: 'claude-code',
            timestamp: '2026-12-08T12:00Z',
            summary: 'Tangential FYI that must not break AGY prompt cache.',
          }),
      },
      enableSweep: false,
      retriever: async () => ({
        usedOctavoTools: true,
        bundle: {
          queries: ['cache'],
          threads: [
            {
              threadId: 'thr-fyi-1',
              harness: 'claude-code',
              timestamp: '2026-12-08T12:00Z',
              snippet: 'FYI',
              inspectTool: 'get_thread',
            },
          ],
          history: [],
        },
      }),
      pusher: { push: async () => false },
    })
    runningSidecars.push(sidecar)

    const env = { ATUIN_INTERRUPT_SOCKET: socketPath }
    await runHook(
      {
        hookEventName: 'PreInvocation',
        conversationId: 'agy-toast-test',
        cwd: '/work',
        invocationNum: 0,
        lastUserInput: 'Build an LRU cache',
      },
      env,
    )
    await new Promise(r => setTimeout(r, 120))
    const nextTurn = await runHook(
      { hookEventName: 'PreInvocation', conversationId: 'agy-toast-test', cwd: '/work', invocationNum: 1 },
      env,
    )
    expect(nextTurn).toEqual({})
  })
})

describe('Sidecar resilience, concurrency, and MCP fault recovery', () => {
  test('serializes concurrent startup attempts on the same Unix socket cleanly', async () => {
    const dir = makeTempDir('atuin-race-')
    const socketPath = join(dir, 'race.sock')

    const attempts = await Promise.allSettled([
      startSidecarServer({ socketPath, mcp: fakeMcpClient('local', []), enableSweep: false }),
      startSidecarServer({ socketPath, mcp: fakeMcpClient('local', []), enableSweep: false }),
      startSidecarServer({ socketPath, mcp: fakeMcpClient('local', []), enableSweep: false }),
      startSidecarServer({ socketPath, mcp: fakeMcpClient('local', []), enableSweep: false }),
    ])

    const winners = attempts.filter(
      (r): r is PromiseFulfilledResult<RunningSidecar> => r.status === 'fulfilled',
    )
    const losers = attempts.filter(r => r.status === 'rejected')
    expect(winners).toHaveLength(1)
    expect(losers).toHaveLength(3)
    runningSidecars.push(winners[0]!.value)

    // Winning server handles 50 concurrent UDS calls + a large 128KB payload cleanly
    const client = new SidecarClient({ socketPath })
    const bigText = 'x'.repeat(128 * 1024)
    const results = await Promise.all([
      ...Array.from({ length: 49 }, () => client.health()),
      client.postEvent({
        sessionId: 'big-sess',
        harness: 'opencode',
        type: 'prompt',
        cwd: '/work',
        text: bigText,
        externalJudge: true,
      }),
    ])
    expect(results.every(r => r !== null)).toBe(true)
  })

  test('AtuinMcpClient automatically reconnects and retries if the MCP child crashes mid-call', async () => {
    const dir = makeTempDir('atuin-mcp-crash-')
    const flagFile = join(dir, 'crashed-once.flag')
    const crashyMcp = join(dir, 'crashy-mcp.mjs')
    writeFileSync(
      crashyMcp,
      `import { existsSync, writeFileSync } from 'node:fs'
import { createInterface } from 'node:readline'
const rl = createInterface({ input: process.stdin })
rl.on('line', line => {
  if (!line.trim()) return
  const msg = JSON.parse(line)
  if (msg.method === 'initialize') {
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'crashy', version: '1' } } }) + '\\n')
  } else if (msg.method === 'tools/list') {
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [{ name: 'search_threads' }] } }) + '\\n')
  } else if (msg.method === 'tools/call') {
    if (!existsSync(${JSON.stringify(flagFile)})) {
      writeFileSync(${JSON.stringify(flagFile)}, '1')
      process.stderr.write('simulated crash!\\n')
      process.exit(1)
    }
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: JSON.stringify({ hits: [{ thread_id: 'recovered-1', title: 'Recovered' }] }) }] } }) + '\\n')
  }
})
`,
      'utf8',
    )

    const mcp = new AtuinMcpClient({ atuinPath: process.execPath, args: [crashyMcp], timeoutMs: 3000 })
    try {
      const res = await mcp.callTool('search_threads', { query: 'test' })
      expect(res.isError).toBe(false)
      expect(res.text).toContain('recovered-1')
    } finally {
      await mcp.close()
    }
  })
})
