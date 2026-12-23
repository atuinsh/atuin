/**
 * Persistent stdio JSON-RPC 2.0 client for `atuin mcp`.
 *
 * Shared across all sessions and harnesses connected to the local sidecar.
 * Automatically discovers whether `atuin mcp` is serving local thread tools
 * (`atuin_threads_*`) or Octavo/Hub tools (`search_threads`, `get_thread`,
 * `list_orgs`) and caches organization slugs for team-thread search.
 */

import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process'
import { existsSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { createInterface, type Interface } from 'node:readline'

import { parseOrgSlugs } from '../core/evaluator'

export interface McpCallResult {
  text: string
  isError: boolean
}

export interface AtuinMcpClientOptions {
  atuinPath?: string
  args?: string[]
  cwd?: string
  timeoutMs?: number
}

interface PendingRpc {
  resolve: (value: unknown) => void
  reject: (err: Error) => void
  timer: ReturnType<typeof setTimeout>
}

export function resolveAtuinBinary(explicit?: string): string {
  if (explicit && explicit.trim().length > 0) return explicit.trim()
  if (process.env.ATUIN_PATH && process.env.ATUIN_PATH.trim().length > 0) {
    return process.env.ATUIN_PATH.trim()
  }
  const cargoBin = join(homedir(), '.cargo', 'bin', 'atuin')
  if (existsSync(cargoBin)) return cargoBin
  const atuinBin = join(homedir(), '.atuin', 'bin', 'atuin')
  if (existsSync(atuinBin)) return atuinBin
  return 'atuin'
}

export class AtuinMcpClient {
  readonly #command: string
  readonly #args: string[]
  readonly #cwd?: string
  readonly #timeoutMs: number

  #child: ChildProcessWithoutNullStreams | null = null
  #rl: Interface | null = null
  #nextId = 1
  #pending = new Map<number, PendingRpc>()
  #connecting: Promise<void> | null = null
  #tools = new Set<string>()
  #orgSlugs: string[] = []
  #closed = false

  constructor(options: AtuinMcpClientOptions = {}) {
    this.#command = resolveAtuinBinary(options.atuinPath)
    this.#args = options.args ?? ['mcp']
    this.#cwd = options.cwd
    this.#timeoutMs = options.timeoutMs ?? 15_000
  }

  get mode(): 'local' | 'octavo' | 'disconnected' {
    if (!this.#child) return 'disconnected'
    if (this.#tools.has('search_threads')) return 'octavo'
    if (this.#tools.has('atuin_threads_search')) return 'local'
    return 'disconnected'
  }

  get orgSlugs(): readonly string[] {
    return this.#orgSlugs
  }

  hasTool(name: string): boolean {
    return this.#tools.has(name)
  }

  async ensureConnected(): Promise<void> {
    if (this.#closed) throw new Error('AtuinMcpClient is closed')
    if (this.#child && !this.#child.killed && this.#tools.size > 0) return
    if (this.#connecting) return this.#connecting

    this.#connecting = this.#connect().finally(() => {
      this.#connecting = null
    })
    return this.#connecting
  }

  async #connect(): Promise<void> {
    this.#teardownProcess(new Error('reconnecting'))

    const child = spawn(this.#command, this.#args, {
      cwd: this.#cwd,
      stdio: ['pipe', 'pipe', 'pipe'],
      env: { ...process.env },
    })

    this.#child = child
    // Drain stderr continuously so a chatty MCP subprocess can never fill the
    // OS pipe buffer and deadlock in a long-running sidecar daemon.
    child.stderr.resume()
    const rl = createInterface({ input: child.stdout, crlfDelay: Infinity })
    this.#rl = rl

    rl.on('line', line => {
      const trimmed = line.trim()
      if (!trimmed) return
      try {
        const msg = JSON.parse(trimmed) as {
          id?: number
          result?: unknown
          error?: { message?: string; code?: number }
        }
        if (typeof msg.id === 'number') {
          const pending = this.#pending.get(msg.id)
          if (!pending) return
          this.#pending.delete(msg.id)
          clearTimeout(pending.timer)
          if (msg.error) {
            pending.reject(new Error(msg.error.message ?? `MCP error ${msg.error.code ?? ''}`))
          } else {
            pending.resolve(msg.result)
          }
        }
      } catch {
        // Ignore non-JSON lines if any leak onto stdout
      }
    })

    child.on('exit', code => {
      // Only tear down if this exiting child is still the active process
      // (prevents an old dying process from killing a freshly reconnected child).
      if (this.#child === child) {
        this.#teardownProcess(new Error(`atuin mcp exited (code ${code ?? 'null'})`))
      }
    })
    child.on('error', err => {
      if (this.#child === child) {
        this.#teardownProcess(err)
      }
    })

    await this.#request('initialize', {
      protocolVersion: '2025-03-26',
      capabilities: {},
      clientInfo: { name: 'atuin-interrupt-sidecar', version: '0.1.0' },
    })
    this.#notify('notifications/initialized', {})

    const listed = (await this.#request('tools/list', {})) as {
      tools?: Array<{ name?: string }>
    }
    this.#tools = new Set(
      (listed.tools ?? [])
        .map(t => t.name)
        .filter((name): name is string => typeof name === 'string' && name.length > 0),
    )

    if (this.#tools.has('list_orgs')) {
      try {
        const orgRes = await this.#callToolRaw('list_orgs', {})
        if (!orgRes.isError) {
          this.#orgSlugs = parseOrgSlugs(orgRes.text)
        }
      } catch {
        // Ignore org discovery errors on cold start
      }
    }
  }

  #teardownProcess(reason: Error): void {
    const rl = this.#rl
    this.#rl = null
    if (rl) {
      try {
        rl.close()
      } catch {
        // ignore
      }
    }

    const child = this.#child
    this.#child = null
    this.#tools.clear()
    if (child && !child.killed) {
      try {
        child.kill('SIGTERM')
      } catch {
        // ignore
      }
    }

    for (const [id, pending] of this.#pending.entries()) {
      clearTimeout(pending.timer)
      pending.reject(reason)
      this.#pending.delete(id)
    }
  }

  #notify(method: string, params: Record<string, unknown>): void {
    if (!this.#child || this.#child.killed) return
    const payload = JSON.stringify({ jsonrpc: '2.0', method, params }) + '\n'
    try {
      this.#child.stdin.write(payload)
    } catch {
      // ignore
    }
  }

  #request(method: string, params: Record<string, unknown>): Promise<unknown> {
    if (!this.#child || this.#child.killed) {
      return Promise.reject(new Error('atuin mcp process is not running'))
    }
    const id = this.#nextId++
    const payload = JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n'
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.#pending.delete(id)
        reject(new Error(`atuin mcp ${method} timed out after ${this.#timeoutMs}ms`))
      }, this.#timeoutMs)
      timer.unref?.()

      this.#pending.set(id, { resolve, reject, timer })
      try {
        this.#child!.stdin.write(payload)
      } catch (err) {
        this.#pending.delete(id)
        clearTimeout(timer)
        reject(err instanceof Error ? err : new Error(String(err)))
      }
    })
  }

  async #callToolRaw(name: string, args: Record<string, unknown>): Promise<McpCallResult> {
    const res = (await this.#request('tools/call', { name, arguments: args })) as {
      content?: Array<{ type?: string; text?: string }>
      isError?: boolean
    }
    const text = (res.content ?? [])
      .filter(b => b.type === 'text' && typeof b.text === 'string')
      .map(b => b.text ?? '')
      .join('\n')
    return { text, isError: res.isError === true }
  }

  async callTool(name: string, args: Record<string, unknown>): Promise<McpCallResult> {
    await this.ensureConnected()
    if (!this.#tools.has(name)) {
      return { text: `Tool ${name} not available`, isError: true }
    }
    try {
      return await this.#callToolRaw(name, args)
    } catch (err) {
      // If the MCP child crashed mid-call, reconnect once and retry cleanly.
      if (this.#closed) throw err
      await this.ensureConnected()
      if (!this.#tools.has(name)) {
        return { text: `Tool ${name} not available`, isError: true }
      }
      return this.#callToolRaw(name, args)
    }
  }

  async close(): Promise<void> {
    this.#closed = true
    this.#teardownProcess(new Error('AtuinMcpClient closed'))
  }
}
