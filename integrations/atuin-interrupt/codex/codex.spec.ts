import { afterEach, describe, expect, test } from 'bun:test'
import { spawn, spawnSync } from 'node:child_process'
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'

import { SidecarClient } from '../sidecar/client'
import { CliJudgeBackend } from '../sidecar/judge'
import type { AtuinMcpClient } from '../sidecar/mcp-client'
import { startSidecarServer, type RunningSidecar } from '../sidecar/server'
import {
  buildCodexHookOutput,
  CODEX_HOOK_SPECS,
  codexHookHash,
  extractEditedPaths,
  extractToolError,
  extractToolTarget,
  parseApplyPatchPaths,
  readCodexTranscriptExitCode,
  removeCodexTrustFromToml,
  upsertCodexTrustInToml,
} from './helpers.mjs'

const ROOT = resolve(import.meta.dir, '..')
const HOOK_SCRIPT = join(ROOT, 'codex', 'bin', 'hook.mjs')
const CTL_SCRIPT = join(ROOT, 'codex', 'bin', 'ctl.mjs')
const INSTALLER = join(ROOT, 'scripts', 'install.mjs')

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

function fakeMcpClient(
  mode: 'local' | 'octavo' = 'octavo',
  orgSlugs: string[] = ['atuin'],
): AtuinMcpClient {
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

describe('Codex helpers', () => {
  test('codexHookHash matches exact Codex (>= 0.160) SHA-256 trust hashes with and without matchers', () => {
    // Reference hashes verified against codex 0.160.1 (hook_trust.rs) & codex 0.171.0 hooks/list
    expect(codexHookHash('pre_tool_use', '^Bash$', '/opt/atuin/bin/atuin hook codex', 600)).toBe(
      'sha256:3b981b43c4878ddcca45ed5c03b71b76508a73e7c8492cdb3266c0867adade82',
    )
    expect(codexHookHash('post_tool_use', '^Bash$', '/opt/atuin/bin/atuin hook codex', 600)).toBe(
      'sha256:274cc2128367ee69da364e7677ebe7489cc8f29de94635225f2e40735e09e642',
    )
    expect(codexHookHash('pre_tool_use', '.*', 'node /tmp/h.mjs', 5)).toBe(
      'sha256:c7048b226a23356304eddfdd45993a939eb608f48285436542344706e714b421',
    )
    expect(codexHookHash('post_tool_use', '.*', 'node /tmp/h.mjs', 5)).toBe(
      'sha256:193abf3595b6cf4b431276ad0554d22f1a12312ba8dc705dd9518eaa4231d54c',
    )
    expect(codexHookHash('session_start', '.*', 'node /tmp/h.mjs', 5)).toBe(
      'sha256:e247ca28bc8bf50934e767f2fcb78e141535533b218505759b0a18af43532ac4',
    )
    expect(codexHookHash('user_prompt_submit', null, 'node /tmp/h.mjs', 5)).toBe(
      'sha256:45fb0de08b0b168716f1e4a8000a877785103f2143dc9d6b1ed69563738c6a2f',
    )
    expect(codexHookHash('stop', null, 'node /tmp/h.mjs', 5)).toBe(
      'sha256:4a265d02852171780f9419acdc37fc901ca9f41c89a4092b2e38b7bea8d08313',
    )
  })

  test('parseApplyPatchPaths and extractEditedPaths handle apply_patch and standard file-edit tools', () => {
    const patch = [
      '*** Begin Patch',
      '*** Update File: src/auth/login.rs',
      '@@',
      '-old',
      '+new',
      '*** Add File: src/auth/reset.rs',
      '+pub fn reset() {}',
      '*** End Patch',
    ].join('\n')

    expect(parseApplyPatchPaths(patch)).toEqual(['src/auth/login.rs', 'src/auth/reset.rs'])
    expect(extractEditedPaths('apply_patch', { command: patch })).toEqual([
      'src/auth/login.rs',
      'src/auth/reset.rs',
    ])
    expect(extractEditedPaths('apply_patch', { input: patch })).toEqual([
      'src/auth/login.rs',
      'src/auth/reset.rs',
    ])
    expect(extractEditedPaths('apply_patch', patch)).toEqual([
      'src/auth/login.rs',
      'src/auth/reset.rs',
    ])
    expect(extractEditedPaths('edit_file', { file_path: '/repo/src/lib.rs' })).toEqual([
      '/repo/src/lib.rs',
    ])
    expect(extractEditedPaths('Bash', { command: 'cargo test' })).toEqual([])
    expect(extractToolTarget('Bash', { command: 'cargo test --locked' })).toBe('cargo test --locked')
    expect(extractToolTarget('apply_patch', { command: patch })).toBe('src/auth/login.rs')
    expect(extractToolTarget('apply_patch', patch)).toBe('src/auth/login.rs')
  })

  test('extractToolError reads non-zero exit codes from structured responses and Codex JSONL transcripts', () => {
    const dir = makeTempDir('codex-transcript-')
    const transcript = join(dir, 'rollout.jsonl')
    writeFileSync(
      transcript,
      [
        JSON.stringify({ type: 'CommandExecution', id: 'call_ok', exit_code: 0 }),
        JSON.stringify({ type: 'CommandExecution', id: 'call_fail', exit_code: 101 }),
      ].join('\n') + '\n',
      'utf8',
    )

    expect(readCodexTranscriptExitCode(transcript, 'call_ok')).toBe(0)
    expect(readCodexTranscriptExitCode(transcript, 'call_fail')).toBe(101)
    expect(readCodexTranscriptExitCode(transcript, 'missing')).toBeNull()

    // Bare string Bash response: exit 0 -> null, exit 101 -> error string
    expect(extractToolError('Bash', 'all tests passed', transcript, 'call_ok')).toBeNull()
    expect(
      extractToolError('Bash', 'error[E0308]: mismatched types', transcript, 'call_fail'),
    ).toBe('error[E0308]: mismatched types')

    // Structured object responses
    expect(extractToolError('mcp__atuin__get', { isError: true, error: 'not found' })).toBe(
      'not found',
    )
    expect(extractToolError('Bash', { exit_code: 2, stderr: 'bad flag' })).toBe('bad flag')
    expect(extractToolError('Bash', { exit_code: 0, output: 'ok' })).toBeNull()
  })

  test('buildCodexHookOutput injects only high-signal interrupts and guards Stop loops', () => {
    const toastOnly = [{ kind: 'toast', text: 'FYI only' }]
    const interrupt = [{ kind: 'interrupt', text: '[ATUIN INTERRUPT] Found fix in thr-1' }]

    expect(buildCodexHookOutput('UserPromptSubmit', toastOnly)).toEqual({})
    expect(buildCodexHookOutput('PreToolUse', toastOnly)).toEqual({})
    expect(buildCodexHookOutput('PostToolUse', toastOnly)).toEqual({})
    expect(buildCodexHookOutput('Stop', toastOnly)).toEqual({})

    expect(buildCodexHookOutput('UserPromptSubmit', interrupt)).toEqual({
      hookSpecificOutput: {
        hookEventName: 'UserPromptSubmit',
        additionalContext: '[ATUIN INTERRUPT] Found fix in thr-1',
      },
    })
    expect(buildCodexHookOutput('PreToolUse', interrupt)).toEqual({
      hookSpecificOutput: {
        hookEventName: 'PreToolUse',
        additionalContext: '[ATUIN INTERRUPT] Found fix in thr-1',
      },
    })
    expect(buildCodexHookOutput('PostToolUse', interrupt)).toEqual({
      hookSpecificOutput: {
        hookEventName: 'PostToolUse',
        additionalContext: '[ATUIN INTERRUPT] Found fix in thr-1',
      },
    })

    // Stop blocks once when stopHookActive=false, never loops when stopHookActive=true
    expect(buildCodexHookOutput('Stop', interrupt, { stopHookActive: false })).toEqual({
      decision: 'block',
      reason: '[ATUIN INTERRUPT] Found fix in thr-1',
    })
    expect(buildCodexHookOutput('Stop', interrupt, { stopHookActive: true })).toEqual({})
  })

  test('TOML trust helpers preserve existing config and remove only targeted hook keys', () => {
    const initial = [
      '# User comment',
      '[mcp_servers.atuin]',
      'command = "/usr/bin/atuin"',
      'args = ["mcp"]',
      '',
      '[hooks.state."/home/u/.codex/hooks.json:pre_tool_use:0:0"]',
      'trusted_hash = "sha256:keep-atuin"',
      '',
    ].join('\n')

    const added = upsertCodexTrustInToml(initial, [
      { key: '/home/u/.codex/hooks.json:pre_tool_use:1:0', hash: 'sha256:ours-1' },
      { key: '/home/u/.codex/hooks.json:stop:0:0', hash: 'sha256:ours-2' },
    ])
    expect(added.changed).toBe(true)
    expect(added.text).toContain('# User comment')
    expect(added.text).toContain('trusted_hash = "sha256:keep-atuin"')
    expect(added.text).toContain('trusted_hash = "sha256:ours-1"')
    expect(added.text).toContain('trusted_hash = "sha256:ours-2"')

    // Re-applying same entries is a no-op
    const idempotent = upsertCodexTrustInToml(added.text, [
      { key: '/home/u/.codex/hooks.json:pre_tool_use:1:0', hash: 'sha256:ours-1' },
      { key: '/home/u/.codex/hooks.json:stop:0:0', hash: 'sha256:ours-2' },
    ])
    expect(idempotent.changed).toBe(false)

    // Removing only our keys leaves existing hooks.state & mcp_servers intact
    const removed = removeCodexTrustFromToml(added.text, [
      '/home/u/.codex/hooks.json:pre_tool_use:1:0',
      '/home/u/.codex/hooks.json:stop:0:0',
    ])
    expect(removed.changed).toBe(true)
    expect(removed.text).toContain('trusted_hash = "sha256:keep-atuin"')
    expect(removed.text).toContain('[mcp_servers.atuin]')
    expect(removed.text).not.toContain('sha256:ours-1')
    expect(removed.text).not.toContain('sha256:ours-2')

    // Refuses inline hooks table cleanly rather than corrupting TOML
    expect(() =>
      upsertCodexTrustInToml('hooks = { state = {} }\n', [{ key: 'k', hash: 'sha256:x' }]),
    ).toThrow(/inline/)
  })
})

describe('Codex hook.mjs and ctl.mjs subprocesses', () => {
  function runHook(
    payload: Record<string, unknown>,
    env: Record<string, string>,
  ): Promise<Record<string, unknown>> {
    return new Promise((resolvePromise, reject) => {
      const child = spawn('node', [HOOK_SCRIPT], {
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
          reject(new Error(`codex hook.mjs exited ${code}: ${stderr}`))
          return
        }
        try {
          resolvePromise(JSON.parse(stdout || '{}') as Record<string, unknown>)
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
    return new Promise((resolvePromise, reject) => {
      const child = spawn('node', [CTL_SCRIPT, ...args], {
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
      child.on('close', code => resolvePromise({ code: code ?? -1, stdout, stderr }))
    })
  }

  test('short-circuits immediately when ATUIN_INTERRUPT_EVALUATOR=1', async () => {
    const out = await runHook(
      {
        hook_event_name: 'UserPromptSubmit',
        session_id: 'cx-eval-1',
        cwd: '/work',
        prompt: 'Judge prompt that must never recurse',
      },
      { ATUIN_INTERRUPT_EVALUATOR: '1', ATUIN_INTERRUPT_SOCKET: '/nonexistent/sidecar.sock' },
    )
    expect(out).toEqual({})
  })

  test('delivers interrupt via PreToolUse additionalContext, records edits/errors on PostToolUse, and guards Stop loops', async () => {
    const dir = makeTempDir('atuin-codex-hook-')
    const socketPath = join(dir, 'sidecar.sock')
    let nowMs = 6_000_000
    let threadSeq = 1

    const sidecar = await startSidecarServer({
      socketPath,
      mcp: fakeMcpClient('octavo', ['atuin']),
      judge: {
        name: 'mock-codex-judge',
        judge: async () => {
          await new Promise(r => setTimeout(r, 60))
          const id = `thr-cx-${threadSeq}`
          threadSeq += 1
          return JSON.stringify({
            action: 'interrupt',
            threadId: id,
            author: 'tayIor',
            orgSlug: 'atuin',
            harness: 'claude-code',
            timestamp: '2026-12-10T10:00Z',
            summary: `Grounded prior fix for ${id}.`,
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
              threadId: `thr-cx-${threadSeq}`,
              author: 'tayIor',
              orgSlug: 'atuin',
              harness: 'claude-code',
              timestamp: '2026-12-10T10:00Z',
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

    // 1) SessionStart registers cleanly and returns {}
    expect(
      await runHook(
        { hook_event_name: 'SessionStart', session_id: 'cx-1', cwd: '/work', source: 'startup' },
        env,
      ),
    ).toEqual({})

    // 2) UserPromptSubmit queues background eval and returns immediately (non-blocking)
    expect(
      await runHook(
        {
          hook_event_name: 'UserPromptSubmit',
          session_id: 'cx-1',
          cwd: '/work',
          prompt: 'Design Atuin key recovery',
        },
        env,
      ),
    ).toEqual({})

    // Wait for background eval to enqueue delivery
    const ready = await waitUntil(async () => {
      const st = await new SidecarClient({ socketPath }).control({
        sessionId: 'cx-1',
        action: 'status',
      })
      return st?.text.includes('queued=1') ?? false
    })
    expect(ready).toBe(true)

    // 3) PreToolUse drains and emits Codex hookSpecificOutput.additionalContext
    const injected = await runHook(
      {
        hook_event_name: 'PreToolUse',
        session_id: 'cx-1',
        cwd: '/work',
        tool_name: 'Bash',
        tool_input: { command: 'cargo test' },
        tool_use_id: 'tu_1',
      },
      env,
    )
    const hso = injected.hookSpecificOutput as {
      hookEventName: string
      additionalContext: string
    }
    expect(hso?.hookEventName).toBe('PreToolUse')
    expect(hso?.additionalContext).toContain('[ATUIN INTERRUPT]')
    expect(hso?.additionalContext).toContain('thr-cx-1')

    // 4) Subsequent PreToolUse when empty returns {} immediately
    expect(
      await runHook(
        {
          hook_event_name: 'PreToolUse',
          session_id: 'cx-1',
          cwd: '/work',
          tool_name: 'Bash',
          tool_input: { command: 'ls' },
          tool_use_id: 'tu_2',
        },
        env,
      ),
    ).toEqual({})

    // 5) PostToolUse records apply_patch edits and Bash transcript failure
    const transcript = join(dir, 'codex-rollout.jsonl')
    writeFileSync(
      transcript,
      JSON.stringify({ type: 'CommandExecution', id: 'tu_fail', exit_code: 1 }) + '\n',
      'utf8',
    )
    expect(
      await runHook(
        {
          hook_event_name: 'PostToolUse',
          session_id: 'cx-1',
          cwd: '/work',
          tool_name: 'apply_patch',
          tool_input: { input: '*** Begin Patch\n*** Update File: /work/src/main.rs\n*** End Patch' },
          tool_response: 'Success',
          tool_use_id: 'tu_patch',
          transcript_path: transcript,
        },
        env,
      ),
    ).toEqual({})

    // Advance clock past 4-minute cooldown, then trigger tool_error on PostToolUse
    nowMs += 300_000
    expect(
      await runHook(
        {
          hook_event_name: 'PostToolUse',
          session_id: 'cx-1',
          cwd: '/work',
          tool_name: 'Bash',
          tool_input: { command: 'cargo check' },
          tool_response: 'error[E0433]: failed to resolve',
          tool_use_id: 'tu_fail',
          transcript_path: transcript,
        },
        env,
      ),
    ).toEqual({})

    const ready2 = await waitUntil(async () => {
      const st = await new SidecarClient({ socketPath }).control({
        sessionId: 'cx-1',
        action: 'status',
      })
      return st?.text.includes('queued=1') ?? false
    })
    expect(ready2).toBe(true)

    // 6) Stop delivers queued interrupt once via decision: "block"
    const stopOut = await runHook(
      {
        hook_event_name: 'Stop',
        session_id: 'cx-1',
        cwd: '/work',
        last_assistant_message: 'Done checking.',
        stop_hook_active: false,
      },
      env,
    )
    expect(stopOut.decision).toBe('block')
    expect(stopOut.reason).toContain('[ATUIN INTERRUPT]')
    expect(stopOut.reason).toContain('thr-cx-2')

    // 7) Stop with stop_hook_active=true ALWAYS returns {} (never loops)
    expect(
      await runHook(
        {
          hook_event_name: 'Stop',
          session_id: 'cx-1',
          cwd: '/work',
          last_assistant_message: 'Accounted for interrupt.',
          stop_hook_active: true,
        },
        env,
      ),
    ).toEqual({})

    // 8) ctl.mjs reports recorded edit + error and toggles off/on
    const statusOut = await runCtl(['status', '--session', 'cx-1'], env)
    expect(statusOut.code).toBe(0)
    expect(statusOut.stdout).toContain('Atuin interrupts: on')
    expect(statusOut.stdout).toContain('edited=1 file(s)')
    expect(statusOut.stdout).toContain('lastError=Bash')

    const offOut = await runCtl(['off', '--session', 'cx-1'], env)
    expect(offOut.code).toBe(0)
    expect(offOut.stdout).toContain('turned OFF')

    const onOut = await runCtl(['on', '--session', 'cx-1'], env)
    expect(onOut.code).toBe(0)
    expect(onOut.stdout).toContain('turned ON')
  })

  test('drops medium-signal toast for Codex so prompt cache is never broken mid-turn', async () => {
    const dir = makeTempDir('atuin-codex-no-toast-')
    const socketPath = join(dir, 'sidecar.sock')
    const sidecar = await startSidecarServer({
      socketPath,
      mcp: fakeMcpClient('octavo', ['atuin']),
      judge: {
        name: 'mock-toast',
        judge: async () =>
          JSON.stringify({
            action: 'toast',
            threadId: 'thr-cx-fyi-1',
            harness: 'claude-code',
            timestamp: '2026-12-10T10:00Z',
            summary: 'Tangential FYI that must not break Codex prompt cache.',
          }),
      },
      enableSweep: false,
      retriever: async () => ({
        usedOctavoTools: true,
        bundle: {
          queries: ['cache'],
          threads: [
            {
              threadId: 'thr-cx-fyi-1',
              harness: 'claude-code',
              timestamp: '2026-12-10T10:00Z',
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
        hook_event_name: 'UserPromptSubmit',
        session_id: 'cx-toast-test',
        cwd: '/work',
        prompt: 'Build an LRU cache',
      },
      env,
    )
    await new Promise(r => setTimeout(r, 120))

    expect(
      await runHook(
        {
          hook_event_name: 'PreToolUse',
          session_id: 'cx-toast-test',
          cwd: '/work',
          tool_name: 'Bash',
          tool_input: { command: 'ls' },
          tool_use_id: 'tu_t1',
        },
        env,
      ),
    ).toEqual({})
  })
})

describe('CliJudgeBackend codex runner', () => {
  test('invokes codex exec with ATUIN_INTERRUPT_EVALUATOR=1, --disable hooks, and parses JSONL usage', async () => {
    const dir = makeTempDir('codex-judge-mock-')
    const fakeCodex = join(dir, 'fake-codex')
    const argsCapture = join(dir, 'captured.json')

    writeFileSync(
      fakeCodex,
      `#!/usr/bin/env node
import { writeFileSync } from 'node:fs'
writeFileSync(${JSON.stringify(argsCapture)}, JSON.stringify({
  argv: process.argv.slice(2),
  evaluator: process.env.ATUIN_INTERRUPT_EVALUATOR,
}))
console.log(JSON.stringify({ type: 'thread.started', thread_id: 't1' }))
console.log(JSON.stringify({ type: 'item.completed', item: { id: 'i1', type: 'agent_message', text: '{"action":"silent"}' } }))
console.log(JSON.stringify({ type: 'turn.completed', usage: { input_tokens: 1000, cached_input_tokens: 800, output_tokens: 10 } }))
`,
      'utf8',
    )
    chmodSync(fakeCodex, 0o755)

    const judge = new CliJudgeBackend({
      backend: 'codex',
      codexBin: fakeCodex,
      codexModel: 'gpt-6-luna',
    })

    const res = await judge.judgeDetailed('Evaluate snapshot', 'codex')
    expect(res.text).toBe('{"action":"silent"}')
    expect(res.inputTokens).toBe(1000)
    expect(res.cacheReadTokens).toBe(800)
    expect(res.outputTokens).toBe(10)

    const captured = JSON.parse(readFileSync(argsCapture, 'utf8')) as {
      argv: string[]
      evaluator: string
    }
    expect(captured.evaluator).toBe('1')
    expect(captured.argv).toContain('exec')
    expect(captured.argv).toContain('--ephemeral')
    expect(captured.argv).toContain('--disable')
    expect(captured.argv).toContain('hooks')
    expect(captured.argv).toContain('--json')
    expect(captured.argv).toContain('gpt-6-luna')
  })
})

describe('scripts/install.mjs --codex installer', () => {
  test('dry-run makes no changes; install & uninstall are idempotent and preserve existing Codex hooks and config.toml', () => {
    const fakeHome = makeTempDir('atuin-codex-home-')
    const codexDir = join(fakeHome, '.codex')
    const env = { ...process.env, ATUIN_INTERRUPT_HOME: fakeHome }

    // 1) --dry-run creates nothing
    const dry = spawnSync('node', [INSTALLER, '--codex', '--dry-run'], {
      encoding: 'utf8',
      env,
    })
    expect(dry.status).toBe(0)
    expect(dry.stdout).toContain('(dry-run)')
    expect(existsSync(join(codexDir, 'hooks.json'))).toBe(false)
    expect(existsSync(join(codexDir, 'config.toml'))).toBe(false)

    // 2) Pre-seed Codex with existing `atuin hook codex` hooks + trusted hashes + MCP server
    mkdirSync(codexDir, { recursive: true })
    const realHooksPath = join(realpathSync(codexDir), 'hooks.json')
    const existingHooks = {
      hooks: {
        PreToolUse: [
          {
            matcher: '^Bash$',
            hooks: [{ type: 'command', command: '/opt/atuin/bin/atuin hook codex' }],
          },
        ],
        PostToolUse: [
          {
            matcher: '^Bash$',
            hooks: [{ type: 'command', command: '/opt/atuin/bin/atuin hook codex' }],
          },
        ],
        SessionStart: [
          {
            matcher: '.*',
            hooks: [{ type: 'command', command: '/opt/atuin/bin/atuin hook codex' }],
          },
        ],
      },
    }
    writeFileSync(join(codexDir, 'hooks.json'), JSON.stringify(existingHooks, null, 2) + '\n', 'utf8')

    const existingToml = [
      '[mcp_servers.atuin]',
      'command = "/opt/atuin/bin/atuin"',
      'args = ["mcp"]',
      '',
      `[hooks.state.${JSON.stringify(`${realHooksPath}:pre_tool_use:0:0`)}]`,
      'trusted_hash = "sha256:3b981b43c4878ddcca45ed5c03b71b76508a73e7c8492cdb3266c0867adade82"',
      '',
    ].join('\n')
    writeFileSync(join(codexDir, 'config.toml'), existingToml, 'utf8')

    // 3) Install --codex
    const inst = spawnSync('node', [INSTALLER, '--codex'], { encoding: 'utf8', env })
    expect(inst.status).toBe(0)

    const hooksAfter = JSON.parse(readFileSync(join(codexDir, 'hooks.json'), 'utf8')) as {
      hooks: Record<string, Array<{ matcher?: string; hooks: Array<{ command: string }> }>>
    }
    // Pre-existing `atuin hook codex` stays at index 0; our hook is appended at index 1!
    expect(hooksAfter.hooks.PreToolUse).toHaveLength(2)
    expect(hooksAfter.hooks.PreToolUse?.[0]?.hooks[0]?.command).toBe(
      '/opt/atuin/bin/atuin hook codex',
    )
    expect(hooksAfter.hooks.PreToolUse?.[1]?.hooks[0]?.command).toContain('codex/bin/hook.mjs')
    expect(hooksAfter.hooks.PostToolUse).toHaveLength(2)
    expect(hooksAfter.hooks.SessionStart).toHaveLength(2)
    expect(hooksAfter.hooks.UserPromptSubmit).toHaveLength(1)
    expect(hooksAfter.hooks.Stop).toHaveLength(1)

    const tomlAfter = readFileSync(join(codexDir, 'config.toml'), 'utf8')
    expect(tomlAfter).toContain('[mcp_servers.atuin]')
    expect(tomlAfter).toContain(`${realHooksPath}:pre_tool_use:0:0`)
    expect(tomlAfter).toContain(`${realHooksPath}:pre_tool_use:1:0`)
    expect(tomlAfter).toContain(`${realHooksPath}:post_tool_use:1:0`)
    expect(tomlAfter).toContain(`${realHooksPath}:session_start:1:0`)
    expect(tomlAfter).toContain(`${realHooksPath}:user_prompt_submit:0:0`)
    expect(tomlAfter).toContain(`${realHooksPath}:stop:0:0`)

    // 4) Second install is 100% idempotent
    const inst2 = spawnSync('node', [INSTALLER, '--codex'], { encoding: 'utf8', env })
    expect(inst2.status).toBe(0)
    expect(inst2.stdout).toContain('already registered and trusted')
    expect(readFileSync(join(codexDir, 'config.toml'), 'utf8')).toBe(tomlAfter)
    const hooksAfter2 = JSON.parse(readFileSync(join(codexDir, 'hooks.json'), 'utf8')) as {
      hooks: Record<string, unknown[]>
    }
    for (const spec of CODEX_HOOK_SPECS) {
      expect(hooksAfter2.hooks[spec.eventName]).toEqual(hooksAfter.hooks[spec.eventName])
    }

    // 5) --uninstall removes ONLY our hooks & trust entries, preserving existing Codex config
    const uninst = spawnSync('node', [INSTALLER, '--codex', '--uninstall'], {
      encoding: 'utf8',
      env,
    })
    expect(uninst.status).toBe(0)

    const hooksFinal = JSON.parse(readFileSync(join(codexDir, 'hooks.json'), 'utf8')) as {
      hooks: Record<string, unknown[]>
    }
    expect(hooksFinal.hooks.PreToolUse).toHaveLength(1)
    expect(hooksFinal.hooks.PostToolUse).toHaveLength(1)
    expect(hooksFinal.hooks.SessionStart).toHaveLength(1)
    expect(hooksFinal.hooks.UserPromptSubmit).toBeUndefined()
    expect(hooksFinal.hooks.Stop).toBeUndefined()

    const tomlFinal = readFileSync(join(codexDir, 'config.toml'), 'utf8')
    expect(tomlFinal).toContain('[mcp_servers.atuin]')
    expect(tomlFinal).toContain(`${realHooksPath}:pre_tool_use:0:0`)
    expect(tomlFinal).not.toContain(`${realHooksPath}:pre_tool_use:1:0`)
    expect(tomlFinal).not.toContain(`${realHooksPath}:user_prompt_submit:0:0`)
    expect(tomlFinal).not.toContain(`${realHooksPath}:stop:0:0`)

    // 6) Second uninstall is a clean no-op
    const uninst2 = spawnSync('node', [INSTALLER, '--codex', '--uninstall'], {
      encoding: 'utf8',
      env,
    })
    expect(uninst2.status).toBe(0)
    expect(uninst2.stdout).toContain('hooks not registered')
  })
})
