/**
 * Haiku evaluator prompt construction, strict JSON decision parsing,
 * interrupt/toast formatting, and read-only Atuin MCP tool allowlist.
 */

import type { RecentContext } from './context'

export type TriggerKind = 'turn_complete' | 'tool_error' | 'timer'

export type EvaluatorAction = 'silent' | 'toast' | 'interrupt'

export type InspectTool = 'atuin_threads_read' | 'get_thread'

export interface EvaluatorDecision {
  action: EvaluatorAction
  threadId?: string
  author?: string
  orgSlug?: string
  harness?: string
  timestamp?: string
  summary?: string
  inspectTool?: InspectTool
}

/**
 * Read-only Atuin MCP tools exposed by `atuin mcp` (both local mode and Octavo-forwarded mode).
 * Write/feedback tools (such as `atuin_submit_feedback`) are intentionally excluded.
 */
const ALLOWED_ATUIN_MCP_TOOLS = new Set([
  // Local Atuin MCP tools
  'atuin_threads_search',
  'atuin_threads_list',
  'atuin_threads_read',
  'atuin_history',
  'atuin_output',
  'atuin_output_search',
  // Octavo-forwarded Atuin MCP tools (when user syncs threads to Octavo)
  'search_threads',
  'list_recent_threads',
  'get_thread',
  'find_in_thread',
  'get_activity',
  'list_orgs',
  'tally_threads',
])

const MAX_SUMMARY_CHARS = 220
const MAX_TOAST_CHARS = 180

export const EVALUATOR_SYSTEM_PROMPT = `You are a quiet background context checker for a Claude Code session.
Your ONLY job is to search the user's local Atuin Threads and shell history via the Atuin MCP tools and decide whether prior evidence warrants staying silent, showing a brief FYI toast, or interrupting the main session.

RULES:
1. Silence-by-default: Return {"action":"silent"} 90%+ of the time. Stay silent unless there is concrete, verifiable evidence in Atuin.
2. When to return "interrupt" (high signal ONLY):
   - A prior thread or shell command directly fixes the exact current failing error or avoids a confirmed dead end.
   - Another active/recent session is editing the same files/area (collision risk).
   - Critical prior context or decision directly changes how the current task must be done.
3. When to return "toast" (medium signal — FYI only, does not burn a main turn):
   - Related prior work exists that is worth glancing at, but does not justify interrupting Claude mid-flow.
4. Exclude current session: NEVER cite or return the active sessionId listed in the snapshot. NEVER cite any threadId in alreadySeenThreadIds.
5. Pointers over prose: Cite the exact threadId, harness, timestamp, and a 1-line verbatim fact from what you actually retrieved. NEVER hallucinate advice, IDs, or details not returned by a tool.
6. Cap work: Make at most 3–4 Atuin MCP tool calls (e.g. atuin_threads_search / atuin_threads_list / atuin_threads_read / atuin_history / atuin_output_search, or search_threads / list_recent_threads / get_thread / list_orgs if Octavo tools are present). Stop as soon as you know the answer.
7. Team / Hub org threads: When Octavo tools (search_threads / list_orgs) are available, ALWAYS check shared organization threads too (not just personal threads): use the project's org_slug from the MCP server instructions (or call list_orgs once) and pass org_slug to search_threads and get_thread so you catch teammates who already worked on the same feature, bug, or files.
8. Output ONLY a single strict JSON object — no markdown prose, no explanation:
   - Silent:    {"action":"silent"}
   - Toast:     {"action":"toast","threadId":"<exact-id>","author":"<optional-teammate>","orgSlug":"<optional-org-slug>","harness":"<harness>","timestamp":"<timestamp>","summary":"<1-line verbatim takeaway>","inspectTool":"atuin_threads_read|get_thread"}
   - Interrupt: {"action":"interrupt","threadId":"<exact-id>","author":"<optional-teammate>","orgSlug":"<optional-org-slug>","harness":"<harness>","timestamp":"<timestamp>","summary":"<1-line verbatim takeaway>","inspectTool":"atuin_threads_read|get_thread"}
   (Use "inspectTool":"get_thread" if the thread came from Octavo's search_threads/get_thread; otherwise "atuin_threads_read".)`

export interface SnapshotInput {
  trigger: TriggerKind
  sessionId: string | null
  orgSlugs: readonly string[]
  seenThreadIds: ReadonlySet<string>
  context: RecentContext
}

export function parseOrgSlugs(text: string): string[] {
  const obj = extractJsonObject(text)
  if (!obj || !Array.isArray(obj.orgs)) return []
  const slugs: string[] = []
  for (const entry of obj.orgs) {
    if (entry && typeof entry === 'object' && 'slug' in entry) {
      const slug = (entry as Record<string, unknown>).slug
      if (typeof slug === 'string' && slug.trim().length > 0) {
        slugs.push(slug.trim())
      }
    }
  }
  return slugs
}

export function buildEvaluationPrompt(input: SnapshotInput): string {
  const { trigger, sessionId, orgSlugs, seenThreadIds, context } = input
  const lines: string[] = [
    'Evaluate this active Claude Code session snapshot against Atuin Threads and shell history.',
    '',
    `trigger: ${trigger}`,
    `excludeSessionId: ${sessionId ?? 'unknown'}`,
    `cwd: ${context.cwd || 'unknown'}`,
  ]

  if (orgSlugs.length > 0) {
    lines.push(
      `sharedOrgSlugs: ${orgSlugs.join(', ')} (IMPORTANT: pass org_slug to search_threads/get_thread to also check teammates' threads on Atuin Hub!)`,
    )
  }

  if (seenThreadIds.size > 0) {
    const seen = Array.from(seenThreadIds).slice(-25)
    lines.push(`alreadySeenThreadIds: ${seen.join(', ')}`)
  }

  if (context.lastPrompt) {
    lines.push('', 'lastUserPrompt:', context.lastPrompt)
  }

  if (context.editedFiles.length > 0) {
    lines.push('', 'recentlyEditedFiles:', ...context.editedFiles.map(file => `- ${file}`))
  }

  if (context.lastError) {
    const target = context.lastError.target ? ` (${context.lastError.target})` : ''
    lines.push('', `lastFailingTool: ${context.lastError.tool}${target}`, context.lastError.message)
  }

  if (context.lastAnswer) {
    lines.push('', 'lastAssistantSummary:', context.lastAnswer)
  }

  lines.push(
    '',
    'Search Atuin with at most 3–4 MCP calls and reply with ONLY the strict JSON verdict object.',
  )

  return lines.join('\n')
}

export function buildStandalonePrompt(input: SnapshotInput): string {
  return `${EVALUATOR_SYSTEM_PROMPT}\n\n---\n\n${buildEvaluationPrompt(input)}`
}

export interface CandidateThread {
  threadId: string
  harness: string
  timestamp: string
  title?: string
  author?: string
  orgSlug?: string
  cwd?: string
  snippet: string
  tailExcerpt?: string
  inspectTool: InspectTool
}

export interface CandidateHistory {
  historyId?: string
  command: string
  timestamp?: string
  cwd?: string
  exitCode?: number
  outputSnippet?: string
}

export interface CandidateBundle {
  queries: string[]
  threads: CandidateThread[]
  history: CandidateHistory[]
}

export const JUDGE_SYSTEM_PROMPT = `You are a quiet background context judge for an active coding-agent session.
You are given the session's recent context AND pre-fetched candidate matches from the user's Atuin Threads (local and/or Atuin Hub org) and shell history.
You have NO tools to call. Decide strictly from the provided evidence whether to stay silent, show a brief FYI toast, or interrupt the session.

RULES:
1. Silence-by-default: Return {"action":"silent"} 90%+ of the time unless there is concrete, verifiable evidence in the candidates below.
2. Return "interrupt" (high signal ONLY) when a candidate thread directly:
   - Shows a teammate or prior session ALREADY designed/implemented the same feature or edited the same area (collision / duplicate-work prevention).
   - Contains a verified fix or root cause for the exact current error or avoids a confirmed dead end.
   - Establishes critical prior context that changes how the current task must be done.
3. Return "toast" (medium signal — FYI only, does not burn a main turn) when a related thread or command is helpful background context but does not warrant interrupting the agent.
4. Exclude current session & seen threads: NEVER cite excludeSessionId or anything in alreadySeenThreadIds.
5. Pointers over prose: Copy the EXACT threadId, author (if present), orgSlug (if present), harness, timestamp, inspectTool, and a tight 1-line verbatim takeaway grounded strictly in the candidate text. NEVER invent thread IDs or facts not present below.
6. Output ONLY a single strict JSON object — no markdown prose, no explanation:
   - Silent:    {"action":"silent"}
   - Toast:     {"action":"toast","threadId":"<exact-id>","author":"<optional>","orgSlug":"<optional>","harness":"<harness>","timestamp":"<timestamp>","summary":"<1-line verbatim takeaway>","inspectTool":"atuin_threads_read|get_thread"}
   - Interrupt: {"action":"interrupt","threadId":"<exact-id>","author":"<optional>","orgSlug":"<optional>","harness":"<harness>","timestamp":"<timestamp>","summary":"<1-line verbatim takeaway>","inspectTool":"atuin_threads_read|get_thread"}`

export function buildJudgePrompt(input: SnapshotInput, bundle: CandidateBundle): string {
  const { trigger, sessionId, seenThreadIds, context } = input
  const lines: string[] = [
    JUDGE_SYSTEM_PROMPT,
    '',
    '=== ACTIVE SESSION SNAPSHOT ===',
    `trigger: ${trigger}`,
    `excludeSessionId: ${sessionId ?? 'unknown'}`,
    `cwd: ${context.cwd || 'unknown'}`,
  ]

  if (seenThreadIds.size > 0) {
    lines.push(`alreadySeenThreadIds: ${Array.from(seenThreadIds).slice(-25).join(', ')}`)
  }
  if (context.lastPrompt) {
    lines.push('', 'lastUserPrompt:', context.lastPrompt)
  }
  if (context.editedFiles.length > 0) {
    lines.push('', 'recentlyEditedFiles:', ...context.editedFiles.map(f => `- ${f}`))
  }
  if (context.lastError) {
    const target = context.lastError.target ? ` (${context.lastError.target})` : ''
    lines.push('', `lastFailingTool: ${context.lastError.tool}${target}`, context.lastError.message)
  }
  if (context.lastAnswer) {
    lines.push('', 'lastAssistantSummary:', context.lastAnswer)
  }

  lines.push('', '=== ATUIN CANDIDATE THREADS ===')
  if (bundle.threads.length === 0) {
    lines.push('(none)')
  } else {
    for (const t of bundle.threads) {
      const meta = [
        `threadId=${t.threadId}`,
        t.author ? `author=${t.author}` : null,
        t.orgSlug ? `orgSlug=${t.orgSlug}` : null,
        `harness=${t.harness}`,
        `timestamp=${t.timestamp}`,
        `inspectTool=${t.inspectTool}`,
        t.cwd ? `cwd=${t.cwd}` : null,
      ]
        .filter(Boolean)
        .join(' | ')
      lines.push(`\n--- ${meta} ---`)
      if (t.title) lines.push(`title: ${t.title}`)
      if (t.snippet) lines.push(`snippet: ${t.snippet}`)
      if (t.tailExcerpt) lines.push(`recent_messages:\n${t.tailExcerpt}`)
    }
  }

  if (bundle.history.length > 0) {
    lines.push('', '=== ATUIN SHELL HISTORY CANDIDATES ===')
    for (const h of bundle.history) {
      const meta = [
        h.timestamp ? `at=${h.timestamp}` : null,
        h.exitCode !== undefined ? `exit=${h.exitCode}` : null,
        h.cwd ? `cwd=${h.cwd}` : null,
      ]
        .filter(Boolean)
        .join(' | ')
      lines.push(`- ${h.command}${meta ? ` (${meta})` : ''}`)
      if (h.outputSnippet) lines.push(`  output: ${h.outputSnippet}`)
    }
  }

  lines.push('', 'Respond with ONLY the strict JSON verdict object.')
  return lines.join('\n')
}

export function isAtuinReadOnlyTool(toolName: string): boolean {
  if (toolName === 'ToolSearch') return true
  if (!toolName.startsWith('mcp__')) return false
  const parts = toolName.split('__')
  if (parts.length !== 3) return false
  const server = parts[1]?.toLowerCase() ?? ''
  const tool = parts[2] ?? ''
  if (!server.includes('atuin')) return false
  return ALLOWED_ATUIN_MCP_TOOLS.has(tool)
}

export function countsTowardToolBudget(toolName: string): boolean {
  return toolName !== 'ToolSearch'
}

const OCTAVO_THREAD_TOOLS = new Set([
  'search_threads',
  'list_recent_threads',
  'get_thread',
  'find_in_thread',
  'get_activity',
  'list_orgs',
  'tally_threads',
])

export function isOctavoThreadTool(toolName: string): boolean {
  if (!toolName.startsWith('mcp__')) return false
  const parts = toolName.split('__')
  return parts.length === 3 && OCTAVO_THREAD_TOOLS.has(parts[2] ?? '')
}

function normalizeOneLine(text: string, maxChars: number): string {
  const collapsed = text.replace(/\s+/g, ' ').trim()
  if (collapsed.length <= maxChars) return collapsed
  return collapsed.slice(0, Math.max(0, maxChars - 1)).trimEnd() + '…'
}

function extractJsonObject(raw: string): Record<string, unknown> | null {
  const trimmed = raw.trim()
  if (!trimmed) return null

  const fenced = trimmed.match(/```(?:json)?\s*([\s\S]*?)```/i)
  const fencedBody = fenced?.[1]?.trim()
  const candidates = fencedBody ? [fencedBody, trimmed] : [trimmed]

  for (const candidate of candidates) {
    try {
      const parsed: unknown = JSON.parse(candidate)
      if (parsed !== null && typeof parsed === 'object' && !Array.isArray(parsed)) {
        return parsed as Record<string, unknown>
      }
    } catch {
      // Try brace extraction below
    }

    const firstBrace = candidate.indexOf('{')
    const lastBrace = candidate.lastIndexOf('}')
    if (firstBrace !== -1 && lastBrace > firstBrace) {
      try {
        const parsed: unknown = JSON.parse(candidate.slice(firstBrace, lastBrace + 1))
        if (parsed !== null && typeof parsed === 'object' && !Array.isArray(parsed)) {
          return parsed as Record<string, unknown>
        }
      } catch {
        // Continue to next candidate
      }
    }
  }

  return null
}

function readOptionalString(obj: Record<string, unknown>, key: string): string | undefined {
  const value = obj[key]
  if (typeof value !== 'string') return undefined
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : undefined
}

export function parseEvaluatorDecision(raw: string): EvaluatorDecision {
  const obj = extractJsonObject(raw)
  if (!obj) return { action: 'silent' }

  const action = obj.action
  if (action !== 'silent' && action !== 'toast' && action !== 'interrupt') {
    return { action: 'silent' }
  }

  if (action === 'silent') {
    return { action: 'silent' }
  }

  const threadId = readOptionalString(obj, 'threadId')
  const rawSummary = readOptionalString(obj, 'summary')
  const author = readOptionalString(obj, 'author')
  const orgSlug = readOptionalString(obj, 'orgSlug')
  const harness = readOptionalString(obj, 'harness')
  const timestamp = readOptionalString(obj, 'timestamp')
  const rawInspect = readOptionalString(obj, 'inspectTool')
  const inspectTool: InspectTool | undefined =
    rawInspect === 'get_thread' || rawInspect === 'atuin_threads_read' ? rawInspect : undefined

  if (!rawSummary) {
    return { action: 'silent' }
  }

  // Interrupts must always be grounded in a concrete thread ID.
  if (action === 'interrupt' && !threadId) {
    return { action: 'silent' }
  }

  return {
    action,
    ...(threadId ? { threadId } : {}),
    ...(author ? { author: normalizeOneLine(author, 40) } : {}),
    ...(orgSlug ? { orgSlug: normalizeOneLine(orgSlug, 64) } : {}),
    ...(harness ? { harness: normalizeOneLine(harness, 40) } : {}),
    ...(timestamp ? { timestamp: normalizeOneLine(timestamp, 40) } : {}),
    summary: normalizeOneLine(rawSummary, MAX_SUMMARY_CHARS),
    ...(inspectTool ? { inspectTool } : {}),
  }
}

export function formatInterruptPrompt(decision: EvaluatorDecision): string {
  const id = decision.threadId ?? 'unknown'
  const harness = decision.harness ?? 'agent'
  const actor = decision.author ? `${decision.author} via ${harness}` : harness
  const who = decision.orgSlug ? `${actor}, org:${decision.orgSlug}` : actor
  const timestamp = decision.timestamp ?? 'recent'
  const summary = decision.summary ?? ''
  const inspectCall =
    decision.inspectTool === 'get_thread'
      ? `get_thread(thread_id="${id}")`
      : `atuin_threads_read(session_id="${id}")`

  return [
    '[ATUIN INTERRUPT] Relevant prior context found — review and account for this before continuing or finalizing:',
    `- Thread ${id} (${who}, ${timestamp}): ${summary}`,
    `Surface this to the user and adjust your plan/code if it applies (inspect with \`${inspectCall}\` if needed; ignore only if unrelated).`,
  ].join('\n')
}

export function formatToastSummary(decision: EvaluatorDecision): string {
  const summary = decision.summary ?? ''
  const prefix = decision.threadId ? `Thread ${decision.threadId}: ` : ''
  return normalizeOneLine(prefix + summary, MAX_TOAST_CHARS)
}
