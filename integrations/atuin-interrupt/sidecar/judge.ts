/**
 * Pluggable fast-model judge runners for the shared sidecar.
 *
 * Uses the user's existing harness CLI subscription (zero extra API keys):
 * - `agy`: `agy --model gemini-4-hydrogen-low --disable-slash-commands --output-format json -p <prompt>`
 * - `claude`: `claude -p <prompt> --model haiku --max-turns 1 --tools "" --output-format json`
 * - `opencode`: `opencode run --archived --format json -m <model> <prompt>`
 * - `codex`: `codex exec --ephemeral --skip-git-repo-check --sandbox read-only --disable hooks --json -m <model> <prompt>`
 *
 * Always sets `ATUIN_INTERRUPT_EVALUATOR=1` on child processes so harness hooks
 * immediately short-circuit and never recurse.
 */

import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { join } from 'node:path'

import { JUDGE_SYSTEM_PROMPT } from '../core/evaluator'
import type { HarnessName } from '../core/protocol'

export type JudgeBackendName = 'auto' | 'agy' | 'claude' | 'opencode' | 'codex'

export interface JudgeResult {
  text: string
  inputTokens: number
  cacheReadTokens: number
  outputTokens: number
  costUsd: number
  latencyMs: number
}

export interface JudgeBackend {
  readonly name: string
  judge(prompt: string, harness: HarnessName): Promise<string>
  judgeDetailed?(prompt: string, harness: HarnessName): Promise<JudgeResult>
}

export interface CliJudgeOptions {
  backend?: JudgeBackendName
  agyBin?: string
  agyModel?: string
  claudeBin?: string
  claudeModel?: string
  opencodeBin?: string
  opencodeModel?: string
  codexBin?: string
  codexModel?: string
  timeoutMs?: number
}

function findBinary(explicit: string | undefined, candidates: string[], fallback: string): string {
  if (explicit && explicit.trim()) return explicit.trim()
  for (const path of candidates) {
    if (existsSync(path)) return path
  }
  return fallback
}

function runCommand(
  cmd: string,
  args: string[],
  timeoutMs: number,
  cwd?: string,
): Promise<{ code: number | null; stdout: string; stderr: string }> {
  return new Promise((resolve, reject) => {
    let child
    try {
      child = spawn(cmd, args, {
        cwd,
        stdio: ['ignore', 'pipe', 'pipe'],
        env: {
          ...process.env,
          ATUIN_INTERRUPT_EVALUATOR: '1',
        },
      })
    } catch (err) {
      reject(err instanceof Error ? err : new Error(String(err)))
      return
    }

    let stdout = ''
    let stderr = ''
    let settled = false

    const timer = setTimeout(() => {
      if (settled) return
      settled = true
      try {
        child.kill('SIGKILL')
      } catch {
        // ignore
      }
      reject(new Error(`${cmd} judge timed out after ${timeoutMs}ms`))
    }, timeoutMs)
    timer.unref?.()

    child.stdout.setEncoding('utf8')
    child.stderr.setEncoding('utf8')
    child.stdout.on('data', chunk => {
      stdout += chunk
    })
    child.stderr.on('data', chunk => {
      stderr += chunk
    })
    child.on('error', err => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      reject(err)
    })
    child.on('close', code => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      resolve({ code, stdout, stderr })
    })
  })
}

function extractAgyDetailed(stdout: string, latencyMs: number): JudgeResult {
  const lines = stdout.trim().split('\n').reverse()
  for (const line of lines) {
    try {
      const parsed = JSON.parse(line) as {
        response?: unknown
        usage?: { input_tokens?: number; cache_read_tokens?: number; output_tokens?: number }
      }
      if (typeof parsed.response === 'string') {
        const inputTokens = parsed.usage?.input_tokens ?? 0
        const cacheReadTokens = parsed.usage?.cache_read_tokens ?? 0
        const outputTokens = parsed.usage?.output_tokens ?? 0
        // Conservative estimate for fast flash-tier model ($0.15/1M in, $0.0375/1M cached, $0.60/1M out)
        const costUsd =
          (inputTokens * 0.15 + cacheReadTokens * 0.0375 + outputTokens * 0.6) / 1_000_000
        return { text: parsed.response, inputTokens, cacheReadTokens, outputTokens, costUsd, latencyMs }
      }
    } catch {
      // continue
    }
  }
  return { text: stdout.trim(), inputTokens: 0, cacheReadTokens: 0, outputTokens: 0, costUsd: 0, latencyMs }
}

function extractClaudeDetailed(stdout: string, latencyMs: number): JudgeResult {
  try {
    const parsed = JSON.parse(stdout.trim()) as {
      result?: unknown
      total_cost_usd?: number
      duration_ms?: number
      usage?: {
        input_tokens?: number
        cache_creation_input_tokens?: number
        cache_read_input_tokens?: number
        output_tokens?: number
      }
    }
    if (typeof parsed.result === 'string') {
      const inputTokens =
        (parsed.usage?.input_tokens ?? 0) + (parsed.usage?.cache_creation_input_tokens ?? 0)
      const cacheReadTokens = parsed.usage?.cache_read_input_tokens ?? 0
      const outputTokens = parsed.usage?.output_tokens ?? 0
      const costUsd =
        typeof parsed.total_cost_usd === 'number'
          ? parsed.total_cost_usd
          : (inputTokens * 1.0 + cacheReadTokens * 0.1 + outputTokens * 5.0) / 1_000_000
      return {
        text: parsed.result,
        inputTokens,
        cacheReadTokens,
        outputTokens,
        costUsd,
        latencyMs: typeof parsed.duration_ms === 'number' ? parsed.duration_ms : latencyMs,
      }
    }
  } catch {
    // continue
  }
  return { text: stdout.trim(), inputTokens: 0, cacheReadTokens: 0, outputTokens: 0, costUsd: 0, latencyMs }
}

function extractOpencodeResponse(stdout: string): string {
  const parts: string[] = []
  for (const line of stdout.split('\n')) {
    const trimmed = line.trim()
    if (!trimmed) continue
    try {
      const row = JSON.parse(trimmed) as {
        type?: string
        part?: { type?: string; text?: string }
        text?: string
      }
      if (row.part?.type === 'text' && typeof row.part.text === 'string') {
        parts.push(row.part.text)
      } else if (typeof row.text === 'string') {
        parts.push(row.text)
      }
    } catch {
      // ignore non-json lines
    }
  }
  return parts.length > 0 ? parts.join('\n') : stdout.trim()
}

function extractCodexDetailed(stdout: string, latencyMs: number): JudgeResult {
  const parts: string[] = []
  let inputTokens = 0
  let cacheReadTokens = 0
  let outputTokens = 0

  for (const line of stdout.split('\n')) {
    const trimmed = line.trim()
    if (!trimmed) continue
    try {
      const row = JSON.parse(trimmed) as {
        type?: string
        item?: { type?: string; text?: string }
        usage?: {
          input_tokens?: number
          cached_input_tokens?: number
          output_tokens?: number
        }
      }
      if (
        row.type === 'item.completed' &&
        row.item?.type === 'agent_message' &&
        typeof row.item.text === 'string'
      ) {
        parts.push(row.item.text)
      } else if (row.type === 'turn.completed' && row.usage) {
        inputTokens += row.usage.input_tokens ?? 0
        cacheReadTokens += row.usage.cached_input_tokens ?? 0
        outputTokens += row.usage.output_tokens ?? 0
      }
    } catch {
      // ignore non-json lines
    }
  }

  const uncachedInput = Math.max(0, inputTokens - cacheReadTokens)
  // Conservative estimate for fast Codex luna-tier model ($0.25/1M in, $0.025/1M cached, $2.00/1M out)
  const costUsd =
    (uncachedInput * 0.25 + cacheReadTokens * 0.025 + outputTokens * 2.0) / 1_000_000
  return {
    text: parts.length > 0 ? parts.join('\n') : stdout.trim(),
    inputTokens,
    cacheReadTokens,
    outputTokens,
    costUsd,
    latencyMs,
  }
}

export class CliJudgeBackend implements JudgeBackend {
  readonly #preferred: JudgeBackendName
  readonly #agyBin: string
  readonly #agyModel: string
  readonly #claudeBin: string
  readonly #claudeModel: string
  readonly #opencodeBin: string
  readonly #opencodeModel: string
  readonly #codexBin: string
  readonly #codexModel: string
  readonly #timeoutMs: number

  constructor(options: CliJudgeOptions = {}) {
    const home = homedir()
    this.#preferred = options.backend ?? ((process.env.ATUIN_INTERRUPT_JUDGE as JudgeBackendName) || 'auto')
    this.#agyBin = findBinary(
      options.agyBin ?? process.env.ATUIN_INTERRUPT_AGY_BIN,
      [join(home, '.local', 'bin', 'agy')],
      'agy',
    )
    this.#agyModel =
      options.agyModel ?? process.env.ATUIN_INTERRUPT_AGY_MODEL ?? 'gemini-4-hydrogen-low'
    this.#claudeBin = findBinary(
      options.claudeBin ?? process.env.ATUIN_INTERRUPT_CLAUDE_BIN,
      [join(home, '.local', 'bin', 'claude')],
      'claude',
    )
    this.#claudeModel =
      options.claudeModel ?? process.env.ATUIN_INTERRUPT_CLAUDE_MODEL ?? 'haiku'
    this.#opencodeBin = findBinary(
      options.opencodeBin ?? process.env.ATUIN_INTERRUPT_OPENCODE_BIN,
      [join(home, '.opencode', 'bin', 'opencode')],
      'opencode',
    )
    this.#opencodeModel =
      options.opencodeModel ??
      process.env.ATUIN_INTERRUPT_OPENCODE_MODEL ??
      'opencode-go/claude-haiku-5-5'
    this.#codexBin = findBinary(
      options.codexBin ?? process.env.ATUIN_INTERRUPT_CODEX_BIN,
      [join(home, '.local', 'bin', 'codex')],
      'codex',
    )
    this.#codexModel =
      options.codexModel ??
      process.env.ATUIN_INTERRUPT_CODEX_MODEL ??
      'gpt-6-luna'
    this.#timeoutMs = options.timeoutMs ?? 30_000
  }

  get name(): string {
    return this.#preferred
  }

  #pickOrder(harness: HarnessName): Array<'agy' | 'claude' | 'opencode' | 'codex'> {
    if (this.#preferred !== 'auto') return [this.#preferred]
    if (harness === 'agy') return ['agy', 'claude', 'opencode', 'codex']
    if (harness === 'claude-code') return ['claude', 'agy', 'opencode', 'codex']
    if (harness === 'opencode') return ['opencode', 'claude', 'agy', 'codex']
    if (harness === 'codex') return ['codex', 'claude', 'agy', 'opencode']
    return ['agy', 'claude', 'opencode', 'codex']
  }

  async #runOneDetailed(
    backend: 'agy' | 'claude' | 'opencode' | 'codex',
    prompt: string,
  ): Promise<JudgeResult> {
    const t0 = performance.now()
    if (backend === 'agy') {
      const res = await runCommand(
        this.#agyBin,
        [
          '--model',
          this.#agyModel,
          '--disable-slash-commands',
          '--output-format',
          'json',
          `-p=${prompt}`,
        ],
        this.#timeoutMs,
      )
      if (res.code !== 0) {
        throw new Error(`agy exited ${res.code}: ${res.stderr.slice(0, 200)}`)
      }
      return extractAgyDetailed(res.stdout, Math.round(performance.now() - t0))
    }

    if (backend === 'claude') {
      // Put static JUDGE_SYSTEM_PROMPT in `--system-prompt` with a fixed `cwd`
      // and `--setting-sources ""` so Claude Code hits its 1-hour ephemeral prompt
      // cache across all sessions (~10-20x cheaper and ~2x faster than cold runs).
      const userPrompt = prompt.startsWith(JUDGE_SYSTEM_PROMPT)
        ? prompt.slice(JUDGE_SYSTEM_PROMPT.length).trim()
        : prompt
      const res = await runCommand(
        this.#claudeBin,
        [
          '-p',
          '--model',
          this.#claudeModel,
          '--no-session-persistence',
          '--disable-slash-commands',
          '--setting-sources',
          '',
          '--max-turns',
          '1',
          '--tools',
          '',
          '--strict-mcp-config',
          '--mcp-config',
          '{"mcpServers":{}}',
          '--system-prompt',
          JUDGE_SYSTEM_PROMPT,
          '--output-format',
          'json',
          '--',
          userPrompt,
        ],
        this.#timeoutMs,
        tmpdir(),
      )
      if (res.code !== 0) {
        throw new Error(`claude exited ${res.code}: ${res.stderr.slice(0, 200)}`)
      }
      return extractClaudeDetailed(res.stdout, Math.round(performance.now() - t0))
    }

    if (backend === 'codex') {
      // Ephemeral, read-only, hooks disabled (on top of ATUIN_INTERRUPT_EVALUATOR=1),
      // and empty mcp_servers so judge runs are fast, isolated, and never recurse.
      const args = [
        'exec',
        '--ephemeral',
        '--skip-git-repo-check',
        '--sandbox',
        'read-only',
        '--disable',
        'hooks',
        '--json',
        '-c',
        'model_reasoning_effort="low"',
        '-c',
        'mcp_servers={}',
        '-C',
        tmpdir(),
      ]
      if (this.#codexModel) {
        args.push('-m', this.#codexModel)
      }
      args.push(prompt)
      const res = await runCommand(this.#codexBin, args, this.#timeoutMs, tmpdir())
      if (res.code !== 0) {
        throw new Error(`codex exited ${res.code}: ${res.stderr.slice(0, 200)}`)
      }
      return extractCodexDetailed(res.stdout, Math.round(performance.now() - t0))
    }

    const res = await runCommand(
      this.#opencodeBin,
      ['run', '--archived', '--format', 'json', '--model', this.#opencodeModel, prompt],
      this.#timeoutMs,
    )
    if (res.code !== 0) {
      throw new Error(`opencode exited ${res.code}: ${res.stderr.slice(0, 200)}`)
    }
    return {
      text: extractOpencodeResponse(res.stdout),
      inputTokens: 0,
      cacheReadTokens: 0,
      outputTokens: 0,
      costUsd: 0,
      latencyMs: Math.round(performance.now() - t0),
    }
  }

  async judgeDetailed(prompt: string, harness: HarnessName): Promise<JudgeResult> {
    const order = this.#pickOrder(harness)
    let lastError: Error | null = null
    for (const backend of order) {
      try {
        return await this.#runOneDetailed(backend, prompt)
      } catch (err) {
        lastError = err instanceof Error ? err : new Error(String(err))
      }
    }
    throw lastError ?? new Error('No judge backend succeeded')
  }

  async judge(prompt: string, harness: HarnessName): Promise<string> {
    const res = await this.judgeDetailed(prompt, harness)
    return res.text
  }
}
