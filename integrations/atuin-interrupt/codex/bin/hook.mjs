#!/usr/bin/env node
/**
 * Thin, zero-dependency Codex lifecycle hook shim for the shared
 * Atuin Interrupt local sidecar.
 *
 * Reads Codex hook JSON from stdin (`SessionStart`, `UserPromptSubmit`,
 * `PreToolUse`, `PostToolUse`, `Stop`), forwards non-blocking events to the
 * shared Unix domain socket sidecar (`~/.atuin/interrupt-sidecar.sock`,
 * auto-starting the sidecar on `SessionStart`/`UserPromptSubmit` if needed),
 * drains ready high-signal `interrupt`s into Codex's native `additionalContext`
 * or single-shot `Stop` continuation, and writes strict Codex hook JSON to stdout.
 */

import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { createConnection } from 'node:net'
import { homedir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import {
  buildCodexHookOutput,
  extractEditedPaths,
  extractToolError,
  extractToolTarget,
} from '../helpers.mjs'

// Never recurse when the sidecar (or another evaluator) invokes `codex` as a judge!
if (process.env.ATUIN_INTERRUPT_EVALUATOR === '1') {
  process.stdout.write('{}')
  process.exit(0)
}

const SOCKET_PATH =
  process.env.ATUIN_INTERRUPT_SOCKET || join(homedir(), '.atuin', 'interrupt-sidecar.sock')

function resolveBunBinary() {
  if (process.env.ATUIN_INTERRUPT_BUN && existsSync(process.env.ATUIN_INTERRUPT_BUN)) {
    return process.env.ATUIN_INTERRUPT_BUN
  }
  const candidates = [
    join(homedir(), '.bun', 'bin', 'bun'),
    '/opt/homebrew/bin/bun',
    '/usr/local/bin/bun',
    '/usr/bin/bun',
  ]
  for (const c of candidates) {
    if (existsSync(c)) return c
  }
  return 'bun'
}

function resolveSidecarScript() {
  if (process.env.ATUIN_INTERRUPT_SIDECAR && existsSync(process.env.ATUIN_INTERRUPT_SIDECAR)) {
    return process.env.ATUIN_INTERRUPT_SIDECAR
  }
  const here = dirname(fileURLToPath(import.meta.url))
  const candidates = [
    resolve(here, '..', '..', 'scripts', 'atuin-interrupt-sidecar.mjs'),
    join(homedir(), '.local', 'bin', 'atuin-interrupt-sidecar'),
  ]
  for (const c of candidates) {
    if (existsSync(c)) return c
  }
  return null
}

function ipcCall(op, payload, timeoutMs = 800) {
  return new Promise(resolvePromise => {
    if (!existsSync(SOCKET_PATH)) {
      resolvePromise(null)
      return
    }
    let settled = false
    let buf = ''
    const finish = val => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      resolvePromise(val)
    }

    const conn = createConnection(SOCKET_PATH)
    const timer = setTimeout(() => {
      conn.destroy()
      finish(null)
    }, timeoutMs)
    timer.unref?.()

    conn.setEncoding('utf8')
    conn.once('connect', () => {
      conn.write(JSON.stringify(payload !== undefined ? { op, payload } : { op }) + '\n')
    })
    conn.on('data', chunk => {
      buf += chunk
      const nl = buf.indexOf('\n')
      if (nl !== -1) {
        const raw = buf.slice(0, nl).trim()
        conn.end()
        try {
          const parsed = JSON.parse(raw)
          finish(parsed && parsed.ok ? parsed.data : null)
        } catch {
          finish(null)
        }
      }
    })
    conn.once('end', () => {
      if (settled) return
      try {
        const parsed = JSON.parse(buf.trim())
        finish(parsed && parsed.ok ? parsed.data : null)
      } catch {
        finish(null)
      }
    })
    conn.once('error', () => finish(null))
  })
}

async function ensureSidecar(allowSpawn) {
  const health = await ipcCall('health', undefined, 300)
  if (health && health.ok) return true
  if (!allowSpawn) return false

  const script = resolveSidecarScript()
  if (!script) return false

  try {
    const child = spawn(resolveBunBinary(), [script, 'start'], {
      detached: true,
      stdio: 'ignore',
      env: { ...process.env, ATUIN_INTERRUPT_SOCKET: SOCKET_PATH },
    })
    child.unref()
  } catch {
    return false
  }

  for (let i = 0; i < 20; i += 1) {
    await new Promise(r => setTimeout(r, 100))
    const fresh = await ipcCall('health', undefined, 250)
    if (fresh && fresh.ok) return true
  }
  return false
}

async function readStdin() {
  const chunks = []
  for await (const chunk of process.stdin) {
    chunks.push(chunk)
  }
  const raw = Buffer.concat(chunks).toString('utf8').trim()
  if (!raw) return {}
  return JSON.parse(raw)
}

function emit(obj) {
  process.stdout.write(JSON.stringify(obj))
}

async function main() {
  let payload
  try {
    payload = await readStdin()
  } catch {
    emit({})
    return
  }

  const eventName =
    typeof payload.hook_event_name === 'string'
      ? payload.hook_event_name
      : typeof payload.hookEventName === 'string'
        ? payload.hookEventName
        : ''

  const sessionId =
    typeof payload.session_id === 'string' && payload.session_id.trim()
      ? payload.session_id.trim()
      : 'codex-default'

  const cwd = typeof payload.cwd === 'string' && payload.cwd ? payload.cwd : ''

  // Fast-path PreToolUse: single UDS `drain` call (no health ping, no spawning).
  // Returns `{}` in <2ms when nothing is ready, preserving prompt prefix cache.
  if (eventName === 'PreToolUse') {
    const drained = await ipcCall('drain', { sessionId }, 300)
    emit(buildCodexHookOutput('PreToolUse', drained?.deliveries))
    return
  }

  // PostToolUse / PostToolUseFailure: record file edits & failures (non-blocking)
  // and drain any ready high-signal interrupt into `additionalContext`.
  if (eventName === 'PostToolUse' || eventName === 'PostToolUseFailure') {
    if (!existsSync(SOCKET_PATH)) {
      emit({})
      return
    }

    const toolName = typeof payload.tool_name === 'string' ? payload.tool_name : 'unknown'
    const toolInput = payload.tool_input
    const editedPaths = extractEditedPaths(toolName, toolInput)
    const toolError = extractToolError(
      toolName,
      payload.tool_response,
      payload.transcript_path,
      payload.tool_use_id,
      payload.error,
    )

    for (const filePath of editedPaths) {
      await ipcCall(
        'event',
        {
          sessionId,
          harness: 'codex',
          type: 'tool_edit',
          cwd,
          filePath,
        },
        300,
      )
    }

    if (toolError) {
      await ipcCall(
        'event',
        {
          sessionId,
          harness: 'codex',
          type: 'tool_error',
          cwd,
          tool: toolName,
          target: extractToolTarget(toolName, toolInput),
          error: toolError,
        },
        300,
      )
    }

    if (eventName === 'PostToolUse') {
      const drained = await ipcCall('drain', { sessionId }, 300)
      emit(buildCodexHookOutput('PostToolUse', drained?.deliveries))
      return
    }

    emit({})
    return
  }

  // Stop: single-shot loop guard (`stop_hook_active`) prevents infinite continuation.
  if (eventName === 'Stop') {
    const stopHookActive = payload.stop_hook_active === true
    if (stopHookActive) {
      emit({})
      return
    }

    if (!existsSync(SOCKET_PATH)) {
      emit({})
      return
    }

    const lastMessage =
      typeof payload.last_assistant_message === 'string' && payload.last_assistant_message.trim()
        ? payload.last_assistant_message
        : undefined

    await ipcCall(
      'event',
      {
        sessionId,
        harness: 'codex',
        type: 'turn_complete',
        cwd,
        ...(lastMessage ? { text: lastMessage } : {}),
        isAborted: false,
      },
      500,
    )

    const drained = await ipcCall('drain', { sessionId }, 500)
    emit(buildCodexHookOutput('Stop', drained?.deliveries, { stopHookActive }))
    return
  }

  // SessionStart / UserPromptSubmit: ensure shared sidecar is running.
  const shouldAutoStart = eventName === 'SessionStart' || eventName === 'UserPromptSubmit'
  const ready = await ensureSidecar(shouldAutoStart)
  if (!ready) {
    emit({})
    return
  }

  if (eventName === 'SessionStart') {
    await ipcCall('event', {
      sessionId,
      harness: 'codex',
      type: 'session_start',
      cwd,
    })
    emit({})
    return
  }

  if (eventName === 'UserPromptSubmit') {
    const promptText = typeof payload.prompt === 'string' ? payload.prompt : ''
    if (promptText.trim()) {
      await ipcCall('event', {
        sessionId,
        harness: 'codex',
        type: 'prompt',
        cwd,
        text: promptText,
      })
    }

    const drained = await ipcCall('drain', { sessionId }, 500)
    emit(buildCodexHookOutput('UserPromptSubmit', drained?.deliveries))
    return
  }

  emit({})
}

main().catch(() => {
  emit({})
})
