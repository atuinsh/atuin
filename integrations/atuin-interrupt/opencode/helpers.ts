/**
 * Pure, dependency-free helpers for the OpenCode v2 plugin so they can be unit
 * tested outside the OpenCode runtime.
 */

const FILE_EDIT_TOOLS = new Set(['edit', 'write', 'patch', 'apply_patch', 'multiedit'])

export interface ModelEntry {
  providerID: string
  modelID: string
}

export function asRecord(value: unknown): Record<string, unknown> {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {}
}

export function extractSessionId(data: unknown): string | null {
  const rec = asRecord(data)
  if (typeof rec.sessionID === 'string' && rec.sessionID) return rec.sessionID
  if (typeof rec.id === 'string' && rec.id) return rec.id
  const info = asRecord(rec.info)
  if (typeof info.id === 'string' && info.id) return info.id
  return null
}

export function extractFilePath(tool: string, input: unknown): string | null {
  if (!FILE_EDIT_TOOLS.has(tool.toLowerCase())) return null
  const rec = asRecord(input)
  for (const key of ['filePath', 'file_path', 'path', 'target']) {
    const val = rec[key]
    if (typeof val === 'string' && val.trim().length > 0) return val.trim()
  }
  return null
}

export function extractShellFailure(tool: string, result: unknown): { target?: string; error: string } | null {
  const lower = tool.toLowerCase()
  if (lower !== 'shell' && lower !== 'bash') return null
  const rec = asRecord(result)
  const meta = asRecord(rec.metadata)
  const exit =
    typeof meta.exit === 'number' ? meta.exit : typeof meta.exitCode === 'number' ? meta.exitCode : 0
  if (exit === 0) return null
  const output = asRecord(rec.output)
  const contentText = Array.isArray(rec.content)
    ? rec.content
        .map(c => (asRecord(c).type === 'text' ? String(asRecord(c).text ?? '') : ''))
        .join('\n')
    : ''
  const msg =
    typeof output.output === 'string' && output.output.trim()
      ? output.output.trim()
      : contentText.trim() || `Command exited with status ${exit}`
  return { error: msg }
}

export function pickFastModel(
  models: readonly ModelEntry[],
  preferred?: string,
  fallback?: { providerID: string; modelID: string },
): { providerID: string; id: string } | null {
  if (preferred) {
    const slash = preferred.indexOf('/')
    if (slash !== -1) {
      const p = preferred.slice(0, slash)
      const m = preferred.slice(slash + 1)
      const exact = models.find(item => item.providerID === p && item.modelID === m)
      if (exact) return { providerID: exact.providerID, id: exact.modelID }
      return { providerID: p, id: m }
    }
    const byId = models.find(item => item.modelID.toLowerCase().includes(preferred.toLowerCase()))
    if (byId) return { providerID: byId.providerID, id: byId.modelID }
  }

  const patterns = [
    /claude-haiku/i,
    /haiku/i,
    /gemini.*flash/i,
    /flash/i,
    /gpt-.*mini/i,
    /mini/i,
  ]
  for (const pat of patterns) {
    const hit = models.find(item => pat.test(item.modelID))
    if (hit) return { providerID: hit.providerID, id: hit.modelID }
  }

  if (fallback && fallback.providerID && fallback.modelID) {
    return { providerID: fallback.providerID, id: fallback.modelID }
  }
  const first = models[0]
  return first ? { providerID: first.providerID, id: first.modelID } : null
}
