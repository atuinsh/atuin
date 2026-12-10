/**
 * Candidate retrieval from `atuin mcp` (both Octavo/Hub and local thread modes).
 *
 * Extracts focused search queries from the session's `RecentContext`, queries
 * personal threads, shared organization threads (when Octavo is active), and
 * shell history (on tool errors), pre-filters seen/self threads, and fetches
 * tail messages for the top matches so the fast judge has concrete verbatim
 * evidence in a single LLM call (and zero LLM calls when nothing matches).
 */

import type { RecentContext } from '../core/context'
import type { CandidateBundle, CandidateHistory, CandidateThread } from '../core/evaluator'
import { isOwnThreadId } from '../core/state'

import type { AtuinMcpClient } from './mcp-client'

const STOPWORDS = new Set([
  'about', 'acknowledge', 'actually', 'add', 'adding', 'after', 'again', 'already',
  'also', 'and', 'another', 'any', 'approach', 'are', 'around', 'bash', 'because', 'before',
  'being', 'between', 'both', 'brand', 'brand-new', 'build', 'building', 'bun', 'but',
  'can', 'cant', 'check', 'checking', 'code', 'command', 'could', 'create', 'creating',
  'current', 'debug', 'debugging', 'design', 'designing', 'did', 'does', 'doing',
  'done', 'dont', 'edit', 'editing', 'error', 'errors', 'existing', 'export', 'exporting', 'failed', 'failing', 'file', 'files', 'find', 'first',
  'fix', 'fixing', 'for', 'found', 'from', 'get', 'give', 'going', 'have', 'help', 'here',
  'how', 'implement', 'implementing', 'initial', 'inspect', 'inspecting', 'instead', 'into', 'investigate',
  'just', 'know', 'let', 'like', 'look', 'looking', 'make', 'making', 'maybe', 'method',
  'more', 'named', 'need', 'new', 'node', 'not', 'now', 'npm', 'one', 'only', 'our', 'out', 'pass', 'passes', 'passing', 'plan',
  'planning', 'please', 'plz', 'pnpm', 'quick', 'ready', 'really', 'recommendation', 'reproduce', 'reproducing', 'rewrite', 'rewriting', 'run', 'running', 'say',
  'scratch', 'script', 'see', 'sentence', 'sentences', 'shell', 'short', 'should', 'some', 'someone', 'something',
  'start', 'starting', 'still', 'struct', 'summarize', 'summarizing', 'sure', 'take', 'tell', 'test', 'testing', 'than',
  'that', 'the', 'their', 'them', 'then', 'there', 'these', 'they', 'thing', 'think',
  'thinking', 'this', 'those', 'through', 'tool', 'tools', 'try', 'trying', 'until',
  'update', 'updating', 'use', 'user', 'users', 'using', 'verify', 'verifying', 'very', 'want', 'was',
  'what', 'when', 'where', 'which', 'while', 'who', 'why', 'will', 'with', 'without',
  'work', 'working', 'would', 'write', 'writing', 'yet', 'you', 'your',
])

export function extractSearchQuery(text: string | null | undefined, maxTerms = 3): string {
  if (!text) return ''
  const rawTokens = text
    .replace(/\b[a-z0-9_-]+\.(?:mjs|cjs|js|ts|tsx|jsx|rs|py|go|ex|exs|md|json|toml|yaml|yml)\b/gi, m =>
      m.replace(/\.[^.]+$/, '').replace(/[-_]+/g, ' '),
    )
    .replace(/[`'"()[\]{}<>,;:!?/\\|]+/g, ' ')
    .split(/\s+/)
    .map(t => t.trim().replace(/^[-–—.]+|[-–—.]+$/g, ''))
    .filter(t => t.length >= 3)

  const seen = new Set<string>()
  const scored: Array<{ token: string; idx: number; score: number }> = []
  for (let idx = 0; idx < rawTokens.length; idx += 1) {
    const raw = rawTokens[idx]
    if (!raw) continue
    const lower = raw.toLowerCase()
    if (STOPWORDS.has(lower)) continue
    if (/^\d+$/.test(lower)) continue
    if (seen.has(lower)) continue
    seen.add(lower)

    let score = Math.min(raw.length, 12)
    // Boost technical identifiers (snake_case, camelCase, kebab-case, error codes)
    if (/[_-]/.test(raw) || /[a-z][A-Z]/.test(raw) || /^[A-Z]+\d+$/.test(raw)) score += 6
    // Boost proper nouns / capitalized terms not at sentence start
    else if (idx > 0 && /^[A-Z][a-z]/.test(raw)) score += 4
    // Mildly prefer nouns over trailing -ing verbs
    if (lower.endsWith('ing') && raw.length > 5) score -= 2
    // Mildly prefer earlier domain terms when scores tie
    score -= idx * 0.15

    scored.push({ token: raw, idx, score })
  }

  return scored
    .sort((a, b) => b.score - a.score || a.idx - b.idx)
    .slice(0, maxTerms)
    .sort((a, b) => a.idx - b.idx)
    .map(s => s.token)
    .join(' ')
}

function extractDomainQuery(text: string | null | undefined, maxTerms = 2): string {
  if (!text) return ''
  const rawTokens = text
    .replace(/[`'"()[\]{}<>,;:!?/\\|]+/g, ' ')
    .split(/\s+/)
    .map(t => t.trim().replace(/^[-–—.]+|[-–—.]+$/g, ''))
    .filter(t => t.length >= 4)

  const seen = new Set<string>()
  const scored: Array<{ token: string; idx: number; score: number }> = []
  for (let idx = 0; idx < rawTokens.length; idx += 1) {
    const raw = rawTokens[idx]
    if (!raw) continue
    const lower = raw.toLowerCase()
    if (STOPWORDS.has(lower)) continue
    if (/^\d+$/.test(lower)) continue
    // Skip local code symbol names (camelCase, UPPER_SNAKE, filenames with dots)
    if (/[a-z][A-Z]/.test(raw) || /^[A-Z0-9_]+$/.test(raw) || raw.includes('.')) continue
    if (seen.has(lower)) continue
    seen.add(lower)

    let score = Math.min(raw.length, 10)
    if (idx > 0 && /^[A-Z][a-z]/.test(raw)) score += 3
    if (lower.endsWith('ing') && raw.length > 5) score -= 2
    score -= idx * 0.1
    scored.push({ token: raw, idx, score })
  }

  return scored
    .sort((a, b) => b.score - a.score || a.idx - b.idx)
    .slice(0, maxTerms)
    .sort((a, b) => a.idx - b.idx)
    .map(s => s.token)
    .join(' ')
}

function buildFallbackQueries(primaryQuery: string, secondaryQueries: string[] = []): string[] {
  const out: string[] = []
  const seen = new Set<string>([primaryQuery.toLowerCase()])
  const push = (q: string) => {
    const t = q.trim()
    if (!t || seen.has(t.toLowerCase())) return
    seen.add(t.toLowerCase())
    out.push(t)
  }

  const words = primaryQuery.split(/\s+/).filter(Boolean)
  if (words.length >= 3) {
    // 1) Top 2 most distinctive terms
    const top2 = words
      .map((w, idx) => ({ w, idx, score: w.length + (/^[A-Z]/.test(w) || /[_-]/.test(w) ? 4 : 0) }))
      .sort((a, b) => b.score - a.score)
      .slice(0, 2)
      .sort((a, b) => a.idx - b.idx)
      .map(x => x.w)
      .join(' ')
    push(top2)
  }

  // 2) Single highly distinctive technical identifier / error code / proper noun
  // Prioritize error codes & snake_case/proper nouns over long local camelCase names
  const anchorPriority = (w: string): number => {
    if (/^(?:E|TS)\d{4}$/.test(w) || /^ERR_[A-Z0-9_]+$/.test(w) || /^SQLITE_[A-Z_]+$/.test(w)) return 5
    if (/^[A-Z][A-Z0-9_]{3,}$/.test(w)) return 4
    if (/^[a-z0-9]+_[a-z0-9_]+$/i.test(w)) return 3
    if (/^[A-Z][a-z]{6,}$/.test(w) && !/^(Postgres|Sqlite|Docker|Python|React)$/i.test(w)) return 3
    if (/^[a-z]+[A-Z][a-zA-Z0-9]{2,}$/.test(w)) return 2
    return 0
  }
  const anchor = words
    .map(w => ({ w, prio: anchorPriority(w) }))
    .filter(x => x.prio > 0)
    .sort((a, b) => b.prio - a.prio || b.w.length - a.w.length)[0]?.w
  if (anchor) push(anchor)

  // 3) Alternate context sources (e.g. plain domain terms when prompt had local camelCase symbols)
  for (const sec of secondaryQueries) {
    if (!sec) continue
    push(sec.split(/\s+/).filter(Boolean).slice(0, 2).join(' '))
  }

  return out.slice(0, 3)
}

function extractFileTerms(editedFiles: readonly string[]): string {
  const names: string[] = []
  const seen = new Set<string>()
  for (const file of editedFiles.slice(0, 3)) {
    const base = file.split(/[\\/]/).pop()?.replace(/\.[^.]+$/, '') ?? ''
    if (base.length >= 3 && !STOPWORDS.has(base.toLowerCase()) && !seen.has(base.toLowerCase())) {
      seen.add(base.toLowerCase())
      names.push(base)
    }
  }
  return names.join(' ')
}

function extractErrorQuery(context: RecentContext): string {
  if (!context.lastError) return ''
  // Prefer Rust/TS/SQLite/custom error codes + 1 distinctive identifier (max 2 words for strict AND search)
  const codeMatch = context.lastError.message.match(
    /\b(?:E\d{4}|TS\d{4}|ERR_[A-Z0-9_]+|SQLITE_[A-Z_]+|ENOENT|EACCES|ECONNREFUSED)\b/,
  )
  const msgTerms = extractSearchQuery(context.lastError.message, codeMatch ? 2 : 3)
  if (codeMatch) {
    const rest = msgTerms
      .split(/\s+/)
      .filter(w => w.toLowerCase() !== codeMatch[0].toLowerCase())
      .slice(0, 1)
    return [codeMatch[0], ...rest].join(' ').trim()
  }
  if (msgTerms) return msgTerms
  return extractSearchQuery(context.lastError.target, 3)
}

interface ScoredCandidate {
  thread: CandidateThread
  rank: number
  messageCount: number
  hasTitleMatch: boolean
}

function parseOctavoHits(rawText: string, orgSlug?: string): ScoredCandidate[] {
  const firstLine = rawText.trim().split('\n')[0] ?? ''
  let parsed: unknown = null
  for (const candidate of [firstLine, rawText.trim()]) {
    try {
      parsed = JSON.parse(candidate)
      break
    } catch {
      const start = candidate.indexOf('{')
      const end = candidate.lastIndexOf('}')
      if (start !== -1 && end > start) {
        try {
          parsed = JSON.parse(candidate.slice(start, end + 1))
          break
        } catch {
          // continue
        }
      }
    }
  }

  if (!parsed || typeof parsed !== 'object' || !Array.isArray((parsed as Record<string, unknown>).hits)) {
    return []
  }

  const hits = (parsed as { hits: Array<Record<string, unknown>> }).hits
  const out: ScoredCandidate[] = []
  for (let idx = 0; idx < hits.length; idx += 1) {
    const hit = hits[idx]
    if (!hit) continue
    const threadId = typeof hit.thread_id === 'string' ? hit.thread_id.trim() : ''
    if (!threadId) continue
    const harness = typeof hit.harness === 'string' ? hit.harness : 'agent'
    const timestamp =
      typeof hit.last_active_at === 'string'
        ? hit.last_active_at
        : typeof hit.started_at === 'string'
          ? hit.started_at
          : 'recent'
    const title = typeof hit.title === 'string' ? hit.title : undefined
    const author = typeof hit.author === 'string' ? hit.author : undefined
    const cwd = typeof hit.cwd === 'string' ? hit.cwd : undefined
    const messageCount = typeof hit.message_count === 'number' ? hit.message_count : 5
    const hasTitleMatch = typeof hit.title_match === 'string' && hit.title_match.length > 0
    const snippet =
      typeof hit.snippet === 'string'
        ? hit.snippet
        : typeof hit.preview === 'string'
          ? hit.preview
          : title ?? ''
    out.push({
      rank: idx,
      messageCount,
      hasTitleMatch,
      thread: {
        threadId,
        harness,
        timestamp,
        ...(title ? { title } : {}),
        ...(author ? { author } : {}),
        ...(orgSlug ? { orgSlug } : {}),
        ...(cwd ? { cwd } : {}),
        snippet: snippet.slice(0, 450),
        inspectTool: 'get_thread',
      },
    })
  }
  return out
}

function parseLocalSearchText(rawText: string): CandidateThread[] {
  // Local `atuin_threads_search` renders human-readable blocks containing thread IDs,
  // harness, timestamps, titles, and snippets. Parse each entry conservatively.
  const blocks = rawText.split(/\n(?=(?:##\s*)?#?\d+[.)]?\s|\S+\s+\([a-z0-9_-]+,\s)/i)
  const out: CandidateThread[] = []
  for (const block of blocks) {
    const trimmed = block.trim()
    if (!trimmed) continue
    const idMatch = trimmed.match(/\b([0-9a-f]{8}(?:-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})?)\b/i)
    if (!idMatch?.[1]) continue
    const harnessMatch = trimmed.match(/\b(claude-code|codex|opencode|antigravity|pi|cursor|grok)\b/i)
    const tsMatch = trimmed.match(/\b(\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2})?Z?)?)\b/)
    out.push({
      threadId: idMatch[1],
      harness: harnessMatch?.[1]?.toLowerCase() ?? 'agent',
      timestamp: tsMatch?.[1] ?? 'recent',
      snippet: trimmed.slice(0, 450),
      inspectTool: 'atuin_threads_read',
    })
  }
  return out
}

function parseHistoryText(rawText: string): CandidateHistory[] {
  const sections = rawText.split(/\n(?=##\s*#\d+\.)/)
  const out: CandidateHistory[] = []
  for (const section of sections) {
    const trimmed = section.trim()
    if (!trimmed) continue
    const idMatch = trimmed.match(/History ID:\s*([0-9a-f-]+)/i)
    const cmdMatch = trimmed.match(/`([^`]+)`/)
    if (!cmdMatch?.[1]) continue
    const exitMatch = trimmed.match(/exit(?:\s+code)?:\s*(-?\d+)/i)
    out.push({
      ...(idMatch?.[1] ? { historyId: idMatch[1] } : {}),
      command: cmdMatch[1].slice(0, 240),
      ...(exitMatch?.[1] ? { exitCode: Number(exitMatch[1]) } : {}),
    })
    if (out.length >= 5) break
  }
  return out
}

function formatOctavoTail(rawText: string): string {
  const trimmed = rawText.trim()
  if (!trimmed) return ''
  try {
    const firstLine = trimmed.split('\n')[0] ?? trimmed
    const parsed = JSON.parse(firstLine) as {
      git_branch?: string
      last_reply?: string
      messages?: Array<{ role?: string; text?: string; content?: string }>
      children?: Array<{ preview?: string }>
    }
    const parts: string[] = []
    if (parsed.git_branch && parsed.git_branch !== 'HEAD' && parsed.git_branch !== 'main') {
      parts.push(`branch: ${parsed.git_branch}`)
    }
    if (Array.isArray(parsed.messages) && parsed.messages.length > 0) {
      const meaningful = parsed.messages.filter(m => {
        const body = (m.text ?? m.content ?? '').trim()
        return body.length > 0 && !/^\[tool_call [^\]]+\]$/.test(body)
      })
      const chosen = (meaningful.length > 0 ? meaningful : parsed.messages).slice(-5)
      for (const m of chosen) {
        parts.push(`[${m.role ?? 'msg'}] ${(m.text ?? m.content ?? '').replace(/\s+/g, ' ').slice(0, 360)}`)
      }
    } else if (typeof parsed.last_reply === 'string' && parsed.last_reply.trim()) {
      parts.push(`[assistant] ${parsed.last_reply.replace(/\s+/g, ' ').slice(0, 500)}`)
    }
    if (Array.isArray(parsed.children) && parsed.children.length > 0) {
      const childHints = parsed.children
        .slice(0, 2)
        .map(c => (c.preview ?? '').replace(/\s+/g, ' ').slice(0, 180))
        .filter(Boolean)
      if (childHints.length > 0) {
        parts.push(`subagents: ${childHints.join(' | ')}`)
      }
    }
    if (parts.length > 0) {
      return parts.join('\n').slice(0, 1800)
    }
  } catch {
    // Fall back to plain text slice
  }
  return trimmed.slice(0, 1600)
}

export interface RetrieveOptions {
  client: AtuinMcpClient
  context: RecentContext
  sessionId: string | null
  seenThreadIds: ReadonlySet<string>
}

export async function retrieveCandidates(
  options: RetrieveOptions,
): Promise<{ bundle: CandidateBundle; usedOctavoTools: boolean }> {
  const { client, context, sessionId, seenThreadIds } = options
  await client.ensureConnected()

  // Octavo `search_threads` requires EVERY query word to appear in one message/title,
  // so 3 focused keywords give much higher recall than long sentences.
  const promptQuery = extractSearchQuery(context.lastPrompt, 3)
  const errorQuery = extractErrorQuery(context)
  const fileQuery = extractFileTerms(context.editedFiles)

  const primaryQuery = errorQuery || promptQuery || fileQuery
  const queries = [primaryQuery].filter(Boolean)
  if (!primaryQuery) {
    return {
      bundle: { queries: [], threads: [], history: [] },
      usedOctavoTools: client.mode === 'octavo',
    }
  }

  const usedOctavoTools = client.mode === 'octavo'
  const scoredThreads: ScoredCandidate[] = []
  const history: CandidateHistory[] = []

  const runOctavoSearch = async (query: string) => {
    const tasks: Array<Promise<void>> = [
      client
        .callTool('search_threads', { query, limit: 6 })
        .then(res => {
          if (!res.isError) scoredThreads.push(...parseOctavoHits(res.text))
        })
        .catch(() => {}),
    ]
    for (const orgSlug of client.orgSlugs.slice(0, 2)) {
      tasks.push(
        client
          .callTool('search_threads', { query, org_slug: orgSlug, limit: 6 })
          .then(res => {
            if (!res.isError) scoredThreads.push(...parseOctavoHits(res.text, orgSlug))
          })
          .catch(() => {}),
      )
    }
    await Promise.all(tasks)
  }

  if (usedOctavoTools) {
    const historyQuery = errorQuery || extractSearchQuery(context.lastPrompt, 3)
    const tasks: Array<Promise<void>> = [runOctavoSearch(primaryQuery)]
    if (historyQuery && client.hasTool('atuin_history')) {
      tasks.push(
        client
          .callTool('atuin_history', { query: historyQuery, limit: 5 })
          .then(res => {
            if (!res.isError) history.push(...parseHistoryText(res.text))
          })
          .catch(() => {}),
      )
    }
    await Promise.all(tasks)

    // If the primary query was too narrow, broaden with up to 3 focused fallbacks
    // (top-2 terms, rare technical anchor, plain domain nouns, or prompt fallback)
    const substantiveHits = () =>
      scoredThreads.filter(
        s => !isOwnThreadId(s.thread.threadId, sessionId) && !seenThreadIds.has(s.thread.threadId) && s.messageCount >= 4,
      )
    if (substantiveHits().length < 1) {
      const domainQuery = extractDomainQuery(context.lastPrompt, 2)
      const secondaries = [domainQuery, errorQuery ? promptQuery : fileQuery].filter(Boolean)
      for (const fallback of buildFallbackQueries(primaryQuery, secondaries)) {
        queries.push(fallback)
        await runOctavoSearch(fallback)
        if (substantiveHits().length >= 1) break
      }
    }
  } else if (client.hasTool('atuin_threads_search')) {
    const tasks: Array<Promise<void>> = []
    tasks.push(
      client
        .callTool('atuin_threads_search', { query: primaryQuery, limit: 6 })
        .then(res => {
          if (!res.isError) {
            scoredThreads.push(
              ...parseLocalSearchText(res.text).map((thread, idx) => ({
                thread,
                rank: idx,
                messageCount: 5,
                hasTitleMatch: false,
              })),
            )
          }
        })
        .catch(() => {}),
    )
    const historyQuery = errorQuery || extractSearchQuery(context.lastPrompt, 3)
    if (historyQuery && client.hasTool('atuin_history')) {
      tasks.push(
        client
          .callTool('atuin_history', { query: historyQuery, limit: 5 })
          .then(res => {
            if (!res.isError) history.push(...parseHistoryText(res.text))
          })
          .catch(() => {}),
      )
    }
    await Promise.all(tasks)
  }

  // Deduplicate, exclude active session and already-seen threads, preserving relevance
  // while preferring substantive threads (message_count >= 4) and title matches.
  const byId = new Map<string, ScoredCandidate>()
  for (const item of scoredThreads) {
    if (isOwnThreadId(item.thread.threadId, sessionId)) continue
    if (seenThreadIds.has(item.thread.threadId)) continue
    const existing = byId.get(item.thread.threadId)
    if (!existing) {
      byId.set(item.thread.threadId, item)
    } else {
      const merged: ScoredCandidate = {
        thread: !existing.thread.orgSlug && item.thread.orgSlug ? item.thread : existing.thread,
        rank: Math.min(existing.rank, item.rank),
        messageCount: Math.max(existing.messageCount, item.messageCount),
        hasTitleMatch: existing.hasTitleMatch || item.hasTitleMatch,
      }
      byId.set(item.thread.threadId, merged)
    }
  }

  const scoreCandidate = (c: ScoredCandidate): number => {
    let score = 100 - c.rank * 12
    if (c.hasTitleMatch) score += 25
    if (c.messageCount >= 4) score += 20
    else if (c.messageCount <= 2) score -= 25
    if (c.thread.orgSlug) score += 5
    return score
  }

  const threads = Array.from(byId.values())
    .sort((a, b) => scoreCandidate(b) - scoreCandidate(a) || b.thread.timestamp.localeCompare(a.thread.timestamp))
    .slice(0, 5)
    .map(c => c.thread)

  // Fetch recent tail messages for the top 2 threads so the judge sees the actual
  // resolution/design conclusion rather than just the opening preview!
  await Promise.all(
    threads.slice(0, 2).map(async thread => {
      try {
        if (thread.inspectTool === 'get_thread' && client.hasTool('get_thread')) {
          // Note: Octavo `get_thread` takes `thread_id` for both personal and org threads
          // (and rejects unknown fields like `org_slug`).
          const res = await client.callTool('get_thread', {
            thread_id: thread.threadId,
            from_end: true,
            message_limit: 6,
            detail: 'conversation',
          })
          if (!res.isError && res.text) {
            thread.tailExcerpt = formatOctavoTail(res.text)
          }
        } else if (thread.inspectTool === 'atuin_threads_read' && client.hasTool('atuin_threads_read')) {
          const res = await client.callTool('atuin_threads_read', {
            session_id: thread.threadId,
            start: -6,
            limit: 6,
          })
          if (!res.isError && res.text) {
            thread.tailExcerpt = res.text.slice(0, 1600)
          }
        }
      } catch {
        // Tail fetch is best-effort
      }
    }),
  )

  return {
    bundle: { queries, threads, history },
    usedOctavoTools,
  }
}
