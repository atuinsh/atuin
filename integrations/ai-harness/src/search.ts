import * as v from 'valibot'

import { LocalThread } from './local-thread'
import type { Shared } from './octavo'
import { Outcome } from './outcome'
import { TeamThread } from './team-thread'

/** The most threads that a search lists, one for each digit key. */
export const FOUND_ROWS = 9

/** The rows that the team keeps when the user's own threads would fill all of them. */
const TEAM_ROWS = 4

/** The most words that Octavo searches for. Both sources get the same words, so atuin is held to it too. */
const MOST_TERMS = 16

/**
 * The most characters of matching text that a row shows after its indent. It fits a pane that is 66
 * columns wide, which is how wide Claude Code docks a pane at a 150-column terminal.
 */
const LINE_CHARS = 58

/** How much text before the first match a matching line keeps, so that the match reads in context. */
const LEAD_CHARS = 16

/**
 * How far apart the starts of two threads of one owner with the same opening can be for them to
 * count as copies of one conversation. Across an organization's threads, real copies started up to
 * 7 s after their original, and different conversations with the same prompt at least 110 s apart.
 */
const COPY_WINDOW_MS = 60_000

// A term needs a letter or a digit, because atuin drops a term of punctuation alone.
const WORDY = /[\p{L}\p{N}]/u

// A term is a word, or a run in straight or curly double quotes. A quote that isn't closed runs to
// the end of the text, as it does in Octavo.
const TERM = /["“]([^"”]*)["”]?|(\S+)/gu

/** The words of a typed search. Each word is a term, and a quoted run of words is one term, a phrase. */
export class SearchTerms {
  readonly terms: readonly string[]

  private constructor(terms: readonly string[]) {
    this.terms = terms
  }

  static of(typed: string): SearchTerms {
    const terms = [...typed.matchAll(TERM)].map(([, quoted, word]) => (quoted ?? word ?? '').trim())
    return new SearchTerms(terms.filter(term => WORDY.test(term)).slice(0, MOST_TERMS))
  }

  /** Whether there is nothing to search for. atuin lists recent threads for an empty search, and Octavo fails it. */
  get isEmpty(): boolean {
    return this.terms.length === 0
  }

  /** The terms as one query for Octavo, with each phrase in quotes. */
  query(): string {
    return this.terms.map(term => (/\s/u.test(term) ? `"${term}"` : term)).join(' ')
  }
}

/** `text` on one line, starting a little before `at`, its first match, and LINE_CHARS long at most. */
function matchLine(text: string, at: number): string {
  const line = text.replace(/\s+/gu, ' ')
  // Where the match is once the whitespace before it is collapsed too.
  const match = text.slice(0, at).replace(/\s+/gu, ' ').length
  const from = Math.max(0, Math.min(match - LEAD_CHARS, line.length - LINE_CHARS))
  const shown = line.slice(from, from + LINE_CHARS).trim()
  return `${from > 0 ? '…' : ''}${shown}${from + LINE_CHARS < line.length ? '…' : ''}`
}

/** The index in `text` of the UTF-8 byte `offset`. atuin gives where a match starts as a byte offset. */
function indexOfByte(text: string, offset: number): number {
  let bytes = 0
  let index = 0
  for (const char of text) {
    if (bytes >= offset) break
    const point = char.codePointAt(0) ?? 0
    bytes += point < 0x80 ? 1 : point < 0x800 ? 2 : point < 0x10000 ? 3 : 4
    index += char.length
  }
  return index
}

/**
 * An Octavo snippet for `terms` as a matching line. Octavo marks matches with `**`, which the line
 * leaves out. The line starts at the first marked word that one of `terms` names, because a snippet
 * can hold bold Markdown of its own. A snippet with no mark shows no match, so there is no line.
 */
export const snippetLine = (snippet: string, terms: SearchTerms): string => {
  const marked = [...snippet.matchAll(/\*\*(.+?)\*\*/gu)]
  if (marked.length === 0) return ''
  const words = terms.terms.map(term => term.toLowerCase())
  const named = marked.find(([, word]) => words.some(term => term.includes((word ?? '').toLowerCase())))
  const at = (named ?? marked[0])?.index ?? 0
  // The marks before `at` are left out of the line too.
  const before = snippet.slice(0, at).replaceAll('**', '').length
  return matchLine(snippet.replaceAll('**', ''), before)
}

const LocalFoundSchema = v.object({ thread: LocalThread.schema, line: v.string() })

/** One of the user's conversations that a search found on their machines, with its text that matched. */
export type LocalFound = v.InferOutput<typeof LocalFoundSchema>

const TeamFoundSchema = v.object({ org: v.string(), thread: TeamThread.schema, line: v.string() })

/** A thread shared with one of the user's organizations that a search found, with its text that matched. */
export type TeamFound = v.InferOutput<typeof TeamFoundSchema>

// Where a captured thread came from. A subagent and a copy of a conversation in another agent name
// their parent, and every thread of a conversation after the first names the first.
const LineageSchema = v.object({
  parent: v.nullish(v.unknown()),
  parent_kind: v.nullish(v.string()),
  parent_atuin_id: v.nullish(v.string()),
  root_atuin_id: v.nullish(v.string()),
})

type Lineage = v.InferOutput<typeof LineageSchema>

/** The first thread of the conversation that a thread belongs to, which its copies and subagents share. */
const conversationOf = (atuinId: string, { root_atuin_id: root }: Lineage): string => root ?? atuinId

// atuin counts a thread that names a parent with no kind as a subagent's.
const isSubagent = ({ parent, parent_kind: kind }: Lineage): boolean =>
  kind === 'subagent' || (parent !== undefined && parent !== null && (kind === undefined || kind === null))

/** A thread as its agent and the instant it started. Octavo and the local capture agree on both. */
const startKey = ({ harness, started_at }: { harness: string | null; started_at: string | null }): string =>
  `${harness ?? ''}@${started_at === null ? '' : Date.parse(started_at)}`

interface Captured {
  thread: LocalThread
  conversation: string
}

/**
 * The user's threads, as `atuin threads list --exclude-subagents --style ndjson` prints them, one on
 * each line. They tell which conversation is the session's own, and which thread a subagent's match
 * belongs to. A line that doesn't parse is left out, such as the last line of a list that was cut short.
 */
export class CapturedThreads {
  readonly #byId: ReadonlyMap<string, Captured>

  private constructor(byId: ReadonlyMap<string, Captured>) {
    this.#byId = byId
  }

  static readonly NONE: CapturedThreads = new CapturedThreads(new Map())

  static parse(printed: string): CapturedThreads {
    const captured = printed.split('\n').flatMap((line): Captured[] => {
      const json = v.safeParse(v.pipe(v.string(), v.parseJson()), line)
      if (!json.success) return []
      const thread = v.safeParse(LocalThread.schema, json.output)
      const lineage = v.safeParse(LineageSchema, json.output)
      if (!thread.success || !lineage.success) return []
      return [{ thread: thread.output, conversation: conversationOf(thread.output.atuin_id, lineage.output) }]
    })
    return new CapturedThreads(new Map(captured.map(one => [one.thread.atuin_id, one])))
  }

  /** The thread whose atuin id is `id`. */
  thread(id: string): LocalThread | undefined {
    return this.#byId.get(id)?.thread
  }

  /** The thread of the agent and start `start`, as startKey gives them, with its conversation. */
  atStart(start: string): Captured | undefined {
    return [...this.#byId.values()].find(one => startKey(one.thread) === start)
  }

  /** The conversation that the session `sessionId` belongs to, named by its first thread's id. */
  conversationOf(sessionId: string): string | undefined {
    return [...this.#byId.values()].find(one => one.thread.session_id === sessionId)?.conversation
  }

  /** The agent and the start of every thread of `conversations`, which is how Octavo knows each copy. */
  startsOf(conversations: ReadonlySet<string>): Set<string> {
    const threads = [...this.#byId.values()].filter(one => conversations.has(one.conversation))
    return new Set(threads.map(one => startKey(one.thread)))
  }
}

// A match of `atuin threads search --style json`. Each match is read on its own, so that one bad
// match leaves the others.
const LocalMatchSchema = v.object({
  session: v.unknown(),
  preview: v.object({ text: v.string(), matches: v.optional(v.array(v.tuple([v.number(), v.number()]))) }),
})

interface LocalMatch {
  thread: LocalThread
  conversation: string
  // For a subagent's match, the thread that the subagent ran in.
  ranIn: string | undefined
  isSubagent: boolean
  line: string
}

/**
 * The user's threads that `atuin threads search --style json` found, best first. atuin lists each
 * subagent, and each agent's copy of a conversation, as a thread of its own. A match in any of them
 * counts for its conversation.
 */
export class LocalMatches {
  readonly #matches: readonly LocalMatch[]

  private constructor(matches: readonly LocalMatch[]) {
    this.#matches = matches
  }

  static readonly NONE: LocalMatches = new LocalMatches([])

  static parse(printed: readonly unknown[]): LocalMatches {
    return new LocalMatches(
      printed.flatMap((one): LocalMatch[] => {
        const match = v.safeParse(LocalMatchSchema, one)
        if (!match.success) return []
        const thread = v.safeParse(LocalThread.schema, match.output.session)
        const lineage = v.safeParse(LineageSchema, match.output.session)
        if (!thread.success || !lineage.success) return []
        const { text, matches } = match.output.preview
        // A thread that matched only in its title has no text that matched.
        const first = matches?.[0]?.[0]
        return [
          {
            thread: thread.output,
            conversation: conversationOf(thread.output.atuin_id, lineage.output),
            ranIn: lineage.output.parent_atuin_id ?? undefined,
            isSubagent: isSubagent(lineage.output),
            line: first === undefined ? '' : matchLine(text, indexOfByte(text, first)),
          },
        ]
      }),
    )
  }

  /** The conversations that matched, named by their first threads' ids. */
  conversations(): Set<string> {
    return new Set(this.#matches.map(match => match.conversation))
  }

  /** The conversation of the session `sessionId`, when one of its threads matched. */
  conversationOf(sessionId: string): string | undefined {
    return this.#matches.find(match => match.thread.session_id === sessionId)?.conversation
  }

  /**
   * Each conversation once, best first, leaving out the session's own conversation `own`. A
   * conversation shows at its best-matching thread, with the title of its first thread, which
   * `captured` names. When only its subagents matched, it shows at the thread the best of them ran
   * in, which can be a later copy of the conversation. A subagent of a subagent ran in a thread that
   * `captured` doesn't list, so its conversation shows at its first thread.
   */
  found({ own, captured }: { own: string | undefined; captured: CapturedThreads }): LocalFound[] {
    const seen = new Set<string>(own === undefined ? [] : [own])
    const found: LocalFound[] = []
    for (const { conversation, ranIn, line } of this.#matches) {
      if (seen.has(conversation)) continue
      seen.add(conversation)
      const top = this.#topOf(conversation)
      const first = captured.thread(conversation)
      const thread = top?.thread ?? (ranIn === undefined ? undefined : captured.thread(ranIn)) ?? first
      if (thread === undefined || thread.message_count === 0) continue
      found.push({ thread: { ...thread, title: first?.title ?? thread.title }, line: top?.line ?? line })
    }
    return found
  }

  // The best-matching thread of `conversation` that isn't a subagent's.
  #topOf(conversation: string): LocalMatch | undefined {
    return this.#matches.find(match => match.conversation === conversation && !match.isSubagent)
  }
}

/**
 * The organizations' threads that a search found, with each organization's best first. Octavo
 * already counts a subagent's match for its conversation, but it lists each agent's copy of a
 * conversation as a thread of its own.
 */
export class TeamMatches {
  readonly #found: readonly TeamFound[]

  private constructor(found: readonly TeamFound[]) {
    this.#found = found
  }

  static of(found: readonly TeamFound[]): TeamMatches {
    return new TeamMatches(found)
  }

  /**
   * The user's (`username`) threads that Octavo found and `known` doesn't name, as the threads that
   * `captured` lists on the user's machines. Each conversation shows once, best first. Octavo also
   * searches tool output, which the local search doesn't, so it finds some of the user's threads that
   * the local search misses.
   */
  mine({
    username,
    captured,
    known,
  }: {
    username: string | null
    captured: CapturedThreads
    known: ReadonlySet<string>
  }): { found: LocalFound[]; conversations: Set<string> } {
    const conversations = new Set<string>()
    const found: LocalFound[] = []
    for (const { thread, line } of this.#found) {
      if (username === null || thread.owner !== username || known.has(startKey(thread))) continue
      const local = captured.atStart(startKey(thread))
      if (local === undefined || conversations.has(local.conversation)) continue
      conversations.add(local.conversation)
      const title = captured.thread(local.conversation)?.title ?? local.thread.title
      found.push({ thread: { ...local.thread, title }, line })
    }
    return { found, conversations }
  }

  /**
   * Each thread once, and each conversation once at its best-matching copy. The user's (`username`)
   * threads whose agent and start are in `known` are left out, because "Yours" lists them or they
   * belong to the session's own conversation.
   */
  found({ username, known }: { username: string | null; known: ReadonlySet<string> }): TeamFound[] {
    const kept: TeamFound[] = []
    for (const one of this.#found) {
      const { thread } = one
      const isKnown = username !== null && thread.owner === username && known.has(startKey(thread))
      if (isKnown || kept.some(other => isCopy(other.thread, thread))) continue
      kept.push(one)
    }
    return kept
  }
}

/**
 * The shortest opening that tells a carried-over copy by its start. A shorter one, such as `/clear`,
 * starts too many prompts.
 */
const MIN_OPENING_CHARS = 20

/** Whether `a` and `b` are one place, or one is inside the other, as a copy's place can be. */
const isNested = (a: string, b: string): boolean => a === b || a.startsWith(`${b}/`) || b.startsWith(`${a}/`)

/**
 * Whether `a` and `b`, two threads' openings, are the same text. Octavo cuts a long preview short
 * with an ellipsis, and a copy's carry-over note leaves less room for the rest, so the shorter of
 * two cut openings only has to start the longer.
 */
function isSameOpening(a: string, b: string): boolean {
  if (a === '' || b === '') return false
  if (a === b) return true
  const [short, long] = a.length <= b.length ? [a, b] : [b, a]
  return short.endsWith('…') && long.startsWith(short.slice(0, -1))
}

/**
 * Whether `copy`, a thread that atuin carried over from another, carries on `other`. A carried-over
 * copy opens with every prompt of the conversation, so its opening starts with the other's. Both can
 * be cut short, so the shorter of the two, without the cut's ellipsis, has to start the longer.
 */
function carriesOn(copy: TeamThread, other: TeamThread): boolean {
  if (!copy.isCarriedOver) return false
  const [short = '', long = ''] = [copy.opening, other.opening]
    .map(opening => opening.replace(/…$/u, ''))
    .sort((x, y) => x.length - y.length)
  return short.length >= MIN_OPENING_CHARS && long.startsWith(short)
}

/**
 * Whether `a` and `b` are one thread, or copies of one conversation by one owner. Octavo names no
 * conversation, so a copy is told by what it opens with. A copy that atuin carried over to another
 * agent carries a note, and opens with the conversation's prompts wherever it was carried to. Other
 * copies start in one place, or one inside the other, at the same instant, or with the same opening
 * within COPY_WINDOW_MS.
 */
function isCopy(a: TeamThread, b: TeamThread): boolean {
  if (a.thread_id === b.thread_id) return true
  if (a.owner !== b.owner || a.started_at === null || b.started_at === null) return false
  if (carriesOn(a, b) || carriesOn(b, a)) return true
  if (!isNested(a.cwd, b.cwd)) return false
  const apart = Math.abs(Date.parse(a.started_at) - Date.parse(b.started_at))
  return apart === 0 || (isSameOpening(a.opening, b.opening) && apart <= COPY_WINDOW_MS)
}

const FoundSchema = v.object({
  mine: Outcome.schema(v.array(LocalFoundSchema)),
  team: Outcome.schema(v.array(TeamFoundSchema)),
  // The organizations whose search failed while another organization's search answered, and why.
  skipped: v.optional(v.array(v.object({ org: v.string(), reason: v.string() })), []),
  // Who the user is and how many organizations the search looked in, which label the team's rows.
  username: v.optional(v.nullable(v.string()), null),
  orgs: v.optional(v.number(), 0),
})

/** What a search found of the user's own conversations and of their organizations' threads, or why it couldn't. */
export type Found = v.InferOutput<typeof FoundSchema>

export const Found = {
  schema: FoundSchema,

  /** A search that had nothing to search for. */
  NOTHING: { mine: Outcome.ok([]), team: Outcome.ok([]), skipped: [], username: null, orgs: 0 } satisfies Found,

  /**
   * What a search found, from the local search `mine`, the user's threads `captured`, and the
   * organizations' search `shared`, for the session `sessionId`.
   */
  of: ({
    sessionId,
    mine,
    captured,
    shared,
  }: {
    sessionId: string
    mine: Outcome<LocalMatches>
    captured: Outcome<CapturedThreads>
    shared: Outcome<Shared>
  }): Found => {
    const threads = captured.isOk ? captured.value : CapturedThreads.NONE
    const matches = mine.isOk ? mine.value : LocalMatches.NONE
    const own = threads.conversationOf(sessionId) ?? matches.conversationOf(sessionId)
    // The user's threads that the local search matched, or that belong to the session's own
    // conversation, by the agent and start that Octavo knows them by.
    const matched = threads.startsOf(new Set([...matches.conversations(), ...(own === undefined ? [] : [own])]))
    if (!shared.isOk) {
      return { ...Found.NOTHING, mine: mine.isOk ? Outcome.ok(matches.found({ own, captured: threads }).slice(0, FOUND_ROWS)) : mine, team: shared }
    }
    const { username, found, skipped, orgs } = shared.value
    const team = TeamMatches.of(found)
    // The user's threads that only Octavo found go under "Yours", when "Yours" can list them.
    const moved = mine.isOk ? team.mine({ username, captured: threads, known: matched }) : { found: [], conversations: new Set<string>() }
    const known = new Set([...matched, ...threads.startsOf(moved.conversations)])
    return {
      mine: mine.isOk ? Outcome.ok([...matches.found({ own, captured: threads }), ...moved.found].slice(0, FOUND_ROWS)) : mine,
      team: Outcome.ok(team.found({ username, known }).slice(0, FOUND_ROWS)),
      skipped,
      username,
      orgs,
    }
  },

  /**
   * How many rows of each list fit the FOUND_ROWS keys. The team keeps up to TEAM_ROWS of them when
   * the user's own threads would fill the rest.
   */
  rows: ({ mine, team }: { mine: number; team: number }): { mine: number; team: number } => {
    const teamRows = Math.min(team, Math.max(TEAM_ROWS, FOUND_ROWS - mine))
    return { mine: Math.min(mine, FOUND_ROWS - teamRows), team: teamRows }
  },
}
