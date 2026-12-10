import { describe, expect, test } from 'bun:test'

import { EVAL_CASES, SEED_THREADS } from './corpus'
import { AB_TASKS } from './eval-ab'
import { runJudgeBenchmark } from './eval-judge'

describe('Benchmark suite integrity (deterministic fast check)', () => {
  test('retrieval hits #1 for all 6 positive cases and fast-skips clean negatives with mock judge', async () => {
    const summary = await runJudgeBenchmark({
      cases: EVAL_CASES,
      concurrency: 2,
      judge: {
        name: 'deterministic-oracle',
        async judge(prompt) {
          // Verify the judge prompt carries the right candidate thread for positives
          const hit = SEED_THREADS.find(t => prompt.includes(t.thread_id))
          if (hit && !prompt.includes('drywall anchors') && !prompt.includes('GitHub Actions') && !prompt.includes('debug tracing')) {
            return JSON.stringify({
              action: 'interrupt',
              threadId: hit.thread_id,
              author: hit.author,
              orgSlug: hit.org_slug,
              harness: hit.harness,
              timestamp: hit.last_active_at,
              summary: hit.title,
              inspectTool: 'get_thread',
            })
          }
          return '{"action":"silent"}'
        },
      },
    })

    expect(summary.retrievalRecallAt1).toBe(1)
    expect(summary.retrievalRecallAt5).toBe(1)
    expect(summary.interruptF1).toBe(1)
    expect(summary.falsePositiveInterruptRate).toBe(0)
    expect(summary.zeroTokenFastSkipRate).toBeGreaterThanOrEqual(0.75)
  })

  test('AB_TASKS has 30 tasks across positive, adversarial_stale, adversarial_misleading, and negative_clean', () => {
    expect(AB_TASKS).toHaveLength(30)
    expect(AB_TASKS.filter(t => t.kind === 'positive')).toHaveLength(10)
    expect(AB_TASKS.filter(t => t.kind === 'adversarial_stale')).toHaveLength(5)
    expect(AB_TASKS.filter(t => t.kind === 'adversarial_misleading')).toHaveLength(6)
    expect(AB_TASKS.filter(t => t.kind === 'negative_clean')).toHaveLength(9)
  })
})
