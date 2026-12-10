/**
 * Shared local Unix Domain Socket (UDS) NDJSON sidecar server.
 *
 * Listens on `~/.atuin/interrupt-sidecar.sock` (mode `0600`, overrideable via
 * `ATUIN_INTERRUPT_SOCKET`) — zero TCP ports, zero HTTP server, owner-only
 * filesystem permissions, sub-millisecond local IPC.
 */

import { chmodSync, closeSync, existsSync, mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createConnection, createServer, type Server, type Socket } from 'node:net'
import { homedir } from 'node:os'
import { dirname, join } from 'node:path'

import type {
  ControlRequest,
  HealthResponse,
  IpcRequest,
  IpcResponse,
  PrepareRequest,
  SessionEventPayload,
  VerdictRequest,
} from '../core/protocol'
import type { ModConfig } from '../core/state'

import { SidecarEngine, type SidecarEngineOptions } from './engine'
import { CliJudgeBackend, type JudgeBackend } from './judge'
import { AtuinMcpClient } from './mcp-client'

const SIDECAR_VERSION = '0.2.0'
const MAX_LINE_BYTES = 1_048_576 // 1 MiB

export function defaultSocketPath(): string {
  if (process.env.ATUIN_INTERRUPT_SOCKET) {
    return process.env.ATUIN_INTERRUPT_SOCKET
  }
  return join(homedir(), '.atuin', 'interrupt-sidecar.sock')
}

function isSocketAlive(socketPath: string, timeoutMs = 200): Promise<boolean> {
  return new Promise(resolve => {
    const conn = createConnection(socketPath)
    const timer = setTimeout(() => {
      conn.destroy()
      resolve(false)
    }, timeoutMs)
    timer.unref?.()
    conn.once('connect', () => {
      clearTimeout(timer)
      conn.end()
      resolve(true)
    })
    conn.once('error', () => {
      clearTimeout(timer)
      resolve(false)
    })
  })
}

export interface StartSidecarOptions {
  socketPath?: string
  mcp?: AtuinMcpClient
  judge?: JudgeBackend
  config?: Partial<ModConfig>
  now?: () => number
  retriever?: SidecarEngineOptions['retriever']
  pusher?: SidecarEngineOptions['pusher']
  enableSweep?: boolean
}

export interface RunningSidecar {
  socketPath: string
  engine: SidecarEngine
  mcp: AtuinMcpClient
  server: Server
  close(): Promise<void>
}

function isPidAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false
  try {
    process.kill(pid, 0)
    return true
  } catch {
    return false
  }
}

async function acquireStartupLock(lockPath: string): Promise<() => void> {
  for (let attempt = 0; attempt < 25; attempt += 1) {
    try {
      const fd = openSync(lockPath, 'wx', 0o600)
      try {
        writeFileSync(fd, `${process.pid}\n`)
      } finally {
        closeSync(fd)
      }
      return () => {
        try {
          rmSync(lockPath, { force: true })
        } catch {
          // ignore
        }
      }
    } catch (err) {
      const code = (err as NodeJS.ErrnoException)?.code
      if (code !== 'EEXIST') throw err
      try {
        const holderPid = Number(readFileSync(lockPath, 'utf8').trim())
        if (holderPid > 0 && !isPidAlive(holderPid)) {
          rmSync(lockPath, { force: true })
          continue
        }
      } catch {
        // Lock just vanished; retry immediately
      }
      await new Promise(r => setTimeout(r, 40))
    }
  }
  throw new Error(`Timed out acquiring sidecar startup lock ${lockPath}`)
}

export async function startSidecarServer(options: StartSidecarOptions = {}): Promise<RunningSidecar> {
  const socketPath = options.socketPath ?? defaultSocketPath()
  if (Buffer.byteLength(socketPath, 'utf8') > 100) {
    throw new Error(`Unix socket path exceeds 100 bytes (${socketPath.length}): ${socketPath}`)
  }
  const startedAtMs = Date.now()

  mkdirSync(dirname(socketPath), { recursive: true, mode: 0o700 })
  const releaseLock = await acquireStartupLock(`${socketPath}.lock`)

  let server: Server | null = null
  let mcp: AtuinMcpClient
  let engine: SidecarEngine
  let closing = false

  const close = async (): Promise<void> => {
    if (closing) return
    closing = true
    engine?.stopSweep()
    if (server) {
      const s = server
      await new Promise<void>(resolve => {
        s.close(() => resolve())
      })
    }
    try {
      rmSync(socketPath, { force: true })
    } catch {
      // ignore
    }
    await mcp?.close()
  }

  try {
    if (existsSync(socketPath)) {
      const alive = await isSocketAlive(socketPath)
      if (alive) {
        throw new Error(`Atuin Interrupt sidecar is already listening on ${socketPath}`)
      }
      // Stale socket left by a crashed process: safe to unlink
      rmSync(socketPath, { force: true })
    }

    mcp = options.mcp ?? new AtuinMcpClient()
    const judge = options.judge ?? new CliJudgeBackend()
    engine = new SidecarEngine({
      mcp,
      judge,
      config: options.config,
      now: options.now,
      retriever: options.retriever,
      pusher: options.pusher,
    })

    if (options.enableSweep !== false) {
      engine.startSweep()
    }

    // Warm `atuin mcp` connection in the background so the socket binds immediately.
    void mcp.ensureConnected().catch(() => {})

    const dispatch = async (req: IpcRequest): Promise<IpcResponse> => {
      switch (req.op) {
        case 'health': {
          const health: HealthResponse = {
            ok: true,
            pid: process.pid,
            version: SIDECAR_VERSION,
            uptimeMs: Date.now() - startedAtMs,
            atuinMode: mcp.mode,
            orgSlugs: [...mcp.orgSlugs],
            sessions: engine.sessionCount,
            judgeBackend: engine.judgeName,
          }
          return { ok: true, data: health }
        }
        case 'event': {
          const body = (req.payload ?? {}) as Partial<SessionEventPayload>
          if (!body.sessionId || !body.type) {
            return { ok: false, error: 'sessionId and type are required' }
          }
          return { ok: true, data: engine.handleEvent(body as SessionEventPayload) }
        }
        case 'drain': {
          const body = (req.payload ?? {}) as { sessionId?: string }
          if (!body.sessionId) {
            return { ok: false, error: 'sessionId is required' }
          }
          return { ok: true, data: engine.drain(body.sessionId) }
        }
        case 'prepare': {
          const body = (req.payload ?? {}) as Partial<PrepareRequest>
          if (!body.sessionId || !body.trigger) {
            return { ok: false, error: 'sessionId and trigger are required' }
          }
          return { ok: true, data: await engine.prepare(body as PrepareRequest) }
        }
        case 'verdict': {
          const body = (req.payload ?? {}) as Partial<VerdictRequest>
          if (!body.sessionId) {
            return { ok: false, error: 'sessionId is required' }
          }
          return { ok: true, data: engine.recordVerdict(body as VerdictRequest) }
        }
        case 'control': {
          const body = (req.payload ?? {}) as Partial<ControlRequest>
          if (body.action !== 'on' && body.action !== 'off' && body.action !== 'status') {
            return { ok: false, error: 'action must be on, off, or status' }
          }
          return { ok: true, data: engine.control(body as ControlRequest) }
        }
        case 'shutdown': {
          setImmediate(() => void close())
          return { ok: true, data: { ok: true } }
        }
        default:
          return { ok: false, error: `unknown op: ${String((req as Record<string, unknown>).op)}` }
      }
    }

    const handleSocket = (socket: Socket) => {
      let buffer = ''
      let handled = false

      const finish = (resp: IpcResponse) => {
        if (handled) return
        handled = true
        try {
          socket.end(JSON.stringify(resp) + '\n')
        } catch {
          socket.destroy()
        }
      }

      const processLine = async (rawLine: string) => {
        let req: IpcRequest
        try {
          req = JSON.parse(rawLine) as IpcRequest
        } catch {
          finish({ ok: false, error: 'invalid JSON request' })
          return
        }
        try {
          const resp = await dispatch(req)
          finish(resp)
        } catch (err) {
          finish({ ok: false, error: err instanceof Error ? err.message : String(err) })
        }
      }

      socket.setEncoding('utf8')
      socket.on('data', (chunk: string) => {
        if (handled) return
        buffer += chunk
        if (Buffer.byteLength(buffer, 'utf8') > MAX_LINE_BYTES) {
          finish({ ok: false, error: 'request too large' })
          return
        }
        const nl = buffer.indexOf('\n')
        if (nl !== -1) {
          const line = buffer.slice(0, nl).trim()
          if (line) {
            void processLine(line)
          } else {
            finish({ ok: false, error: 'empty request' })
          }
        }
      })

      socket.on('end', () => {
        if (handled) return
        const line = buffer.trim()
        if (line) {
          void processLine(line)
        }
      })

      socket.on('error', () => {
        socket.destroy()
      })
    }

    server = createServer(handleSocket)

    await new Promise<void>((resolve, reject) => {
      server!.once('error', reject)
      server!.listen(socketPath, () => {
        server!.off('error', reject)
        resolve()
      })
    })

    try {
      chmodSync(socketPath, 0o600)
    } catch {
      // Best-effort on filesystems without POSIX mode bits
    }

    return {
      socketPath,
      engine,
      mcp,
      server,
      close,
    }
  } finally {
    releaseLock()
  }
}
