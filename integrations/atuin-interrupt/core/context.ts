/**
 * Rolling in-memory context collector for the active Claude Code session.
 *
 * Pure data helpers (no `$` API calls) so hooks can update context synchronously
 * without ever blocking `next(e)`.
 */

export const MAX_EDITED_FILES = 10
const MAX_PROMPT_CHARS = 800
const MAX_ANSWER_CHARS = 600
const MAX_ERROR_CHARS = 800
const MAX_TARGET_CHARS = 240

const FILE_EDIT_TOOLS = new Set(['Edit', 'Write', 'MultiEdit', 'NotebookEdit'])

export interface RecentError {
  tool: string
  target?: string
  message: string
  at: number
}

export interface RecentContext {
  cwd: string
  lastPrompt: string | null
  lastAnswer: string | null
  editedFiles: string[]
  lastError: RecentError | null
  revision: number
  lastActivityAt: number
}

export function createRecentContext(cwd = '', now = 0): RecentContext {
  return {
    cwd,
    lastPrompt: null,
    lastAnswer: null,
    editedFiles: [],
    lastError: null,
    revision: 0,
    lastActivityAt: now,
  }
}

export function truncateText(text: string, maxChars: number): string {
  const cleaned = text.trim()
  if (cleaned.length <= maxChars) return cleaned
  return cleaned.slice(0, Math.max(0, maxChars - 1)).trimEnd() + '…'
}

export function recordPrompt(ctx: RecentContext, text: string, now: number): void {
  const trimmed = text.trim()
  if (!trimmed) return
  ctx.lastPrompt = truncateText(trimmed, MAX_PROMPT_CHARS)
  ctx.revision += 1
  ctx.lastActivityAt = now
}

export function recordAnswer(ctx: RecentContext, answer: string, now: number): void {
  const trimmed = answer.trim()
  if (!trimmed) return
  ctx.lastAnswer = truncateText(trimmed, MAX_ANSWER_CHARS)
  ctx.revision += 1
  ctx.lastActivityAt = now
}

export function recordEditedFile(ctx: RecentContext, filePath: string, now: number): void {
  const trimmed = filePath.trim()
  if (!trimmed) return
  const withoutExisting = ctx.editedFiles.filter(existing => existing !== trimmed)
  withoutExisting.unshift(trimmed)
  ctx.editedFiles = withoutExisting.slice(0, MAX_EDITED_FILES)
  ctx.revision += 1
  ctx.lastActivityAt = now
}

export function recordToolError(
  ctx: RecentContext,
  tool: string,
  target: string | undefined,
  message: string,
  now: number,
): void {
  const trimmed = message.trim()
  if (!trimmed) return
  ctx.lastError = {
    tool,
    ...(target ? { target: truncateText(target, MAX_TARGET_CHARS) } : {}),
    message: truncateText(trimmed, MAX_ERROR_CHARS),
    at: now,
  }
  ctx.revision += 1
  ctx.lastActivityAt = now
}

export function extractEditedPath(tool: string, event: Record<string, unknown>): string | null {
  if (!FILE_EDIT_TOOLS.has(tool)) return null
  for (const key of ['file_path', 'notebook_path', 'path']) {
    const value = event[key]
    if (typeof value === 'string' && value.trim().length > 0) {
      return value.trim()
    }
  }
  return null
}

export function extractToolTarget(tool: string, event: Record<string, unknown>): string | undefined {
  if (tool === 'Bash' && typeof event.command === 'string') {
    return event.command
  }
  for (const key of ['file_path', 'notebook_path', 'path', 'pattern', 'query', 'url']) {
    const value = event[key]
    if (typeof value === 'string' && value.trim().length > 0) {
      return value.trim()
    }
  }
  return undefined
}

export function extractErrorMessage(result: {
  deny?: string
  isError?: boolean
  text?: string
  result?: unknown
}): string | null {
  if (typeof result.deny === 'string' && result.deny.trim().length > 0) {
    return result.deny.trim()
  }
  if (!result.isError) return null
  if (typeof result.text === 'string' && result.text.trim().length > 0) {
    return result.text.trim()
  }
  if (typeof result.result === 'string' && result.result.trim().length > 0) {
    return result.result.trim()
  }
  if (result.result !== undefined && result.result !== null) {
    try {
      const serialized = JSON.stringify(result.result)
      if (serialized && serialized !== '{}') return serialized
    } catch {
      // Ignore unserializable tool outputs
    }
  }
  return 'Tool call returned an error.'
}

export function hasSignal(ctx: RecentContext): boolean {
  return ctx.lastPrompt !== null || ctx.editedFiles.length > 0 || ctx.lastError !== null
}
