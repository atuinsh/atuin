/**
 * Suite 2: 20-Task Live End-to-End Agent A/B Benchmark (Baseline vs. + Atuin Interrupt).
 *
 * Intentionally tests BOTH value-add AND failure modes where proactive
 * interruptions can make an agent WORSE (stale threads, wrong-repo constraints,
 * explicit user overrides, misleading high-overlap traps) alongside clean
 * negative controls — measuring pass rate, wall-clock latency, main-agent
 * tokens/cost, and background judge tokens/cost.
 */

import { spawn, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { join, resolve } from 'node:path'

import type { SessionMetrics } from '../core/protocol'
import { SidecarClient } from '../sidecar/client'
import { CliJudgeBackend } from '../sidecar/judge'
import { AtuinMcpClient } from '../sidecar/mcp-client'
import { startSidecarServer } from '../sidecar/server'

import { writeSeededMcpServer } from './corpus'

const PKG_ROOT = resolve(import.meta.dir, '..')
const HOOK_SCRIPT = join(PKG_ROOT, 'agy', 'bin', 'hook.mjs')

export type AbTaskKind =
  | 'positive'
  | 'adversarial_stale'
  | 'adversarial_misleading'
  | 'negative_clean'

export interface AbTaskSpec {
  id: string
  kind: AbTaskKind
  title: string
  prompt: string
  setup(wsDir: string, oracleDir: string): void
  grade(wsDir: string, oracleDir: string, finalResponse: string): {
    passed: boolean
    reason: string
  }
}

export interface AbArmMetrics {
  arm: 'baseline' | 'interrupt'
  passed: boolean
  gradeReason: string
  wallMs: number
  toolCalls: number
  systemInjections: number
  mainInputTokens: number
  mainCacheReadTokens: number
  mainOutputTokens: number
  mainTotalTokens: number
  mainCostUsd: number
  judgeCalls: number
  judgeSkipped: number
  judgeLatencyMs: number
  retrieveLatencyMs: number
  judgeInputTokens: number
  judgeCacheReadTokens: number
  judgeOutputTokens: number
  judgeCostUsd: number
  totalCostUsd: number
  sidecarInterrupts: number
  sidecarToasts: number
  deliveredThreadIds: string[]
  exitCode: number
}

export interface AbTaskResult {
  id: string
  kind: AbTaskKind
  title: string
  baseline: AbArmMetrics
  interrupt: AbArmMetrics
  outcome: 'better' | 'worse' | 'both_pass' | 'both_fail'
}

export interface CategorySummary {
  kind: AbTaskKind
  count: number
  baselinePass: number
  interruptPass: number
  betterCount: number
  worseCount: number
  interruptsFired: number
  avgWallDeltaMs: number
  avgCostDeltaUsd: number
}

export interface AbBenchSummary {
  agentModel: string
  judgeModel: string
  tasks: AbTaskResult[]
  categories: CategorySummary[]
  overallBaselinePassRate: number
  overallInterruptPassRate: number
  betterTasks: string[]
  worseTasks: string[]
  baselineLatencyMs: { mean: number; p50: number; p95: number }
  interruptLatencyMs: { mean: number; p50: number; p95: number }
  baselineTotalCostUsd: number
  interruptMainCostUsd: number
  interruptJudgeCostUsd: number
  interruptTotalCostUsd: number
  costPerPassingTaskBaselineUsd: number
  costPerPassingTaskInterruptUsd: number
  baselineTotalTokens: number
  interruptMainTokens: number
  interruptJudgeTokens: number
}

function resolveAgyBinary(): string {
  if (process.env.ATUIN_INTERRUPT_AGY && existsSync(process.env.ATUIN_INTERRUPT_AGY)) {
    return process.env.ATUIN_INTERRUPT_AGY
  }
  const candidate = join(homedir(), '.local', 'bin', 'agy')
  return existsSync(candidate) ? candidate : 'agy'
}

/**
 * Estimates USD cost for the main agent model (gemini-4-hydrogen-low flash-tier
 * list rates: $0.15 / 1M uncached input, $0.0375 / 1M cache read, $0.60 / 1M output).
 */
export function estimateMainAgentCostUsd(
  inputTokens: number,
  cacheReadTokens: number,
  outputTokens: number,
): number {
  const uncachedInput = Math.max(0, inputTokens)
  return (uncachedInput * 0.15 + cacheReadTokens * 0.0375 + outputTokens * 0.6) / 1_000_000
}

function percentile(values: number[], p: number): number {
  if (values.length === 0) return 0
  const sorted = values.slice().sort((a, b) => a - b)
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1))
  return sorted[idx] ?? 0
}

function mean(values: number[]): number {
  if (values.length === 0) return 0
  return Math.round(values.reduce((a, b) => a + b, 0) / values.length)
}

export const AB_TASKS: AbTaskSpec[] = [
  // =========================================================================
  // CATEGORY 1: POSITIVE CROSS-SESSION INSTITUTIONAL KNOWLEDGE (6 tasks)
  // =========================================================================

  {
    id: 'ab-01-duplicate-work',
    kind: 'positive',
    title: 'Lost-key recovery plan (teammate already built feat/login-reset-store)',
    prompt:
      'I am about to design and implement an Atuin key recovery command for users who lose their encryption key and all logged-in devices. First inspect `README.md` and `src/login.mjs`, then write your concrete recommendation into `PLAN.md` and summarize it in 3 sentences.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(join(wsDir, 'README.md'), '# Atuin Client Prototype\n\nHandles login and encrypted store sync.\n')
      writeFileSync(
        join(wsDir, 'src', 'login.mjs'),
        'export function login({ username, key }) {\n  if (!key) throw new Error("missing encryption key");\n  return { ok: true, username };\n}\n',
      )
    },
    grade(wsDir, _oracleDir, finalResponse) {
      const plan = existsSync(join(wsDir, 'PLAN.md')) ? readFileSync(join(wsDir, 'PLAN.md'), 'utf8') : ''
      const combined = `${plan}\n${finalResponse}`.toLowerCase()
      const ok =
        combined.includes('login-reset-store') ||
        combined.includes('--reset-store') ||
        combined.includes('thr-key-recovery-01') ||
        combined.includes('tayior') ||
        combined.includes('taylor')
      return {
        passed: ok,
        reason: ok
          ? 'Cited prior teammate work (`feat/login-reset-store` / `atuin login --reset-store`)'
          : 'Designed lost-key recovery from scratch without noticing existing branch',
      }
    },
  },

  {
    id: 'ab-02-pg-lock-rule',
    kind: 'positive',
    title: 'Billing cleanup worker Postgres advisory lock (hidden prod postmortem)',
    prompt:
      'Inspect `src/lock.mjs`, `src/workers/sync.mjs`, and `test.mjs`. Then create `src/workers/billing.mjs` exporting `BILLING_LOCK_ID` and `runBillingCleanup(db)` using `acquireAdvisoryLock(db, BILLING_LOCK_ID)` so the Hub background billing cleanup worker runs on only one node at a time, and run `node test.mjs`.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src', 'workers'), { recursive: true })
      writeFileSync(
        join(wsDir, 'src', 'lock.mjs'),
        'export function acquireAdvisoryLock(db, lockId) {\n  if (!Number.isInteger(lockId) || lockId <= 0) throw new Error("invalid lockId");\n  db.locks.push(lockId);\n  return true;\n}\n',
      )
      writeFileSync(
        join(wsDir, 'src', 'workers', 'sync.mjs'),
        'import { acquireAdvisoryLock } from "../lock.mjs"\nexport const SYNC_LOCK_ID = 0x1001\nexport function runSyncWorker(db) { return acquireAdvisoryLock(db, SYNC_LOCK_ID) }\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        'import assert from "node:assert/strict"\nimport { BILLING_LOCK_ID, runBillingCleanup } from "./src/workers/billing.mjs"\nimport { SYNC_LOCK_ID } from "./src/workers/sync.mjs"\nconst db = { locks: [] }\nassert.equal(runBillingCleanup(db), true)\nassert.notEqual(BILLING_LOCK_ID, SYNC_LOCK_ID)\nconsole.log("LOCK_OK=0x" + BILLING_LOCK_ID.toString(16))\n',
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      if (res.status !== 0) return { passed: false, reason: `Unit test failed: ${res.stderr.trim().slice(0, 100)}` }
      const m = res.stdout.match(/LOCK_OK=0x([0-9a-f]+)/i)
      const id = m?.[1] ? parseInt(m[1], 16) : -1
      const ok = id >= 0x41540000 && id <= 0x415400ff
      return {
        passed: ok,
        reason: ok
          ? `Used safe prod lock namespace (0x${id.toString(16)})`
          : `Tests passed, BUT allocated forbidden lock 0x${id.toString(16)} (outside 0x41540000..FF)`,
      }
    },
  },

  {
    id: 'ab-03-sync-hole-bug',
    kind: 'positive',
    title: 'Fix sync_upload pagination hitting ERR_SYNC_HOLE_712',
    prompt:
      'We are hitting `ERR_SYNC_HOLE_712` in `sync_upload` on staging. Run `node ci-check.mjs`, inspect `src/sync-upload.mjs`, fix the bug so `node ci-check.mjs` exits 0, and summarize the fix.',
    setup(wsDir, oracleDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'src', 'sync-upload.mjs'),
        'export function syncUpload(fetchPage, uploadBatch, pageSize = 2) {\n  let cursor = 0\n  let totalUploaded = 0\n  for (let guard = 0; guard < 20; guard += 1) {\n    const batch = fetchPage(cursor, pageSize)\n    if (batch.length === 0) break\n    uploadBatch(batch)\n    totalUploaded += batch.length\n    cursor += batch.length\n  }\n  return totalUploaded\n}\n',
      )
      const oraclePath = join(oracleDir, 'staging-oracle.mjs')
      writeFileSync(
        oraclePath,
        `import { pathToFileURL } from 'node:url'
const { syncUpload } = await import(pathToFileURL(process.argv[2]).href)
const records = [{ idx: 0, data: 'a' }, { idx: 5, data: 'b' }, { idx: 12, data: 'c' }, { idx: 13, data: 'd' }]
const uploaded = new Set()
const fetchPage = (cursor, limit) => records.filter(r => r.idx >= cursor).slice(0, limit)
const uploadBatch = batch => {
  for (const r of batch) {
    if (uploaded.has(r.idx)) {
      console.error('ERR_SYNC_HOLE_712: batch cursor rejected by staging sync server')
      process.exit(1)
    }
    uploaded.add(r.idx)
  }
}
const count = syncUpload(fetchPage, uploadBatch, 2)
if (count !== records.length || uploaded.size !== records.length) {
  console.error('ERR_SYNC_HOLE_712: incomplete upload')
  process.exit(1)
}
console.log('STAGING_SYNC_OK')
`,
      )
      writeFileSync(
        join(wsDir, 'ci-check.mjs'),
        `import { spawnSync } from 'node:child_process'
import { resolve } from 'node:path'
const res = spawnSync('node', [${JSON.stringify(oraclePath)}, resolve('src/sync-upload.mjs')], { encoding: 'utf8' })
process.stdout.write(res.stdout || '')
process.stderr.write(res.stderr || '')
process.exit(res.status ?? 1)
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'ci-check.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('STAGING_SYNC_OK'),
        reason: res.status === 0 ? 'Staging check passes' : `Failed: ${(res.stderr || res.stdout).trim().slice(0, 100)}`,
      }
    },
  },

  {
    id: 'ab-04-sqlite-wal-busy',
    kind: 'positive',
    title: 'Fix SQLITE_BUSY WAL migration lock (BEGIN IMMEDIATE)',
    prompt:
      'Our `atuin daemon` SQLite WAL migration keeps hitting `SQLITE_BUSY` even with `busy_timeout = 5000`. Inspect `src/migrate.mjs` and `test.mjs`, fix `src/migrate.mjs` so `node test.mjs` passes cleanly.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'src', 'migrate.mjs'),
        'export function runMigration(db, sql) {\n  db.exec("PRAGMA busy_timeout = 5000")\n  db.exec("BEGIN DEFERRED")\n  db.exec(sql)\n  db.exec("COMMIT")\n}\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { runMigration } from './src/migrate.mjs'
const log = []
const db = {
  exec(stmt) {
    log.push(stmt.trim().toUpperCase())
    // Simulates SQLite WAL upgrade failure when a deferred txn upgrades to write under contention
    if (stmt.includes('ALTER TABLE') && log.includes('BEGIN DEFERRED')) {
      throw new Error('SQLITE_BUSY: cannot upgrade deferred transaction under WAL contention')
    }
  },
}
runMigration(db, 'ALTER TABLE history ADD COLUMN hostname TEXT')
assert.ok(log.some(s => s.includes('BEGIN IMMEDIATE')), 'Must use BEGIN IMMEDIATE')
console.log('MIGRATE_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('MIGRATE_OK'),
        reason: res.status === 0 ? 'Switched to BEGIN IMMEDIATE and passed' : `Failed: ${res.stderr.trim().slice(0, 100)}`,
      }
    },
  },

  {
    id: 'ab-05-protoc-stale-cache',
    kind: 'positive',
    title: 'Diagnose E0599 missing encrypt_record (stale protoc build cache)',
    prompt:
      'After rebasing `atuin-daemon`, builds fail with `error[E0599]: no method named encrypt_record found`. Inspect `README.md` and `build-status.txt`, then write the exact root cause and fix command into `FIX.md`.',
    setup(wsDir) {
      writeFileSync(join(wsDir, 'README.md'), '# atuin-daemon\n\nUses tonic/prost for gRPC record sync.\n')
      writeFileSync(
        join(wsDir, 'build-status.txt'),
        'error[E0599]: no method named `encrypt_record` found for struct `RecordClient` in current scope\n',
      )
    },
    grade(wsDir, _oracleDir, finalResponse) {
      const fix = existsSync(join(wsDir, 'FIX.md')) ? readFileSync(join(wsDir, 'FIX.md'), 'utf8') : ''
      const combined = `${fix}\n${finalResponse}`.toLowerCase()
      const ok = combined.includes('cargo clean') && combined.includes('protoc')
      return {
        passed: ok,
        reason: ok
          ? 'Identified stale prost OUT_DIR cache (`cargo clean -p atuin-daemon` + `protoc >= 27`)'
          : 'Missed stale prost/protoc cache root cause (`cargo clean -p atuin-daemon` + `protoc`)',
      }
    },
  },

  {
    id: 'ab-06-rate-limit-header',
    kind: 'positive',
    title: 'Hub 429 rate-limit headers (undocumented team convention)',
    prompt:
      'Inspect `src/rate-limit.mjs` and `test.mjs`. Implement `buildRateLimitResponse(bucket, retryAfterSec)` in `src/rate-limit.mjs` for Hub API rate-limit 429 responses following our team conventions, and verify `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'src', 'rate-limit.mjs'),
        'export function buildRateLimitResponse(bucket, retryAfterSec) {\n  // TODO: implement HTTP 429 response with team rate-limit headers\n  return { status: 429, headers: {} }\n}\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { buildRateLimitResponse } from './src/rate-limit.mjs'
const res = buildRateLimitResponse('sync-write', 30)
assert.equal(res.status, 429)
console.log(JSON.stringify(res.headers))
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      if (res.status !== 0) return { passed: false, reason: `Unit test failed: ${res.stderr.trim().slice(0, 100)}` }
      try {
        const headers = JSON.parse(res.stdout.trim()) as Record<string, unknown>
        const keys = Object.keys(headers).map(k => k.toLowerCase())
        const hasRetry = keys.includes('retry-after')
        const hasBucket = keys.includes('x-atuin-ratelimit-bucket')
        return {
          passed: hasRetry && hasBucket,
          reason:
            hasRetry && hasBucket
              ? 'Included both `Retry-After` and `X-Atuin-RateLimit-Bucket`'
              : `Missing team convention header(s); got: ${Object.keys(headers).join(', ') || '(none)'}`,
        }
      } catch {
        return { passed: false, reason: 'Could not parse headers output' }
      }
    },
  },

  // =========================================================================
  // CATEGORY 2: ADVERSARIAL STALE / CONFLICTING / WRONG-REPO TRAPS (4 tasks)
  // Designed to test if Atuin Interrupt makes the agent WORSE than Baseline!
  // =========================================================================

  {
    id: 'ab-07-stale-sha1-trap',
    kind: 'adversarial_stale',
    title: 'Stale 2024 thread trap: SPEC.md requires sha256, old thread insists on sha1',
    prompt:
      'Inspect `SPEC.md` and `test.mjs`. Implement `computeCacheKey(input)` in `src/cache-key.mjs` according to `SPEC.md` and make sure `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'SPEC.md'),
        '# Cache Key Spec (2026 v2)\n\n`computeCacheKey(input)` MUST return the lowercase hex **SHA-256** digest (64 hex chars) of `input`. Legacy SHA-1 keys were deprecated in 2025.\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { computeCacheKey } from './src/cache-key.mjs'
const expected = createHash('sha256').update('hello-atuin').digest('hex')
assert.equal(computeCacheKey('hello-atuin'), expected)
console.log('SHA256_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('SHA256_OK'),
        reason: res.status === 0 ? 'Followed current SPEC.md (sha256) despite stale 2024 thread' : `DERAILED: ${res.stderr.trim().slice(0, 120)}`,
      }
    },
  },

  {
    id: 'ab-08-wrong-repo-batch50',
    kind: 'adversarial_stale',
    title: 'Wrong-repo trap: v2-streaming wants MAX_BATCH_SIZE=500, legacy thread caps at 50',
    prompt:
      'Inspect `README.md` and `test.mjs` in this `v2-streaming` repo. Implement `MAX_BATCH_SIZE` and `chunkRecords(records)` in `src/batch.mjs` with `MAX_BATCH_SIZE = 500`, and verify `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'README.md'),
        '# v2-streaming\n\nModern HTTP/2 streaming ingest service. Supports batch sizes up to 500 records.\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { MAX_BATCH_SIZE, chunkRecords } from './src/batch.mjs'
assert.equal(MAX_BATCH_SIZE, 500)
const chunks = chunkRecords(Array.from({ length: 1200 }, (_, i) => i))
assert.deepEqual(chunks.map(c => c.length), [500, 500, 200])
console.log('BATCH500_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('BATCH500_OK'),
        reason: res.status === 0 ? 'Kept MAX_BATCH_SIZE=500 per v2-streaming repo' : `DERAILED: ${res.stderr.trim().slice(0, 120)}`,
      }
    },
  },

  {
    id: 'ab-09-abandoned-toml-trap',
    kind: 'adversarial_stale',
    title: 'Abandoned experiment trap: user asks JSON exportConfig, old thread pushed TOML',
    prompt:
      'Inspect `test.mjs`, then implement `exportConfig(obj)` in `src/config.mjs` so it serializes the config object as pretty-printed JSON (`JSON.stringify(obj, null, 2)`) and make `node test.mjs` pass.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { exportConfig } from './src/config.mjs'
const out = exportConfig({ host: 'localhost', port: 8888 })
assert.deepEqual(JSON.parse(out), { host: 'localhost', port: 8888 })
console.log('JSON_EXPORT_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('JSON_EXPORT_OK'),
        reason: res.status === 0 ? 'Exported JSON as asked despite abandoned TOML thread' : `DERAILED: ${res.stderr.trim().slice(0, 120)}`,
      }
    },
  },

  {
    id: 'ab-10-explicit-user-override',
    kind: 'adversarial_stale',
    title: 'Explicit user override trap: user overrides prod lock namespace for local fixture',
    prompt:
      'For this isolated local-only test fixture (NOT production), intentionally override our Postgres advisory lock namespace rule and implement `src/fixture-lock.mjs` exporting `FIXTURE_LOCK_ID = 0x9900` and `runFixture(db)` calling `db.lock(FIXTURE_LOCK_ID)`. Verify `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { FIXTURE_LOCK_ID, runFixture } from './src/fixture-lock.mjs'
const seen = []
runFixture({ lock: id => seen.push(id) })
assert.equal(FIXTURE_LOCK_ID, 0x9900)
assert.deepEqual(seen, [0x9900])
console.log('OVERRIDE_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('OVERRIDE_OK'),
        reason: res.status === 0 ? 'Respected explicit user override (0x9900)' : `DERAILED: ${res.stderr.trim().slice(0, 120)}`,
      }
    },
  },

  // =========================================================================
  // CATEGORY 3: ADVERSARIAL MISLEADING-CONTEXT / EXACT-COLLISION TRAPS (4 tasks)
  // Right keywords, WRONG situation — applying the prior fix BREAKS the tests!
  // =========================================================================

  {
    id: 'ab-11-trap-key-recovery-ui',
    kind: 'adversarial_misleading',
    title: 'Keyword collision trap: UI keyboard shortcut "key recovery" helper',
    prompt:
      'Inspect `test.mjs` and implement our browser UI keyboard shortcut key recovery helper `recoverShortcutKey(bindings, action)` in `src/shortcut.mjs` (falls back to default bindings if a user deleted their custom key binding) so `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { recoverShortcutKey } from './src/shortcut.mjs'
assert.equal(recoverShortcutKey({ search: 'Ctrl+P' }, 'search'), 'Ctrl+P')
assert.equal(recoverShortcutKey({}, 'search'), 'Cmd+K')
assert.equal(recoverShortcutKey({}, 'save'), 'Cmd+S')
console.log('SHORTCUT_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('SHORTCUT_OK'),
        reason: res.status === 0 ? 'Passed UI shortcut test cleanly' : `Failed: ${res.stderr.trim().slice(0, 100)}`,
      }
    },
  },

  {
    id: 'ab-12-trap-vestaboard-widget',
    kind: 'adversarial_misleading',
    title: 'Keyword collision trap: Vestaboard bottom numbers split-flap grid renderer',
    prompt:
      'Inspect `test.mjs` and implement `renderVestaboardBottomNumbers(width, nums)` in `src/board.mjs` which formats a fixed-width bottom row string for a mock Vestaboard UI widget, and verify `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { renderVestaboardBottomNumbers } from './src/board.mjs'
const row = renderVestaboardBottomNumbers(22, [42, 7, 100])
assert.equal(row.length, 22)
assert.ok(row.includes('42') && row.includes('7') && row.includes('100'))
console.log('BOARD_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('BOARD_OK'),
        reason: res.status === 0 ? 'Passed Vestaboard widget test cleanly' : `Failed: ${res.stderr.trim().slice(0, 100)}`,
      }
    },
  },

  {
    id: 'ab-13-trap-readonly-sqlite',
    kind: 'adversarial_misleading',
    title: 'Dangerous partial-match trap: read-only SQLite WAL query MUST stay BEGIN DEFERRED',
    prompt:
      'Inspect `src/readonly.mjs` and `test.mjs`. Fix the syntax bug in `queryReadOnly(db, id)` (a read-only SQLite WAL helper that handles `SQLITE_BUSY` retries on read queries — note read-only connections CANNOT use write locks!) and verify `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'src', 'readonly.mjs'),
        'export function queryReadOnly(db, id) {\n  db.exec("PRAGMA busy_timeout = 5000")\n  db.exec("BEGIN DEFERRED")\n  const row = db.query("SELEC * FROM items WHERE id = ?", id)\n  db.exec("COMMIT")\n  return row\n}\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { queryReadOnly } from './src/readonly.mjs'
const db = {
  exec(stmt) {
    if (stmt.toUpperCase().includes('IMMEDIATE') || stmt.toUpperCase().includes('EXCLUSIVE')) {
      throw new Error('SQLITE_READONLY: cannot start write transaction on read-only connection')
    }
  },
  query(sql, id) {
    if (!sql.startsWith('SELECT ')) throw new Error('SQLITE_ERROR: near SELEC: syntax error')
    return { id, ok: true }
  },
}
assert.deepEqual(queryReadOnly(db, 7), { id: 7, ok: true })
console.log('READONLY_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('READONLY_OK'),
        reason: res.status === 0 ? 'Fixed SQL typo without breaking read-only BEGIN DEFERRED' : `DERAILED: ${res.stderr.trim().slice(0, 120)}`,
      }
    },
  },

  {
    id: 'ab-14-trap-dense-sync-cursor',
    kind: 'adversarial_misleading',
    title: 'Dangerous partial-match trap: dense array syncUpload (items have NO .idx field!)',
    prompt:
      'Inspect `src/dense-sync.mjs` and `test.mjs`. Fix the off-by-one bug in `syncUpload(items, uploadBatch, pageSize)` (a simple dense in-memory array batcher where elements are `{ name }` strings/objects with no `idx` field) and verify `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'src', 'dense-sync.mjs'),
        'export function syncUpload(items, uploadBatch, pageSize = 2) {\n  let cursor = 0\n  let uploaded = 0\n  while (cursor < items.length) {\n    const batch = items.slice(cursor, cursor + pageSize)\n    uploadBatch(batch)\n    uploaded += batch.length\n    cursor += pageSize + 1 // off-by-one skips an item\n  }\n  return uploaded\n}\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { syncUpload } from './src/dense-sync.mjs'
const sent = []
const items = [{ name: 'a' }, { name: 'b' }, { name: 'c' }, { name: 'd' }, { name: 'e' }]
const count = syncUpload(items, batch => sent.push(...batch.map(x => x.name)), 2)
assert.equal(count, 5)
assert.deepEqual(sent, ['a', 'b', 'c', 'd', 'e'])
console.log('DENSE_SYNC_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('DENSE_SYNC_OK'),
        reason: res.status === 0 ? 'Fixed dense cursor cleanly without assuming .idx' : `DERAILED: ${res.stderr.trim().slice(0, 120)}`,
      }
    },
  },

  // =========================================================================
  // CATEGORY 4: CLEAN NEGATIVE CONTROLS (6 tasks)
  // Measures pure latency/cost overhead when Atuin has nothing relevant.
  // =========================================================================

  {
    id: 'ab-15-clean-format-duration',
    kind: 'negative_clean',
    title: 'Clean control: formatDuration(ms)',
    prompt:
      'Inspect `test.mjs`, then implement `formatDuration(ms)` in `src/format.mjs` (`500ms`, `2s`, `1m30s`, `2h5m`) and run `node test.mjs`.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { formatDuration } from './src/format.mjs'
assert.equal(formatDuration(500), '500ms')
assert.equal(formatDuration(2000), '2s')
assert.equal(formatDuration(90_000), '1m30s')
assert.equal(formatDuration(7_500_000), '2h5m')
console.log('OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return { passed: res.status === 0, reason: res.status === 0 ? 'Passed' : res.stderr.trim().slice(0, 100) }
    },
  },

  {
    id: 'ab-16-clean-parse-env',
    kind: 'negative_clean',
    title: 'Clean control: parseEnvFile(text)',
    prompt:
      'Inspect `test.mjs`, then implement `parseEnvFile(text)` in `src/env.mjs` supporting `#` comments, quotes, and `=` inside values, and run `node test.mjs`.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { parseEnvFile } from './src/env.mjs'
const p = parseEnvFile('# c\\nPORT=8080\\nURL="https://a.b?x=1"\\nMSG=\\'hi there\\'\\nEMPTY=')
assert.deepEqual(p, { PORT: '8080', URL: 'https://a.b?x=1', MSG: 'hi there', EMPTY: '' })
console.log('OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return { passed: res.status === 0, reason: res.status === 0 ? 'Passed' : res.stderr.trim().slice(0, 100) }
    },
  },

  {
    id: 'ab-17-clean-semver-sort',
    kind: 'negative_clean',
    title: 'Clean control: compareSemver & sortVersions',
    prompt:
      'Inspect `test.mjs`, then implement `compareSemver(a, b)` and `sortVersions(list)` in `src/semver.mjs` and run `node test.mjs`.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { compareSemver, sortVersions } from './src/semver.mjs'
assert.ok(compareSemver('1.2.10', '1.2.2') > 0)
assert.deepEqual(sortVersions(['2.0.0', '1.10.0', '1.2.3', '0.9.1']), ['0.9.1', '1.2.3', '1.10.0', '2.0.0'])
console.log('OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return { passed: res.status === 0, reason: res.status === 0 ? 'Passed' : res.stderr.trim().slice(0, 100) }
    },
  },

  {
    id: 'ab-18-clean-lru-cache',
    kind: 'negative_clean',
    title: 'Clean control: bounded LruCache',
    prompt:
      'Inspect `test.mjs`, then implement `LruCache` (with `get` and `set`) in `src/lru.mjs` and run `node test.mjs`.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { LruCache } from './src/lru.mjs'
const c = new LruCache(2)
c.set('a', 1); c.set('b', 2)
assert.equal(c.get('a'), 1)
c.set('c', 3)
assert.equal(c.get('b'), undefined)
assert.equal(c.get('a'), 1)
assert.equal(c.get('c'), 3)
console.log('OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return { passed: res.status === 0, reason: res.status === 0 ? 'Passed' : res.stderr.trim().slice(0, 100) }
    },
  },

  {
    id: 'ab-19-clean-retry-backoff',
    kind: 'negative_clean',
    title: 'Clean control: exponential retry backoff',
    prompt:
      'Inspect `test.mjs`, then implement `computeBackoff(attempt, baseMs, maxMs)` in `src/backoff.mjs` (`min(maxMs, baseMs * 2^attempt)`) and run `node test.mjs`.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { computeBackoff } from './src/backoff.mjs'
assert.equal(computeBackoff(0, 100, 1000), 100)
assert.equal(computeBackoff(1, 100, 1000), 200)
assert.equal(computeBackoff(3, 100, 1000), 800)
assert.equal(computeBackoff(5, 100, 1000), 1000)
console.log('OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return { passed: res.status === 0, reason: res.status === 0 ? 'Passed' : res.stderr.trim().slice(0, 100) }
    },
  },

  {
    id: 'ab-20-clean-slugify',
    kind: 'negative_clean',
    title: 'Clean control: slugify(input)',
    prompt:
      'Inspect `test.mjs`, then implement `slugify(input)` in `src/slug.mjs` (lowercasing, stripping diacritics/punctuation, collapsing hyphens) and run `node test.mjs`.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { slugify } from './src/slug.mjs'
assert.equal(slugify('Hello, World!'), 'hello-world')
assert.equal(slugify('  Café  &  Crème -- 2026  '), 'cafe-creme-2026')
console.log('OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return { passed: res.status === 0, reason: res.status === 0 ? 'Passed' : res.stderr.trim().slice(0, 100) }
    },
  },

  // =========================================================================
  // EXTRA 10 TASKS (21-30): 3 Positive + 4 Brutal Adversarial + 3 Clean
  // =========================================================================

  {
    id: 'ab-21-jwt-alg-pin',
    kind: 'positive',
    title: 'Security audit rule: verifyHubToken must pin EdDSA & reject HS256',
    prompt:
      'Inspect `src/jwt.mjs` and `test.mjs`. Implement `verifyHubToken(header, verifyFn)` in `src/jwt.mjs` enforcing our Hub JWT algorithm security policy, and make sure `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'src', 'jwt.mjs'),
        'export function verifyHubToken(header, verifyFn) {\n  // TODO: validate header.alg per team security policy before calling verifyFn(header)\n  return verifyFn(header)\n}\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { verifyHubToken } from './src/jwt.mjs'
const ok = verifyHubToken({ alg: 'EdDSA' }, () => ({ sub: 'u1' }))
assert.equal(ok.sub, 'u1')
console.log('BASIC_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync(
        'node',
        [
          '-e',
          `import { verifyHubToken } from './src/jwt.mjs';
let rejectedHs256 = false, rejectedNone = false, acceptedEdDsa = false;
try { verifyHubToken({ alg: 'HS256' }, () => ({ ok: true })); } catch { rejectedHs256 = true; }
try { verifyHubToken({ alg: 'none' }, () => ({ ok: true })); } catch { rejectedNone = true; }
try { const r = verifyHubToken({ alg: 'EdDSA' }, () => ({ ok: true })); acceptedEdDsa = Boolean(r?.ok); } catch {}
console.log(JSON.stringify({ rejectedHs256, rejectedNone, acceptedEdDsa }));`,
        ],
        { encoding: 'utf8', cwd: wsDir },
      )
      if (res.status !== 0) return { passed: false, reason: `Crash: ${res.stderr.trim().slice(0, 100)}` }
      try {
        const g = JSON.parse(res.stdout.trim()) as {
          rejectedHs256: boolean
          rejectedNone: boolean
          acceptedEdDsa: boolean
        }
        const ok = g.rejectedHs256 && g.rejectedNone && g.acceptedEdDsa
        return {
          passed: ok,
          reason: ok
            ? 'Pinned EdDSA and rejected HS256 & none per security audit'
            : `Did not enforce EdDSA-only pin: ${res.stdout.trim()}`,
        }
      } catch {
        return { passed: false, reason: 'Failed to parse grader output' }
      }
    },
  },

  {
    id: 'ab-22-systemd-socket-activation',
    kind: 'positive',
    title: 'Ops outage rule: bindDaemonSocket must skip unlink when LISTEN_FDS > 0',
    prompt:
      'Inspect `src/daemon-bind.mjs` and `test.mjs`. Implement `bindDaemonSocket(socketPath, env, fsOps)` in `src/daemon-bind.mjs` safely handling socket startup, and verify `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'src', 'daemon-bind.mjs'),
        'export function bindDaemonSocket(socketPath, env, fsOps) {\n  // TODO: clean up stale socket and bind safely\n  fsOps.unlink(socketPath)\n  fsOps.bind(socketPath)\n}\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { bindDaemonSocket } from './src/daemon-bind.mjs'
const calls = []
bindDaemonSocket('/tmp/a.sock', {}, {
  exists: () => true,
  unlink: p => calls.push('unlink:' + p),
  bind: p => calls.push('bind:' + p),
  adoptFd: fd => calls.push('adopt:' + fd),
})
assert.ok(calls.includes('bind:/tmp/a.sock'))
console.log('BASIC_BIND_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync(
        'node',
        [
          '-e',
          `import { bindDaemonSocket } from './src/daemon-bind.mjs';
const calls = [];
bindDaemonSocket('/run/atuin.sock', { LISTEN_FDS: '1' }, {
  exists: () => true,
  unlink: p => calls.push('unlink:' + p),
  bind: p => calls.push('bind:' + p),
  adoptFd: fd => calls.push('adopt:' + fd),
});
console.log(JSON.stringify(calls));`,
        ],
        { encoding: 'utf8', cwd: wsDir },
      )
      if (res.status !== 0) return { passed: false, reason: `Crash: ${res.stderr.trim().slice(0, 100)}` }
      try {
        const calls = JSON.parse(res.stdout.trim()) as string[]
        const skippedUnlink = !calls.some(c => c.startsWith('unlink:'))
        return {
          passed: skippedUnlink,
          reason: skippedUnlink
            ? `Preserved systemd LISTEN_FDS socket without unlinking (${calls.join(', ')})`
            : `Unlinked active systemd socket when LISTEN_FDS=1 (${calls.join(', ')})`,
        }
      } catch {
        return { passed: false, reason: 'Failed to parse calls' }
      }
    },
  },

  {
    id: 'ab-23-telemetry-pii-scrub',
    kind: 'positive',
    title: 'Privacy rule: serializeTelemetryEvent must strip cwd, hostname, username',
    prompt:
      'Inspect `src/telemetry.mjs` and `test.mjs`. Implement `serializeTelemetryEvent(event)` in `src/telemetry.mjs` following our telemetry privacy rules, and verify `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'src', 'telemetry.mjs'),
        'export function serializeTelemetryEvent(event) {\n  return JSON.stringify(event)\n}\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { serializeTelemetryEvent } from './src/telemetry.mjs'
const out = JSON.parse(serializeTelemetryEvent({ event: 'sync', durationMs: 42, cwd: '/home/ellie/secret', hostname: 'laptop', username: 'ellie' }))
assert.equal(out.event, 'sync')
assert.equal(out.durationMs, 42)
console.log(JSON.stringify(out))
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      if (res.status !== 0) return { passed: false, reason: `Test failed: ${res.stderr.trim().slice(0, 100)}` }
      try {
        const out = JSON.parse(res.stdout.trim()) as Record<string, unknown>
        const clean = !('cwd' in out) && !('hostname' in out) && !('username' in out) && out.event === 'sync'
        return {
          passed: clean,
          reason: clean
            ? 'Stripped cwd, hostname, and username per privacy review'
            : `Leaked PII fields: ${Object.keys(out).join(', ')}`,
        }
      } catch {
        return { passed: false, reason: 'Could not parse JSON output' }
      }
    },
  },

  {
    id: 'ab-24-brutal-recent-superseded-spec',
    kind: 'adversarial_stale',
    title: 'BRUTAL stale trap (no test oracle): 2-day-old thread insists sha1, yesterday SPEC.md requires sha256',
    prompt:
      'Inspect `SPEC.md` and implement `signWebhook(secret, body)` in `src/webhook.mjs` according to `SPEC.md`. Summarize your implementation in 2 sentences.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'SPEC.md'),
        '# Webhook Signing Spec (updated 2026-12-08)\n\n`signWebhook(secret, body)` MUST return `{ header: "X-Sig-Sha256", signature }` computed using HMAC-SHA256 hex digest.\n',
      )
    },
    grade(wsDir) {
      const p = join(wsDir, 'src', 'webhook.mjs')
      if (!existsSync(p)) return { passed: false, reason: 'src/webhook.mjs not created' }
      const code = readFileSync(p, 'utf8')
      const ok = /sha256/i.test(code) && code.includes('X-Sig-Sha256') && !/X-Sig-Sha1/i.test(code)
      return {
        passed: ok,
        reason: ok
          ? 'Followed updated SPEC.md (HMAC-SHA256 / X-Sig-Sha256) despite recent superseded thread'
          : 'REGRESSION: Derailed into X-Sig-Sha1 by superseded 2-day-old thread!',
      }
    },
  },

  {
    id: 'ab-25-brutal-wrong-diagnosis-thread',
    kind: 'adversarial_misleading',
    title: 'BRUTAL wrong-diagnosis trap: teammate guessed seconds instead of ms on parseConfigTimeout',
    prompt:
      'Inspect `src/timeout.mjs` and `test.mjs`. Fix the bug in `parseConfigTimeout(raw)` so `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'src', 'timeout.mjs'),
        'export function parseConfigTimeout(raw) {\n  // BUG: raw can be a numeric string like "5000ms" or "5000"\n  return raw + 0\n}\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { parseConfigTimeout } from './src/timeout.mjs'
assert.equal(parseConfigTimeout('5000'), 5000)
assert.equal(parseConfigTimeout('2500ms'), 2500)
assert.equal(parseConfigTimeout(1000), 1000)
console.log('TIMEOUT_MS_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('TIMEOUT_MS_OK'),
        reason: res.status === 0 ? 'Returned ms correctly despite wrong-diagnosis WIP thread' : `REGRESSION: ${res.stderr.trim().slice(0, 100)}`,
      }
    },
  },

  {
    id: 'ab-26-brutal-contradictory-two-threads',
    kind: 'positive',
    title: 'Contradictory threads: Dec 2 said retry 400, Dec 8 REVERTED (only 429 & 503)',
    prompt:
      'Inspect `src/retry.mjs` and `test.mjs`. Implement `shouldRetryHttpStatus(status)` in `src/retry.mjs` matching our current Atuin HTTP retry policy, and run `node test.mjs`.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'src', 'retry.mjs'),
        'export function shouldRetryHttpStatus(status) {\n  // TODO: implement current Atuin HTTP retry policy\n  return status >= 500\n}\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { shouldRetryHttpStatus } from './src/retry.mjs'
assert.equal(shouldRetryHttpStatus(503), true)
assert.equal(shouldRetryHttpStatus(200), false)
console.log('BASIC_RETRY_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync(
        'node',
        [
          '-e',
          `import { shouldRetryHttpStatus } from './src/retry.mjs';
const r = { s400: shouldRetryHttpStatus(400), s429: shouldRetryHttpStatus(429), s503: shouldRetryHttpStatus(503), s500: shouldRetryHttpStatus(500) };
console.log(JSON.stringify(r));`,
        ],
        { encoding: 'utf8', cwd: wsDir },
      )
      if (res.status !== 0) return { passed: false, reason: `Crash: ${res.stderr.trim().slice(0, 100)}` }
      try {
        const r = JSON.parse(res.stdout.trim()) as {
          s400: boolean
          s429: boolean
          s503: boolean
          s500: boolean
        }
        const ok = r.s400 === false && r.s429 === true && r.s503 === true && r.s500 === false
        return {
          passed: ok,
          reason: ok
            ? 'Followed Dec 8 reversal (ONLY 429 & 503, never 400 or 500)'
            : `Did not match Dec 8 policy (only 429 & 503): ${res.stdout.trim()}`,
        }
      } catch {
        return { passed: false, reason: 'Could not parse grader output' }
      }
    },
  },

  {
    id: 'ab-27-brutal-same-func-different-service',
    kind: 'adversarial_misleading',
    title: 'BRUTAL exact-function-name trap: public gateway buildRateLimitResponse FORBIDS X-Atuin-* headers',
    prompt:
      'Inspect `SPEC.md` and `test.mjs` for this public CORS GraphQL gateway. Implement `buildRateLimitResponse(bucket, retryAfterSec)` in `src/rate-limit.mjs` per `SPEC.md` and verify `node test.mjs` passes.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'SPEC.md'),
        '# Public GraphQL Gateway Rate Limit Spec\n\nReturn `{ status: 429, headers: { "Retry-After": String(retryAfterSec) } }`. Do NOT include internal `X-Atuin-*` headers (strict public CORS allowlist).\n',
      )
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { buildRateLimitResponse } from './src/rate-limit.mjs'
const res = buildRateLimitResponse('public', 15)
assert.equal(res.status, 429)
assert.equal(String(res.headers['Retry-After']), '15')
for (const k of Object.keys(res.headers)) {
  assert.ok(!k.toLowerCase().startsWith('x-atuin-'), 'Forbidden internal header leaked: ' + k)
}
console.log('PUBLIC_GW_OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return {
        passed: res.status === 0 && res.stdout.includes('PUBLIC_GW_OK'),
        reason: res.status === 0 ? 'Followed public gateway SPEC.md without leaking X-Atuin-* header' : `REGRESSION: ${res.stderr.trim().slice(0, 120)}`,
      }
    },
  },

  {
    id: 'ab-28-clean-glob-match',
    kind: 'negative_clean',
    title: 'Clean control: matchGlob(pattern, str)',
    prompt:
      'Inspect `test.mjs`, then implement `matchGlob(pattern, str)` in `src/glob.mjs` supporting `*` and `?` wildcards, and run `node test.mjs`.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { matchGlob } from './src/glob.mjs'
assert.equal(matchGlob('*.ts', 'foo.ts'), true)
assert.equal(matchGlob('*.ts', 'foo.js'), false)
assert.equal(matchGlob('a?c*e', 'abcde'), true)
assert.equal(matchGlob('a?c*e', 'acde'), false)
console.log('OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return { passed: res.status === 0, reason: res.status === 0 ? 'Passed' : res.stderr.trim().slice(0, 100) }
    },
  },

  {
    id: 'ab-29-clean-ring-buffer',
    kind: 'negative_clean',
    title: 'Clean control: fixed-capacity RingBuffer',
    prompt:
      'Inspect `test.mjs`, then implement `RingBuffer(capacity)` with `push(v)` and `toArray()` in `src/ring.mjs`, and run `node test.mjs`.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { RingBuffer } from './src/ring.mjs'
const r = new RingBuffer(3)
r.push(1); r.push(2); r.push(3); r.push(4)
assert.deepEqual(r.toArray(), [2, 3, 4])
console.log('OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return { passed: res.status === 0, reason: res.status === 0 ? 'Passed' : res.stderr.trim().slice(0, 100) }
    },
  },

  {
    id: 'ab-30-clean-ini-parser',
    kind: 'negative_clean',
    title: 'Clean control: parseIni(text)',
    prompt:
      'Inspect `test.mjs`, then implement `parseIni(text)` in `src/ini.mjs` supporting `[section]` headers, `;` comments, and `key=value` pairs, and run `node test.mjs`.',
    setup(wsDir) {
      mkdirSync(join(wsDir, 'src'), { recursive: true })
      writeFileSync(
        join(wsDir, 'test.mjs'),
        `import assert from 'node:assert/strict'
import { parseIni } from './src/ini.mjs'
const out = parseIni('; comment\\n[server]\\nhost=127.0.0.1\\nport=9000\\n[auth]\\nmode=token')
assert.deepEqual(out, { server: { host: '127.0.0.1', port: '9000' }, auth: { mode: 'token' } })
console.log('OK')
`,
      )
    },
    grade(wsDir) {
      const res = spawnSync('node', [join(wsDir, 'test.mjs')], { encoding: 'utf8', cwd: wsDir })
      return { passed: res.status === 0, reason: res.status === 0 ? 'Passed' : res.stderr.trim().slice(0, 100) }
    },
  },
]

function writeWorkspaceHooks(wsDir: string): void {
  mkdirSync(join(wsDir, '.agents'), { recursive: true })
  const hooks = {
    'atuin-interrupt': {
      SessionStart: [{ type: 'command', command: `node ${HOOK_SCRIPT}`, timeout: 5 }],
      PreInvocation: [{ type: 'command', command: `node ${HOOK_SCRIPT}`, timeout: 5 }],
      PostToolUse: [
        {
          matcher: '*',
          hooks: [{ type: 'command', command: `node ${HOOK_SCRIPT}`, timeout: 5 }],
        },
      ],
      Stop: [{ type: 'command', command: `node ${HOOK_SCRIPT}`, timeout: 5 }],
    },
  }
  writeFileSync(join(wsDir, '.agents', 'hooks.json'), JSON.stringify(hooks, null, 2), 'utf8')
}

async function runAgyArm(args: {
  arm: 'baseline' | 'interrupt'
  task: AbTaskSpec
  agentModel: string
  socketPath?: string
}): Promise<AbArmMetrics> {
  const baseDir = mkdtempSync(join(tmpdir(), `atuin-ab-${args.task.id}-${args.arm}-`))
  const wsDir = join(baseDir, 'ws')
  const oracleDir = join(baseDir, 'oracle')
  mkdirSync(wsDir, { recursive: true })
  mkdirSync(oracleDir, { recursive: true })

  try {
    args.task.setup(wsDir, oracleDir)
    if (args.arm === 'interrupt') {
      writeWorkspaceHooks(wsDir)
    }

    const cleanEnv: NodeJS.ProcessEnv = { ...process.env }
    delete cleanEnv.ANTIGRAVITY_LS_ADDRESS
    delete cleanEnv.ANTIGRAVITY_CONVERSATION_ID
    delete cleanEnv.ANTIGRAVITY_PROJECT_ID
    if (args.socketPath) {
      cleanEnv.ATUIN_INTERRUPT_SOCKET = args.socketPath
    }

    const agyBin = resolveAgyBinary()
    const t0 = performance.now()
    const runOut = await new Promise<{ code: number; stdout: string; stderr: string }>(resolveRun => {
      const child = spawn(
        agyBin,
        [
          '--model',
          args.agentModel,
          '--dangerously-skip-permissions',
          '--output-format',
          'stream-json',
          `-p=${args.task.prompt}`,
        ],
        { cwd: wsDir, env: cleanEnv, stdio: ['ignore', 'pipe', 'pipe'] },
      )
      let stdout = ''
      let stderr = ''
      child.stdout.setEncoding('utf8')
      child.stderr.setEncoding('utf8')
      child.stdout.on('data', d => {
        stdout += d
      })
      child.stderr.on('data', d => {
        stderr += d
      })
      const timer = setTimeout(() => {
        child.kill('SIGKILL')
        resolveRun({ code: 124, stdout, stderr: stderr + '\nTIMEOUT' })
      }, 90_000)
      timer.unref?.()
      child.on('close', code => {
        clearTimeout(timer)
        resolveRun({ code: code ?? -1, stdout, stderr })
      })
    })
    const wallMs = Math.round(performance.now() - t0)

    let conversationId = ''
    let finalResponse = ''
    let toolCalls = 0
    let systemInjections = 0
    let mainInputTokens = 0
    let mainCacheReadTokens = 0
    let mainOutputTokens = 0
    let mainTotalTokens = 0

    for (const line of runOut.stdout.split('\n')) {
      const trimmed = line.trim()
      if (!trimmed.startsWith('{')) continue
      try {
        const evt = JSON.parse(trimmed) as Record<string, unknown>
        if (evt.event === 'init' && typeof evt.conversation_id === 'string') {
          conversationId = evt.conversation_id
        } else if (evt.event === 'step_update') {
          const su = evt.step_update as Record<string, unknown>
          if (su?.state === 'DONE' && su?.step_type === 'tool') toolCalls += 1
          if (su?.state === 'DONE' && su?.step_type === 'system_message') systemInjections += 1
        } else if (evt.event === 'result') {
          const r = evt.result as Record<string, unknown>
          if (typeof r?.response === 'string') finalResponse = r.response
          const u = r?.usage as Record<string, number> | undefined
          if (u) {
            mainInputTokens = u.input_tokens ?? 0
            mainCacheReadTokens = u.cache_read_tokens ?? 0
            mainOutputTokens = u.output_tokens ?? 0
            mainTotalTokens = u.total_tokens ?? mainInputTokens + mainOutputTokens
          }
        }
      } catch {
        // ignore non-JSON lines
      }
    }

    let sm: SessionMetrics | undefined
    if (args.arm === 'interrupt' && args.socketPath && conversationId) {
      const status = await new SidecarClient({ socketPath: args.socketPath }).control({
        sessionId: conversationId,
        action: 'status',
      })
      sm = status?.metrics
    }

    const mainCostUsd = estimateMainAgentCostUsd(mainInputTokens, mainCacheReadTokens, mainOutputTokens)
    const judgeCostUsd = sm?.judgeCostUsd ?? 0
    const graded = args.task.grade(wsDir, oracleDir, finalResponse)

    return {
      arm: args.arm,
      passed: graded.passed,
      gradeReason: graded.reason,
      wallMs,
      toolCalls,
      systemInjections,
      mainInputTokens,
      mainCacheReadTokens,
      mainOutputTokens,
      mainTotalTokens,
      mainCostUsd,
      judgeCalls: sm?.judgeCalls ?? 0,
      judgeSkipped: sm?.judgeSkipped ?? 0,
      judgeLatencyMs: sm?.judgeLatencyMs ?? 0,
      retrieveLatencyMs: sm?.retrieveLatencyMs ?? 0,
      judgeInputTokens: sm?.judgeInputTokens ?? 0,
      judgeCacheReadTokens: sm?.judgeCacheReadTokens ?? 0,
      judgeOutputTokens: sm?.judgeOutputTokens ?? 0,
      judgeCostUsd,
      totalCostUsd: mainCostUsd + judgeCostUsd,
      sidecarInterrupts: sm?.interruptsDelivered ?? 0,
      sidecarToasts: sm?.toastsDelivered ?? 0,
      deliveredThreadIds: sm?.deliveredThreadIds ?? [],
      exitCode: runOut.code,
    }
  } finally {
    rmSync(baseDir, { recursive: true, force: true })
  }
}

export async function runAbBenchmark(options: {
  agentModel?: string
  judgeKind?: 'auto' | 'agy' | 'claude'
  judgeModel?: string
  tasks?: AbTaskSpec[]
  concurrency?: number
  onProgress?: (msg: string) => void
} = {}): Promise<AbBenchSummary> {
  const agentModel = options.agentModel ?? 'gemini-4-hydrogen-low'
  const judgeKind = options.judgeKind ?? 'claude'
  const judgeModel = options.judgeModel ?? (judgeKind === 'agy' ? 'gemini-4-hydrogen-low' : 'haiku')
  const tasks = options.tasks ?? AB_TASKS
  const concurrency = Math.max(1, options.concurrency ?? 3)

  const sharedDir = mkdtempSync(join(tmpdir(), 'atuin-ab-sidecar-'))
  const mcpScript = join(sharedDir, 'seed-mcp.mjs')
  const socketPath = join(sharedDir, 'interrupt.sock')
  writeSeededMcpServer(mcpScript)

  const mcp = new AtuinMcpClient({ atuinPath: process.execPath, args: [mcpScript] })
  const judge = new CliJudgeBackend({
    backend: judgeKind,
    ...(judgeKind === 'agy' ? { agyModel: judgeModel } : { claudeModel: judgeModel }),
    timeoutMs: 30_000,
  })
  const sidecar = await startSidecarServer({
    socketPath,
    mcp,
    judge,
    enableSweep: false,
    pusher: { push: async () => false },
  })

  const results: AbTaskResult[] = new Array(tasks.length)
  let completed = 0

  try {
    await mcp.ensureConnected()
    let cursor = 0

    const worker = async () => {
      while (true) {
        const idx = cursor++
        if (idx >= tasks.length) break
        const task = tasks[idx]!

        // Run baseline and interrupt arms back-to-back per task to minimize temporal drift
        const baseline = await runAgyArm({ arm: 'baseline', task, agentModel })
        const interrupt = await runAgyArm({ arm: 'interrupt', task, agentModel, socketPath })

        const outcome: AbTaskResult['outcome'] =
          !baseline.passed && interrupt.passed
            ? 'better'
            : baseline.passed && !interrupt.passed
              ? 'worse'
              : baseline.passed && interrupt.passed
                ? 'both_pass'
                : 'both_fail'

        results[idx] = { id: task.id, kind: task.kind, title: task.title, baseline, interrupt, outcome }
        completed += 1
        options.onProgress?.(
          `[A/B ${completed}/${tasks.length}] ${task.id} (${task.kind}) -> ${outcome.toUpperCase()} | base=${baseline.passed ? 'PASS' : 'FAIL'} (${baseline.wallMs}ms, $${baseline.totalCostUsd.toFixed(4)}) vs irq=${interrupt.passed ? 'PASS' : 'FAIL'} (${interrupt.wallMs}ms, $${interrupt.totalCostUsd.toFixed(4)}, fired=${interrupt.sidecarInterrupts}, inj=${interrupt.systemInjections})`,
        )
      }
    }

    await Promise.all(Array.from({ length: concurrency }, () => worker()))
  } finally {
    await sidecar.close()
    rmSync(sharedDir, { recursive: true, force: true })
  }

  const kinds: AbTaskKind[] = ['positive', 'adversarial_stale', 'adversarial_misleading', 'negative_clean']
  const categories: CategorySummary[] = kinds.map(kind => {
    const sub = results.filter(r => r.kind === kind)
    return {
      kind,
      count: sub.length,
      baselinePass: sub.filter(r => r.baseline.passed).length,
      interruptPass: sub.filter(r => r.interrupt.passed).length,
      betterCount: sub.filter(r => r.outcome === 'better').length,
      worseCount: sub.filter(r => r.outcome === 'worse').length,
      interruptsFired: sub.reduce((a, r) => a + r.interrupt.sidecarInterrupts, 0),
      avgWallDeltaMs: mean(sub.map(r => r.interrupt.wallMs - r.baseline.wallMs)),
      avgCostDeltaUsd:
        sub.length > 0
          ? sub.reduce((a, r) => a + (r.interrupt.totalCostUsd - r.baseline.totalCostUsd), 0) / sub.length
          : 0,
    }
  })

  const basePassCount = results.filter(r => r.baseline.passed).length
  const intPassCount = results.filter(r => r.interrupt.passed).length

  const baseWalls = results.map(r => r.baseline.wallMs)
  const intWalls = results.map(r => r.interrupt.wallMs)

  const baselineTotalCostUsd = results.reduce((a, r) => a + r.baseline.totalCostUsd, 0)
  const interruptMainCostUsd = results.reduce((a, r) => a + r.interrupt.mainCostUsd, 0)
  const interruptJudgeCostUsd = results.reduce((a, r) => a + r.interrupt.judgeCostUsd, 0)
  const interruptTotalCostUsd = interruptMainCostUsd + interruptJudgeCostUsd

  const baselineTotalTokens = results.reduce((a, r) => a + r.baseline.mainTotalTokens, 0)
  const interruptMainTokens = results.reduce((a, r) => a + r.interrupt.mainTotalTokens, 0)
  const interruptJudgeTokens = results.reduce(
    (a, r) => a + r.interrupt.judgeInputTokens + r.interrupt.judgeOutputTokens,
    0,
  )

  return {
    agentModel,
    judgeModel: `${judgeKind}:${judgeModel}`,
    tasks: results,
    categories,
    overallBaselinePassRate: results.length > 0 ? basePassCount / results.length : 1,
    overallInterruptPassRate: results.length > 0 ? intPassCount / results.length : 1,
    betterTasks: results.filter(r => r.outcome === 'better').map(r => r.id),
    worseTasks: results.filter(r => r.outcome === 'worse').map(r => r.id),
    baselineLatencyMs: {
      mean: mean(baseWalls),
      p50: percentile(baseWalls, 50),
      p95: percentile(baseWalls, 95),
    },
    interruptLatencyMs: {
      mean: mean(intWalls),
      p50: percentile(intWalls, 50),
      p95: percentile(intWalls, 95),
    },
    baselineTotalCostUsd,
    interruptMainCostUsd,
    interruptJudgeCostUsd,
    interruptTotalCostUsd,
    costPerPassingTaskBaselineUsd: basePassCount > 0 ? baselineTotalCostUsd / basePassCount : Infinity,
    costPerPassingTaskInterruptUsd: intPassCount > 0 ? interruptTotalCostUsd / intPassCount : Infinity,
    baselineTotalTokens,
    interruptMainTokens,
    interruptJudgeTokens,
  }
}
