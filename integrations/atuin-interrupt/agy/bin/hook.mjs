#!/usr/bin/env node
/**
 * Thin, zero-dependency Antigravity lifecycle hook shim for the shared
 * Atuin Interrupt local sidecar.
 *
 * Reads protojson hook input from stdin, forwards non-blocking events to the
 * sidecar over a local Unix Domain Socket (`~/.atuin/interrupt-sidecar.sock`,
 * auto-starting the sidecar if needed), drains ready interrupts on
 * PreInvocation / Stop, and writes strict protojson output to stdout.
 */

import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { createConnection } from 'node:net'
import { homedir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

// Never recurse when the sidecar itself invokes `agy -p` as the fast judge!
if (process.env.ATUIN_INTERRUPT_EVALUATOR === '1') {
  process.stdout.write('{}')
  process.exit(0)
}

const SOCKET_PATH =
  process.env.ATUIN_INTERRUPT_SOCKET || join(homedir(), '.atuin', 'interrupt-sidecar.sock')

const FILE_EDIT_TOOLS = new Set([
  'edit_file',
  'write_file',
  'replace_file_content',
  'multi_replace_file_content',
  'write_to_file',
  'edit',
  'write',
])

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

function extractEditedPath(toolName, args) {
  if (!FILE_EDIT_TOOLS.has(toolName.toLowerCase())) return null
  if (!args || typeof args !== 'object') return null
  for (const key of ['Path', 'TargetFile', 'file_path', 'path', 'AbsolutePath']) {
    const val = args[key]
    if (typeof val === 'string' && val.trim().length > 0) return val.trim()
  }
  return null
}

function extractTarget(toolName, args) {
  if (!args || typeof args !== 'object') return undefined
  for (const key of ['CommandLine', 'command', 'Path', 'TargetFile', 'file_path', 'Query', 'query']) {
    const val = args[key]
    if (typeof val === 'string' && val.trim().length > 0) return val.trim()
  }
  return undefined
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

  const eventName = typeof payload.hookEventName === 'string' ? payload.hookEventName : ''
  const sessionId =
    typeof payload.conversationId === 'string' && payload.conversationId.trim()
      ? payload.conversationId.trim()
      : 'agy-default'
  const cwd =
    typeof payload.cwd === 'string' && payload.cwd
      ? payload.cwd
      : Array.isArray(payload.workspacePaths) && typeof payload.workspacePaths[0] === 'string'
        ? payload.workspacePaths[0]
        : ''
  const meta = {
    conversationId: sessionId,
    ...(process.env.ANTIGRAVITY_PROJECT_ID ? { projectId: process.env.ANTIGRAVITY_PROJECT_ID } : {}),
  }

  // Fast-path PostToolUse: skip all socket I/O if this tool was neither a file edit nor an error.
  if (eventName === 'PostToolUse') {
    const toolCall = payload.toolCall && typeof payload.toolCall === 'object' ? payload.toolCall : {}
    const toolName = typeof toolCall.name === 'string' ? toolCall.name : 'unknown'
    const args = toolCall.args && typeof toolCall.args === 'object' ? toolCall.args : {}
    const edited = extractEditedPath(toolName, args)
    const hasError = typeof payload.error === 'string' && payload.error.trim().length > 0
    if (!edited && !hasError) {
      emit({})
      return
    }
    const ready = await ensureSidecar(false)
    if (!ready) {
      emit({})
      return
    }
    if (edited) {
      await ipcCall('event', {
        sessionId,
        harness: 'agy',
        type: 'tool_edit',
        cwd,
        filePath: edited,
        meta,
      })
    }
    if (hasError) {
      await ipcCall('event', {
        sessionId,
        harness: 'agy',
        type: 'tool_error',
        cwd,
        tool: toolName,
        target: extractTarget(toolName, args),
        error: payload.error,
        meta,
      })
    }
    emit({})
    return
  }

  // Fast-path mid-turn PreInvocation (invocationNum > 0): single UDS `drain` call, no extra health ping.
  if (eventName === 'PreInvocation') {
    const invocationNum = typeof payload.invocationNum === 'number' ? payload.invocationNum : 0
    if (invocationNum === 0) {
      const ready = await ensureSidecar(true)
      if (!ready) {
        emit({})
        return
      }
      if (typeof payload.lastUserInput === 'string' && payload.lastUserInput.trim()) {
        await ipcCall('event', {
          sessionId,
          harness: 'agy',
          type: 'prompt',
          cwd,
          text: payload.lastUserInput,
          meta,
        })
      }
    }

    const drained = await ipcCall('drain', { sessionId }, 500)
    const deliveries = Array.isArray(drained?.deliveries) ? drained.deliveries : []
    // Strictly inject high-signal `interrupt` deliveries ONLY.
    // Never inject medium-signal `toast`s as `systemMessage` (they break prompt prefix caching
    // and add latency/cost without warranting a mid-turn interruption).
    const injectSteps = deliveries
      .filter(d => d && d.kind === 'interrupt' && typeof d.text === 'string' && d.text.trim())
      .map(d => ({ systemMessage: { systemMessage: d.text } }))
    emit(injectSteps.length > 0 ? { injectSteps } : {})
    return
  }

  const shouldAutoStart = eventName === 'SessionStart'
  const ready = await ensureSidecar(shouldAutoStart)
  if (!ready) {
    emit({})
    return
  }

  if (eventName === 'SessionStart') {
    await ipcCall('event', {
      sessionId,
      harness: 'agy',
      type: 'session_start',
      cwd,
      meta,
    })
    emit({})
    return
  }

  if (eventName === 'Stop') {
    const reason = typeof payload.terminationReason === 'string' ? payload.terminationReason : ''
    const isAborted = reason === 'USER_CANCELED'
    const continuationActive = payload.continuationActive === true

    await ipcCall('event', {
      sessionId,
      harness: 'agy',
      type: 'turn_complete',
      cwd,
      isAborted,
      meta,
    })

    // Only surface a ready interrupt on normal stop (never loop when continuation is already active)
    if (!isAborted && !continuationActive && reason === 'NO_TOOL_CALL') {
      const drained = await ipcCall('drain', { sessionId }, 500)
      const deliveries = Array.isArray(drained?.deliveries) ? drained.deliveries : []
      const interrupt = deliveries.find(d => d.kind === 'interrupt')
      if (interrupt) {
        emit({ decision: 'continue', reason: interrupt.text })
        return
      }
    }

    emit({})
    return
  }

  emit({})
}

main().catch(() => {
  emit({})
})
