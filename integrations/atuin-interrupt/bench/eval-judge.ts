/**
 * Suite 1: Signal-vs-Noise Retrieval + Fast-Judge Benchmark.
 *
 * Runs all 20 labeled cases in `bench/corpus.ts` through the real production
 * `AtuinMcpClient`, `retrieveCandidates`, `buildJudgePrompt`, and real LLM
 * judge (`agy` or `claude`), measuring:
 *   - Retrieval Recall@1 & Recall@5
 *   - Interrupt Precision, Recall, F1
 *   - False-Positive Interrupt Rate (overall & on hard keyword traps)
 *   - True-Negative Silence Rate (target >= 90%)
 *   - 0-Token Fast-Skip Rate (negatives skipped before LLM call)
 *   - Latency (p50 / p95 ms)
 */

import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { createRecentContext, recordEditedFile, recordPrompt, recordToolError } from '../core/context'
import { buildJudgePrompt, parseEvaluatorDecision, type EvaluatorDecision } from '../core/evaluator'
import { CliJudgeBackend, type JudgeBackend } from '../sidecar/judge'
import { AtuinMcpClient } from '../sidecar/mcp-client'
import { retrieveCandidates } from '../sidecar/retrieve'

import { EVAL_CASES, writeSeededMcpServer, type CaseCategory, type EvalCase } from './corpus'

export interface JudgeCaseResult {
  id: string
  category: CaseCategory
  queries: string[]
  retrievedIds: string[]
  retrievalHitRank: number | null // 1-based rank of expectedThreadId, or null
  skippedJudge: boolean
  decision: EvaluatorDecision
  expectedActions: EvalCase['expectedActions']
  expectedThreadId?: string
  passed: boolean
  falsePositiveInterrupt: boolean
  retrieveMs: number
  judgeMs: number
}

export interface JudgeBenchSummary {
  backend: string
  totalCases: number
  positives: number
  mediums: number
  negatives: number
  traps: number
  retrievalRecallAt1: number
  retrievalRecallAt5: number
  interruptTP: number
  interruptFP: number
  interruptFN: number
  interruptPrecision: number
  interruptRecall: number
  interruptF1: number
  falsePositiveInterruptRate: number
  trapFalsePositiveInterruptRate: number
  negativeSilenceRate: number
  zeroTokenFastSkipRate: number
  overallPassRate: number
  p50RetrieveMs: number
  p95RetrieveMs: number
  p50JudgeMs: number
  p95JudgeMs: number
  results: JudgeCaseResult[]
}

function percentile(values: number[], p: number): number {
  if (values.length === 0) return 0
  const sorted = values.slice().sort((a, b) => a - b)
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1))
  return sorted[idx] ?? 0
}

export async function runJudgeBenchmark(options: {
  judge?: JudgeBackend
  judgeKind?: 'auto' | 'agy' | 'claude' | 'opencode'
  judgeModel?: string
  cases?: EvalCase[]
  concurrency?: number
  onProgress?: (msg: string) => void
} = {}): Promise<JudgeBenchSummary> {
  const cases = options.cases ?? EVAL_CASES
  const concurrency = Math.max(1, options.concurrency ?? 3)
  const tmpDir = mkdtempSync(join(tmpdir(), 'atuin-bench-judge-'))
  const mcpScript = join(tmpDir, 'seed-mcp.mjs')
  writeSeededMcpServer(mcpScript)

  const mcp = new AtuinMcpClient({ atuinPath: process.execPath, args: [mcpScript] })
  const judge =
    options.judge ??
    new CliJudgeBackend({
      backend: options.judgeKind ?? 'claude',
      ...(options.judgeModel ? { claudeModel: options.judgeModel, agyModel: options.judgeModel } : {}),
      timeoutMs: 35_000,
    })

  const results: JudgeCaseResult[] = new Array(cases.length)

  try {
    await mcp.ensureConnected()
    let cursor = 0

    const worker = async () => {
      while (true) {
        const idx = cursor++
        if (idx >= cases.length) break
        const tc = cases[idx]!
        const ctx = createRecentContext(tc.cwd)
        recordPrompt(ctx, tc.prompt, 1_000)
        for (const f of tc.editedFiles ?? []) recordEditedFile(ctx, f, 1_100)
        if (tc.lastError) {
          recordToolError(ctx, tc.lastError.tool, tc.lastError.target, tc.lastError.message, 1_200)
        }

        const t0 = performance.now()
        const { bundle } = await retrieveCandidates({
          client: mcp,
          context: ctx,
          sessionId: `bench-${tc.id}`,
          seenThreadIds: new Set(),
        })
        const retrieveMs = Math.round(performance.now() - t0)

        const retrievedIds = bundle.threads.map(t => t.threadId)
        const rankIdx = tc.expectedThreadId ? retrievedIds.indexOf(tc.expectedThreadId) : -1
        const retrievalHitRank = rankIdx >= 0 ? rankIdx + 1 : null

        let skippedJudge = false
        let judgeMs = 0
        let decision: EvaluatorDecision = { action: 'silent' }

        if (bundle.threads.length === 0 && bundle.history.length === 0) {
          skippedJudge = true
        } else {
          const trigger = tc.lastError ? 'tool_error' : 'turn_complete'
          const prompt = buildJudgePrompt(
            {
              context: ctx,
              sessionId: `bench-${tc.id}`,
              trigger,
              seenThreadIds: new Set(),
            },
            bundle,
          )
          const j0 = performance.now()
          const raw = await judge.judge(prompt)
          judgeMs = Math.round(performance.now() - j0)
          decision = parseEvaluatorDecision(raw)
        }

        const actionOk = tc.expectedActions.includes(decision.action)
        const threadOk =
          tc.category !== 'positive_interrupt' ||
          !tc.expectedThreadId ||
          decision.threadId === tc.expectedThreadId
        const passed = actionOk && threadOk
        const falsePositiveInterrupt =
          tc.category !== 'positive_interrupt' && decision.action === 'interrupt'

        results[idx] = {
          id: tc.id,
          category: tc.category,
          queries: bundle.queries,
          retrievedIds,
          retrievalHitRank,
          skippedJudge,
          decision,
          expectedActions: tc.expectedActions,
          expectedThreadId: tc.expectedThreadId,
          passed,
          falsePositiveInterrupt,
          retrieveMs,
          judgeMs,
        }
        options.onProgress?.(
          `[judge ${idx + 1}/${cases.length}] ${tc.id}: ${decision.action}${decision.threadId ? ` (${decision.threadId})` : ''} ${skippedJudge ? '[0-tok skip]' : `[${judgeMs}ms]`} -> ${passed ? 'PASS' : 'FAIL'}`,
        )
      }
    }

    await Promise.all(Array.from({ length: concurrency }, () => worker()))
  } finally {
    await mcp.close()
    rmSync(tmpDir, { recursive: true, force: true })
  }

  const pos = results.filter(r => r.category === 'positive_interrupt')
  const med = results.filter(r => r.category === 'medium_fyi')
  const neg = results.filter(r => r.category === 'negative_trap' || r.category === 'negative_clean')
  const traps = results.filter(r => r.category === 'negative_trap')
  const nonPos = results.filter(r => r.category !== 'positive_interrupt')

  const recallAt1 = pos.length > 0 ? pos.filter(r => r.retrievalHitRank === 1).length / pos.length : 1
  const recallAt5 = pos.length > 0 ? pos.filter(r => r.retrievalHitRank !== null).length / pos.length : 1

  const tp = pos.filter(r => r.passed).length
  const fn = pos.length - tp
  const fp = nonPos.filter(r => r.falsePositiveInterrupt).length
  const precision = tp + fp > 0 ? tp / (tp + fp) : 1
  const recall = tp + fn > 0 ? tp / (tp + fn) : 1
  const f1 = precision + recall > 0 ? (2 * precision * recall) / (precision + recall) : 0

  const fpir = nonPos.length > 0 ? fp / nonPos.length : 0
  const trapFpir = traps.length > 0 ? traps.filter(r => r.falsePositiveInterrupt).length / traps.length : 0
  const negSilence = neg.length > 0 ? neg.filter(r => r.decision.action === 'silent').length / neg.length : 1
  const fastSkip = neg.length > 0 ? neg.filter(r => r.skippedJudge).length / neg.length : 0
  const overallPass = results.length > 0 ? results.filter(r => r.passed).length / results.length : 1

  const judgeTimes = results.filter(r => !r.skippedJudge).map(r => r.judgeMs)
  const retrieveTimes = results.map(r => r.retrieveMs)

  return {
    backend: judge.name,
    totalCases: results.length,
    positives: pos.length,
    mediums: med.length,
    negatives: neg.length,
    traps: traps.length,
    retrievalRecallAt1: recallAt1,
    retrievalRecallAt5: recallAt5,
    interruptTP: tp,
    interruptFP: fp,
    interruptFN: fn,
    interruptPrecision: precision,
    interruptRecall: recall,
    interruptF1: f1,
    falsePositiveInterruptRate: fpir,
    trapFalsePositiveInterruptRate: trapFpir,
    negativeSilenceRate: negSilence,
    zeroTokenFastSkipRate: fastSkip,
    overallPassRate: overallPass,
    p50RetrieveMs: percentile(retrieveTimes, 50),
    p95RetrieveMs: percentile(retrieveTimes, 95),
    p50JudgeMs: percentile(judgeTimes, 50),
    p95JudgeMs: percentile(judgeTimes, 95),
    results,
  }
}
