/**
 * Lightweight zero-dep Unix Domain Socket NDJSON client + auto-launcher for
 * the shared sidecar. Used by OpenCode plugins, CLI tools, benchmarks, and tests.
 */

import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { createConnection } from 'node:net'
import { homedir } from 'node:os'
import { basename, dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import type {
  ControlRequest,
  ControlResponse,
  DrainResponse,
  HealthResponse,
  IpcOp,
  IpcResponse,
  PrepareRequest,
  PrepareResponse,
  SessionEventPayload,
  SessionEventResponse,
  VerdictRequest,
  VerdictResponse,
} from '../core/protocol'

export function getSocketPath(): string {
  if (process.env.ATUIN_INTERRUPT_SOCKET) {
    return process.env.ATUIN_INTERRUPT_SOCKET
  }
  return join(homedir(), '.atuin', 'interrupt-sidecar.sock')
}

export function udsRequest<T>(
  socketPath: string,
  op: IpcOp,
  payload?: unknown,
  timeoutMs = 1500,
): Promise<T | null> {
  return new Promise(resolvePromise => {
    if (!existsSync(socketPath)) {
      resolvePromise(null)
      return
    }
    let settled = false
    let buf = ''
    const finish = (value: T | null) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      resolvePromise(value)
    }

    const conn = createConnection(socketPath)
    const timer = setTimeout(() => {
      conn.destroy()
      finish(null)
    }, timeoutMs)
    timer.unref?.()

    conn.setEncoding('utf8')
    conn.once('connect', () => {
      const line = JSON.stringify(payload !== undefined ? { op, payload } : { op }) + '\n'
      conn.write(line)
    })
    conn.on('data', (chunk: string) => {
      buf += chunk
      const nl = buf.indexOf('\n')
      if (nl !== -1) {
        const raw = buf.slice(0, nl).trim()
        conn.end()
        try {
          const parsed = JSON.parse(raw) as IpcResponse<T>
          finish(parsed.ok && parsed.data !== undefined ? parsed.data : null)
        } catch {
          finish(null)
        }
      }
    })
    conn.once('end', () => {
      if (settled) return
      const raw = buf.trim()
      if (!raw) {
        finish(null)
        return
      }
      try {
        const parsed = JSON.parse(raw) as IpcResponse<T>
        finish(parsed.ok && parsed.data !== undefined ? parsed.data : null)
      } catch {
        finish(null)
      }
    })
    conn.once('error', () => {
      finish(null)
    })
  })
}

export function resolveSidecarEntrypoint(): string | null {
  const envPath = process.env.ATUIN_INTERRUPT_SIDECAR
  if (envPath && existsSync(envPath)) return envPath

  const here = dirname(fileURLToPath(import.meta.url))
  const candidates = [
    resolve(here, '..', 'scripts', 'atuin-interrupt-sidecar.mjs'),
    join(homedir(), '.local', 'bin', 'atuin-interrupt-sidecar'),
  ]
  for (const c of candidates) {
    if (existsSync(c)) return c
  }
  return null
}

export function resolveBunBinary(): string {
  if (process.env.ATUIN_INTERRUPT_BUN && existsSync(process.env.ATUIN_INTERRUPT_BUN)) {
    return process.env.ATUIN_INTERRUPT_BUN
  }
  // Only reuse process.execPath if running under standalone `bun`, NOT a
  // Bun-compiled host binary like `opencode`!
  const execBase = basename(process.execPath).toLowerCase()
  if (
    typeof (process.versions as Record<string, string | undefined>).bun === 'string' &&
    (execBase === 'bun' || execBase === 'bun.exe')
  ) {
    return process.execPath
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

export class SidecarClient {
  readonly #socketPath: string
  readonly #entrypoint: string | null

  constructor(options?: { socketPath?: string; entrypoint?: string }) {
    this.#socketPath = options?.socketPath ?? getSocketPath()
    this.#entrypoint = options?.entrypoint ?? resolveSidecarEntrypoint()
  }

  get socketPath(): string {
    return this.#socketPath
  }

  async health(timeoutMs = 400): Promise<HealthResponse | null> {
    return udsRequest<HealthResponse>(this.#socketPath, 'health', undefined, timeoutMs)
  }

  async ensureRunning(allowSpawn = true): Promise<string | null> {
    const alive = await this.health(350)
    if (alive?.ok) return this.#socketPath
    if (!allowSpawn || !this.#entrypoint) return null

    try {
      const child = spawn(resolveBunBinary(), [this.#entrypoint, 'start'], {
        detached: true,
        stdio: 'ignore',
        env: {
          ...process.env,
          ATUIN_INTERRUPT_SOCKET: this.#socketPath,
        },
      })
      child.unref()
    } catch {
      return null
    }

    for (let attempt = 0; attempt < 25; attempt += 1) {
      await new Promise(r => setTimeout(r, 100))
      const check = await this.health(250)
      if (check?.ok) return this.#socketPath
    }
    return null
  }

  async postEvent(payload: SessionEventPayload): Promise<SessionEventResponse | null> {
    const sock = await this.ensureRunning()
    if (!sock) return null
    return udsRequest<SessionEventResponse>(sock, 'event', payload, 1000)
  }

  async drain(sessionId: string): Promise<DrainResponse | null> {
    return udsRequest<DrainResponse>(this.#socketPath, 'drain', { sessionId }, 500)
  }

  async prepare(payload: PrepareRequest): Promise<PrepareResponse | null> {
    const sock = await this.ensureRunning()
    if (!sock) return null
    return udsRequest<PrepareResponse>(sock, 'prepare', payload, 15_000)
  }

  async recordVerdict(payload: VerdictRequest): Promise<VerdictResponse | null> {
    return udsRequest<VerdictResponse>(this.#socketPath, 'verdict', payload, 1500)
  }

  async control(payload: ControlRequest): Promise<ControlResponse | null> {
    const sock = await this.ensureRunning(payload.action !== 'status')
    if (!sock) {
      const res = await udsRequest<ControlResponse>(this.#socketPath, 'control', payload, 800)
      return res
    }
    return udsRequest<ControlResponse>(sock, 'control', payload, 800)
  }

  async shutdown(): Promise<boolean> {
    const res = await udsRequest<{ ok: boolean }>(this.#socketPath, 'shutdown', undefined, 800)
    return Boolean(res?.ok)
  }
}
