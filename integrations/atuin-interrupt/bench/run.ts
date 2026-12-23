#!/usr/bin/env bun
/**
 * Reproducible Atuin Interrupt Benchmark CLI.
 *
 * Runs:
 *   1) Suite 1 (`--judge`): 22-case Retrieval + Fast-Judge Signal-vs-Noise eval
 *   2) Suite 2 (`--ab`):    20-task Live Agent A/B eval (Baseline vs +Interrupt),
 *      including positive cross-session tasks, adversarial stale/override/misleading
 *      traps designed to uncover regressions, and clean negative controls — with
 *      full latency and main-agent + judge USD cost accounting.
 *
 * Usage:
 *   bun bench/run.ts [--all] [--judge] [--ab] [--concurrency 3] [--judge-backend claude|agy] [--agent-model <model>] [--out <file.md>]
 */

import { writeFileSync } from 'node:fs'

import { AB_TASKS, runAbBenchmark, type AbBenchSummary } from './eval-ab'
import { runJudgeBenchmark, type JudgeBenchSummary } from './eval-judge'

const args = process.argv.slice(2)
const hasFlag = (f: string) => args.includes(f)
const getArg = (f: string): string | undefined => {
  const idx = args.indexOf(f)
  return idx !== -1 ? args[idx + 1] : undefined
}

const runJudge = hasFlag('--judge') || hasFlag('--all') || (!hasFlag('--ab') && !hasFlag('--judge'))
const runAb = hasFlag('--ab') || hasFlag('--all') || (!hasFlag('--ab') && !hasFlag('--judge'))
const judgeKind = (getArg('--judge-backend') as 'agy' | 'claude' | 'auto' | undefined) ?? 'claude'
const judgeModel = getArg('--judge-model')
const agentModel = getArg('--agent-model') ?? 'gemini-4-hydrogen-low'
const concurrency = Number(getArg('--concurrency') ?? 3)
const outFile = getArg('--out')

const pct = (v: number) => `${(v * 100).toFixed(1)}%`
const usd = (v: number) => (Number.isFinite(v) ? `$${v.toFixed(4)}` : 'n/a')
const signedMs = (v: number) => `${v >= 0 ? '+' : ''}${Math.round(v)}ms`
const signedUsd = (v: number) => `${v >= 0 ? '+' : '-'}$${Math.abs(v).toFixed(4)}`

function formatMarkdownReport(judge?: JudgeBenchSummary, ab?: AbBenchSummary): string {
  const lines: string[] = [
    '# Atuin Interrupt Benchmark Report',
    '',
    `Generated: ${new Date().toISOString()}`,
    '',
  ]

  if (judge) {
    lines.push(
      `## Suite 1: Retrieval & Fast-Judge Signal-vs-Noise (${judge.totalCases} Cases)`,
      '',
      `Judge backend: \`${judge.backend}\``,
      '',
      '| Metric | Value | Target |',
      '| --- | ---: | ---: |',
      `| Retrieval Recall@1 (Positives) | ${pct(judge.retrievalRecallAt1)} | >= 80% |`,
      `| Retrieval Recall@5 (Positives) | ${pct(judge.retrievalRecallAt5)} | >= 95% |`,
      `| Interrupt Precision | ${pct(judge.interruptPrecision)} (${judge.interruptTP} TP / ${judge.interruptFP} FP) | >= 90% |`,
      `| Interrupt Recall | ${pct(judge.interruptRecall)} (${judge.interruptTP}/${judge.positives}) | >= 80% |`,
      `| Interrupt F1 | ${pct(judge.interruptF1)} | >= 85% |`,
      `| False-Positive Interrupt Rate (all non-positives) | ${pct(judge.falsePositiveInterruptRate)} | <= 5% |`,
      `| Hard Keyword-Trap FP Interrupt Rate | ${pct(judge.trapFalsePositiveInterruptRate)} | 0% |`,
      `| Negative Silence Rate | ${pct(judge.negativeSilenceRate)} | >= 90% |`,
      `| 0-Token Fast-Skip Rate (Negatives) | ${pct(judge.zeroTokenFastSkipRate)} | higher is cheaper |`,
      `| Overall Case Pass Rate | ${pct(judge.overallPassRate)} | >= 90% |`,
      `| Retrieval Latency (p50 / p95) | ${judge.p50RetrieveMs}ms / ${judge.p95RetrieveMs}ms | < 500ms |`,
      `| Judge Latency (p50 / p95, non-skipped) | ${judge.p50JudgeMs}ms / ${judge.p95JudgeMs}ms | background |`,
      '',
    )
  }

  if (ab) {
    const wallMeanDelta = ab.interruptLatencyMs.mean - ab.baselineLatencyMs.mean
    const wallP50Delta = ab.interruptLatencyMs.p50 - ab.baselineLatencyMs.p50
    const wallP95Delta = ab.interruptLatencyMs.p95 - ab.baselineLatencyMs.p95
    const costDeltaUsd = ab.interruptTotalCostUsd - ab.baselineTotalCostUsd
    const costDeltaPct =
      ab.baselineTotalCostUsd > 0 ? (costDeltaUsd / ab.baselineTotalCostUsd) * 100 : 0

    lines.push(
      `## Suite 2: Live Agent End-to-End A/B Benchmark (${ab.tasks.length} Tasks — Baseline vs. +Atuin Interrupt)`,
      '',
      `Agent model: \`${ab.agentModel}\` · Fast judge: \`${ab.judgeModel}\` · Transport: Unix Domain Socket (\`0600\`)`,
      '',
      '### Pass Rate by Category',
      '',
      '| Category | Tasks | Baseline Pass | + Interrupt Pass | Better / Worse | Irq Fired | Avg Latency Δ | Avg Cost Δ |',
      '| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |',
    )
    for (const c of ab.categories) {
      lines.push(
        `| \`${c.kind}\` | ${c.count} | ${c.baselinePass}/${c.count} (${pct(c.baselinePass / c.count)}) | ${c.interruptPass}/${c.count} (${pct(c.interruptPass / c.count)}) | +${c.betterCount} / -${c.worseCount} | ${c.interruptsFired} | ${signedMs(c.avgWallDeltaMs)} | ${signedUsd(c.avgCostDeltaUsd)} |`,
      )
    }

    lines.push(
      `| **OVERALL** | **${ab.tasks.length}** | **${pct(ab.overallBaselinePassRate)}** | **${pct(ab.overallInterruptPassRate)}** | **+${ab.betterTasks.length} / -${ab.worseTasks.length}** | **${ab.tasks.reduce((a, t) => a + t.interrupt.sidecarInterrupts, 0)}** | **${signedMs(wallMeanDelta)}** | **${signedUsd(costDeltaUsd / Math.max(1, ab.tasks.length))}** |`,
      '',
      '### Cost & Latency Summary',
      '',
      '> Main-agent USD estimated at flash-tier list rates ($0.15/1M input, $0.0375/1M cached, $0.60/1M output); judge USD uses exact `total_cost_usd` reported by Claude Code (`haiku`).',
      '',
      '| Metric | Baseline | + Atuin Interrupt | Delta |',
      '| --- | ---: | ---: | ---: |',
      `| Wall-Clock Latency (mean) | ${ab.baselineLatencyMs.mean}ms | ${ab.interruptLatencyMs.mean}ms | ${signedMs(wallMeanDelta)} |`,
      `| Wall-Clock Latency (p50) | ${ab.baselineLatencyMs.p50}ms | ${ab.interruptLatencyMs.p50}ms | ${signedMs(wallP50Delta)} |`,
      `| Wall-Clock Latency (p95) | ${ab.baselineLatencyMs.p95}ms | ${ab.interruptLatencyMs.p95}ms | ${signedMs(wallP95Delta)} |`,
      `| Main Agent Tokens (all ${ab.tasks.length} tasks) | ${ab.baselineTotalTokens.toLocaleString()} | ${ab.interruptMainTokens.toLocaleString()} | ${ab.interruptMainTokens - ab.baselineTotalTokens >= 0 ? '+' : ''}${(ab.interruptMainTokens - ab.baselineTotalTokens).toLocaleString()} |`,
      `| Background Judge Tokens (all ${ab.tasks.length} tasks) | 0 | ${ab.interruptJudgeTokens.toLocaleString()} | +${ab.interruptJudgeTokens.toLocaleString()} |`,
      `| Main Agent Cost (all ${ab.tasks.length} tasks) | ${usd(ab.baselineTotalCostUsd)} | ${usd(ab.interruptMainCostUsd)} | ${signedUsd(ab.interruptMainCostUsd - ab.baselineTotalCostUsd)} |`,
      `| Background Judge Cost (all ${ab.tasks.length} tasks) | $0.0000 | ${usd(ab.interruptJudgeCostUsd)} | ${signedUsd(ab.interruptJudgeCostUsd)} |`,
      `| **Combined Total Cost** | **${usd(ab.baselineTotalCostUsd)}** | **${usd(ab.interruptTotalCostUsd)}** | **${signedUsd(costDeltaUsd)} (${costDeltaPct >= 0 ? '+' : ''}${costDeltaPct.toFixed(1)}%)** |`,
      `| **Cost per Passing Task** | **${usd(ab.costPerPassingTaskBaselineUsd)}** | **${usd(ab.costPerPassingTaskInterruptUsd)}** | **${signedUsd(ab.costPerPassingTaskInterruptUsd - ab.costPerPassingTaskBaselineUsd)}** |`,
      '',
      '### Where Atuin Interrupt Scored BETTER vs. WORSE',
      '',
      `- **Scored BETTER (${ab.betterTasks.length})**: ${ab.betterTasks.length > 0 ? ab.betterTasks.map(id => `\`${id}\``).join(', ') : '_none_'}`,
      `- **Scored WORSE (${ab.worseTasks.length})**: ${ab.worseTasks.length > 0 ? ab.worseTasks.map(id => `\`${id}\``).join(', ') : '_none_'}`,
      '',
      '### Per-Task Results',
      '',
      '| Task | Category | Outcome | Baseline | + Interrupt | Irq/Inj (Threads) | Total Cost (Base → Irq) | Notes |',
      '| --- | --- | --- | --- | --- | --- | --- | --- |',
    )

    for (const t of ab.tasks) {
      const threads = t.interrupt.deliveredThreadIds.length > 0 ? ` (${t.interrupt.deliveredThreadIds.join(',')})` : ''
      const note =
        t.outcome === 'worse'
          ? `**REGRESSION**: ${t.interrupt.gradeReason}`
          : t.outcome === 'better'
            ? `**WIN**: ${t.interrupt.gradeReason}`
            : t.interrupt.gradeReason
      lines.push(
        `| \`${t.id}\` | ${t.kind} | **${t.outcome.toUpperCase()}** | ${t.baseline.passed ? 'PASS' : 'FAIL'} (${t.baseline.wallMs}ms) | ${t.interrupt.passed ? 'PASS' : 'FAIL'} (${t.interrupt.wallMs}ms) | ${t.interrupt.sidecarInterrupts}/${t.interrupt.systemInjections}${threads} | ${usd(t.baseline.totalCostUsd)} → ${usd(t.interrupt.totalCostUsd)} | ${note} |`,
      )
    }
    lines.push('')
  }

  const verdicts: string[] = []
  if (judge) {
    verdicts.push(
      `Suite 1 (Classifier/Retrieval): Precision=${pct(judge.interruptPrecision)}, Recall=${pct(judge.interruptRecall)}, FPIR=${pct(judge.falsePositiveInterruptRate)}, 0-tok skip=${pct(judge.zeroTokenFastSkipRate)}`,
    )
  }
  if (ab) {
    const netDiff = ab.betterTasks.length - ab.worseTasks.length
    verdicts.push(
      `Suite 2 (${ab.tasks.length}-Task Adversarial A/B): Overall ${pct(ab.overallBaselinePassRate)} → ${pct(ab.overallInterruptPassRate)} (+${ab.betterTasks.length} wins, -${ab.worseTasks.length} regressions, net ${netDiff >= 0 ? '+' : ''}${netDiff}); Total cost ${usd(ab.baselineTotalCostUsd)} → ${usd(ab.interruptTotalCostUsd)}; Mean latency ${ab.baselineLatencyMs.mean}ms → ${ab.interruptLatencyMs.mean}ms`,
    )
  }
  lines.push('## Honest Verdict', '', ...verdicts.map(v => `- ${v}`), '')
  return lines.join('\n')
}

let judgeSummary: JudgeBenchSummary | undefined
let abSummary: AbBenchSummary | undefined

if (runJudge) {
  console.error('=== Running Suite 1: 22-Case Retrieval & Judge Benchmark ===')
  judgeSummary = await runJudgeBenchmark({
    judgeKind,
    judgeModel,
    onProgress: msg => console.error(msg),
  })
}

if (runAb) {
  console.error(`\n=== Running Suite 2: ${AB_TASKS.length}-Task Live Agent A/B Benchmark (concurrency=${concurrency}) ===`)
  abSummary = await runAbBenchmark({
    agentModel,
    judgeKind: judgeKind === 'auto' ? 'claude' : judgeKind,
    judgeModel,
    concurrency,
    onProgress: msg => console.error(msg),
  })
}

const report = formatMarkdownReport(judgeSummary, abSummary)
console.log('\n' + report)

if (outFile) {
  writeFileSync(outFile, report, 'utf8')
  console.error(`\nSaved report to ${outFile}`)
}
