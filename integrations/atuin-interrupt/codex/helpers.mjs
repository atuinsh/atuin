/**
 * Pure helpers for the Atuin Interrupt Codex adapter and installer.
 *
 * Zero external dependencies — runs under Node (>= 20) and Bun.
 */

import { createHash } from 'node:crypto'
import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  readSync,
  realpathSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { basename, dirname, join, resolve } from 'node:path'

export const CODEX_HOOK_TIMEOUT_SEC = 5

/**
 * Codex lifecycle hooks registered by Atuin Interrupt.
 *
 * - `SessionStart`: auto-start shared sidecar & register session
 * - `UserPromptSubmit`: record prompt (kicks off async background eval) & drain any prior ready interrupt
 * - `PreToolUse`: fast-path drain ready mid-turn interrupt into `additionalContext`
 * - `PostToolUse`: record file edits / tool failures & drain ready interrupt into `additionalContext`
 * - `Stop`: record turn completion & deliver ready interrupt once (guarded by `stop_hook_active`)
 */
export const CODEX_HOOK_SPECS = [
  { eventName: 'SessionStart', eventKey: 'session_start', matcher: '.*' },
  { eventName: 'UserPromptSubmit', eventKey: 'user_prompt_submit', matcher: null },
  { eventName: 'PreToolUse', eventKey: 'pre_tool_use', matcher: '.*' },
  { eventName: 'PostToolUse', eventKey: 'post_tool_use', matcher: '.*' },
  { eventName: 'Stop', eventKey: 'stop', matcher: null },
]

const FILE_EDIT_TOOLS = new Set([
  'edit_file',
  'write_file',
  'replace_file_content',
  'multi_replace_file_content',
  'write_to_file',
  'create_file',
  'str_replace_editor',
  'edit',
  'write',
  'multiedit',
  'notebookedit',
])

const APPLY_PATCH_TOOLS = new Set(['apply_patch', 'applypatch'])

const SHELL_TOOLS = new Set(['bash', 'shell', 'shell_command', 'exec_command', 'local_shell'])

/**
 * Compute the exact SHA-256 trust hash Codex (>= 0.160) records under
 * `[hooks.state."<realHooksPath>:<eventKey>:<group>:<handler>"].trusted_hash`.
 *
 * Codex serializes `{ event_name, hooks: [{ async, command, timeout, type }], matcher? }`
 * with sorted keys and omits `matcher` when absent.
 */
export function codexHookHash(eventKey, matcher, command, timeout = 600) {
  const normalized = {
    event_name: eventKey,
    hooks: [{ async: false, command, timeout, type: 'command' }],
    ...(matcher != null ? { matcher } : {}),
  }
  return 'sha256:' + createHash('sha256').update(JSON.stringify(normalized)).digest('hex')
}

function shellQuote(arg) {
  if (/^[A-Za-z0-9_./:@+-]+$/.test(arg)) return arg
  return "'" + arg.replace(/'/g, "'\\''") + "'"
}

/**
 * Build the command string stored in Codex's `hooks.json`.
 */
export function buildCodexHookCommand(hookScriptPath, nodeBin) {
  const absScript = resolve(hookScriptPath)
  const runtime =
    nodeBin && nodeBin.trim()
      ? nodeBin.trim()
      : basename(process.execPath).toLowerCase().startsWith('node')
        ? process.execPath
        : 'node'
  return `${shellQuote(runtime)} ${shellQuote(absScript)}`
}

/**
 * Returns true if a Codex `hooks.json` command string belongs to Atuin Interrupt's
 * Codex hook shim (used for idempotent upgrades and clean uninstall).
 */
export function isAtuinInterruptCodexHook(command) {
  if (typeof command !== 'string' || !command.trim()) return false
  const normalized = command.replace(/\\/g, '/')
  return (
    normalized.includes('atuin-interrupt/codex/bin/hook.mjs') ||
    normalized.includes('/codex/bin/hook.mjs')
  )
}

/**
 * Parse file paths touched by a Codex `apply_patch` patch payload.
 */
export function parseApplyPatchPaths(patchText) {
  if (typeof patchText !== 'string' || !patchText.trim()) return []
  const paths = []
  const seen = new Set()
  const re = /^\*\*\* (?:Update File|Add File|Delete File|Move to): (.+)$/gm
  let match
  while ((match = re.exec(patchText)) !== null) {
    const filePath = match[1].trim()
    if (filePath && !seen.has(filePath)) {
      seen.add(filePath)
      paths.push(filePath)
    }
  }
  return paths
}

/**
 * Extract edited file path(s) from a Codex tool call.
 */
export function extractEditedPaths(toolName, toolInput) {
  if (typeof toolName !== 'string' || !toolName) return []
  const lower = toolName.toLowerCase()

  if (APPLY_PATCH_TOOLS.has(lower)) {
    if (typeof toolInput === 'string') return parseApplyPatchPaths(toolInput)
    if (toolInput && typeof toolInput === 'object') {
      for (const key of ['command', 'input', 'patch', 'diff', 'text']) {
        if (typeof toolInput[key] === 'string') {
          const found = parseApplyPatchPaths(toolInput[key])
          if (found.length > 0) return found
        }
      }
    }
    return []
  }

  if (!FILE_EDIT_TOOLS.has(lower)) return []
  if (!toolInput || typeof toolInput !== 'object') return []

  for (const key of ['file_path', 'path', 'Path', 'TargetFile', 'AbsolutePath', 'notebook_path']) {
    const val = toolInput[key]
    if (typeof val === 'string' && val.trim()) {
      return [val.trim()]
    }
  }
  return []
}

/**
 * Extract a concise human-readable target (command, file path, query, URL) from a Codex tool input.
 */
export function extractToolTarget(toolName, toolInput) {
  if (typeof toolInput === 'string') {
    const trimmed = toolInput.trim()
    if (!trimmed) return undefined
    const patchPaths = APPLY_PATCH_TOOLS.has(String(toolName || '').toLowerCase())
      ? parseApplyPatchPaths(trimmed)
      : []
    return patchPaths[0] ?? trimmed.slice(0, 240)
  }
  if (!toolInput || typeof toolInput !== 'object') return undefined

  if (APPLY_PATCH_TOOLS.has(String(toolName || '').toLowerCase())) {
    const edited = extractEditedPaths(toolName, toolInput)
    if (edited.length > 0) return edited[0]
  }

  for (const key of ['command', 'cmd', 'CommandLine', 'file_path', 'path', 'Path', 'TargetFile', 'query', 'url']) {
    const val = toolInput[key]
    if (typeof val === 'string' && val.trim()) {
      return val.trim()
    }
  }
  return undefined
}

/**
 * Fast bounded tail scan of a Codex JSONL transcript for the exit code of a
 * `CommandExecution` item (`tool_use_id`). Returns `null` when unavailable or
 * when the transcript is compressed/missing.
 */
export function readCodexTranscriptExitCode(transcriptPath, toolUseId, maxScanBytes = 128 * 1024) {
  if (
    typeof transcriptPath !== 'string' ||
    !transcriptPath.trim() ||
    transcriptPath.endsWith('.zst') ||
    typeof toolUseId !== 'string' ||
    !toolUseId.trim()
  ) {
    return null
  }
  if (!existsSync(transcriptPath)) return null

  let fd = null
  try {
    const st = statSync(transcriptPath)
    if (!st.isFile() || st.size === 0) return null
    const readLen = Math.min(st.size, maxScanBytes)
    const startOffset = st.size - readLen
    const buf = Buffer.allocUnsafe(readLen)
    fd = openSync(transcriptPath, 'r')
    const bytesRead = readSync(fd, buf, 0, readLen, startOffset)
    const text = buf.subarray(0, bytesRead).toString('utf8')

    const idJson = JSON.stringify(toolUseId)
    const needle = `"type":"CommandExecution","id":${idJson}`
    const idx = text.lastIndexOf(needle)
    if (idx === -1) return null

    const lineEnd = text.indexOf('\n', idx)
    const line = lineEnd === -1 ? text.slice(idx) : text.slice(idx, lineEnd)
    const exitMatch = /"exit_code"\s*:\s*(-?\d+)/.exec(line)
    if (!exitMatch) return null
    const code = Number.parseInt(exitMatch[1], 10)
    return Number.isFinite(code) ? code : null
  } catch {
    return null
  } finally {
    if (fd !== null) {
      try {
        closeSync(fd)
      } catch {
        // ignore
      }
    }
  }
}

/**
 * Determine whether a Codex `PostToolUse` (or `PostToolUseFailure`) event
 * represents a tool failure and extract a concise error message.
 */
export function extractToolError(toolName, toolResponse, transcriptPath, toolUseId, explicitError) {
  if (typeof explicitError === 'string' && explicitError.trim()) {
    return explicitError.trim()
  }

  if (toolResponse && typeof toolResponse === 'object') {
    const exitCode =
      typeof toolResponse.exit_code === 'number'
        ? toolResponse.exit_code
        : typeof toolResponse.exitCode === 'number'
          ? toolResponse.exitCode
          : null

    if (exitCode !== null && exitCode !== 0) {
      const msg =
        (typeof toolResponse.stderr === 'string' && toolResponse.stderr.trim()) ||
        (typeof toolResponse.error === 'string' && toolResponse.error.trim()) ||
        (typeof toolResponse.output === 'string' && toolResponse.output.trim()) ||
        `Exit code ${exitCode}`
      return msg
    }

    if (toolResponse.isError === true || toolResponse.is_error === true) {
      if (typeof toolResponse.error === 'string' && toolResponse.error.trim()) {
        return toolResponse.error.trim()
      }
      if (typeof toolResponse.text === 'string' && toolResponse.text.trim()) {
        return toolResponse.text.trim()
      }
      try {
        return JSON.stringify(toolResponse)
      } catch {
        return 'Tool call returned an error.'
      }
    }

    if (typeof toolResponse.error === 'string' && toolResponse.error.trim()) {
      return toolResponse.error.trim()
    }
  }

  // Codex's Bash PostToolUse passes raw stdout/stderr as a bare string and
  // records the actual exit code in the session transcript JSONL.
  if (SHELL_TOOLS.has(String(toolName || '').toLowerCase())) {
    const exitCode = readCodexTranscriptExitCode(transcriptPath, toolUseId)
    if (exitCode !== null && exitCode !== 0) {
      const output = typeof toolResponse === 'string' ? toolResponse.trim() : ''
      return output || `Command exited with code ${exitCode}`
    }
  }

  return null
}

/**
 * Format strict Codex hook JSON output from drained sidecar deliveries.
 *
 * - Strictly surfaces high-signal `interrupt` deliveries ONLY (never medium-signal
 *   `toast`s, so prompt prefix caching is never broken by low/medium-signal noise).
 * - Uses `hookSpecificOutput.additionalContext` for `UserPromptSubmit`, `PreToolUse`,
 *   and `PostToolUse`.
 * - Uses `decision: "block", reason: ...` on `Stop` ONLY when `stopHookActive` is false
 *   (single-shot loop guard).
 */
export function buildCodexHookOutput(eventName, deliveries, options = {}) {
  const interrupts = Array.isArray(deliveries)
    ? deliveries.filter(d => d && d.kind === 'interrupt' && typeof d.text === 'string' && d.text.trim())
    : []

  if (interrupts.length === 0) {
    return {}
  }

  if (
    eventName === 'UserPromptSubmit' ||
    eventName === 'PreToolUse' ||
    eventName === 'PostToolUse'
  ) {
    return {
      hookSpecificOutput: {
        hookEventName: eventName,
        additionalContext: interrupts.map(d => d.text.trim()).join('\n\n'),
      },
    }
  }

  if (eventName === 'Stop') {
    if (options.stopHookActive === true) {
      return {}
    }
    return {
      decision: 'block',
      reason: interrupts[0].text.trim(),
    }
  }

  return {}
}

/**
 * Parse a TOML `[hooks.state."..."]` or `[hooks.state.'...']` header line and
 * return the unescaped key string, or null if the line is not a hooks.state header.
 */
function parseHooksStateHeader(line) {
  const trimmed = line.trim()
  if (!trimmed.startsWith('[hooks.state.') || !trimmed.endsWith(']')) return null
  const inner = trimmed.slice('[hooks.state.'.length, -1).trim()
  if (inner.startsWith('"') && inner.endsWith('"') && inner.length >= 2) {
    try {
      const parsed = JSON.parse(inner)
      return typeof parsed === 'string' ? parsed : null
    } catch {
      return null
    }
  }
  if (inner.startsWith("'") && inner.endsWith("'") && inner.length >= 2) {
    return inner.slice(1, -1)
  }
  return null
}

function isTableHeaderLine(line) {
  const trimmed = line.trim()
  return trimmed.startsWith('[') && !trimmed.startsWith('[[') ? trimmed.endsWith(']') : trimmed.startsWith('[[') && trimmed.endsWith(']]')
}

function splitTomlSections(text) {
  const lines = text.length > 0 ? text.split(/\r?\n/) : []
  const sections = []
  let current = { header: null, hooksStateKey: null, lines: [] }

  for (const line of lines) {
    if (isTableHeaderLine(line)) {
      sections.push(current)
      current = {
        header: line,
        hooksStateKey: parseHooksStateHeader(line),
        lines: [line],
      }
    } else {
      current.lines.push(line)
    }
  }
  sections.push(current)
  return sections
}

/**
 * Check whether `config.toml` defines `hooks` as a top-level inline table
 * (`hooks = { ... }`), which TOML forbids combining with `[hooks.state."..."]` headers.
 */
function hasInlineHooksTable(sections) {
  const preamble = sections[0]
  if (!preamble) return false
  return preamble.lines.some(line => /^\s*hooks\s*=\s*\{/.test(line))
}

/**
 * Upsert `[hooks.state."<key>"]\ntrusted_hash = "<hash>"` entries into a Codex
 * `config.toml` string while preserving all existing comments, formatting, and
 * unrelated sections.
 */
export function upsertCodexTrustInToml(tomlText, entries) {
  if (!Array.isArray(entries) || entries.length === 0) {
    return { text: tomlText, changed: false }
  }

  const sections = splitTomlSections(tomlText)
  if (hasInlineHooksTable(sections)) {
    throw new Error(
      'Codex config.toml uses an inline `hooks = { ... }` table; convert it to standard `[hooks.state."..."]` tables before installing.',
    )
  }

  let changed = false
  const byKey = new Map()
  for (const sec of sections) {
    if (sec.hooksStateKey !== null) {
      byKey.set(sec.hooksStateKey, sec)
    }
  }

  const toAppend = []

  for (const { key, hash } of entries) {
    const existing = byKey.get(key)
    const desiredLine = `trusted_hash = ${JSON.stringify(hash)}`
    if (existing) {
      const idx = existing.lines.findIndex((line, i) => i > 0 && /^\s*trusted_hash\s*=/.test(line))
      if (idx !== -1) {
        if (existing.lines[idx].trim() !== desiredLine) {
          existing.lines[idx] = desiredLine
          changed = true
        }
      } else {
        // Insert right after the header line
        existing.lines.splice(1, 0, desiredLine)
        changed = true
      }
    } else {
      toAppend.push(`[hooks.state.${JSON.stringify(key)}]\n${desiredLine}`)
      changed = true
    }
  }

  if (!changed) {
    return { text: tomlText, changed: false }
  }

  let rebuilt = sections
    .map(sec => sec.lines.join('\n'))
    .join('\n')
    .replace(/\n+$/, '')

  if (toAppend.length > 0) {
    rebuilt = rebuilt.length > 0 ? `${rebuilt}\n\n${toAppend.join('\n\n')}` : toAppend.join('\n\n')
  }

  return { text: rebuilt + '\n', changed: true }
}

/**
 * Remove ONLY the `[hooks.state."<key>"]` sections matching `keysToRemove` from
 * a Codex `config.toml` string, leaving all other tables and comments intact.
 */
export function removeCodexTrustFromToml(tomlText, keysToRemove) {
  const removeSet = new Set(keysToRemove)
  if (removeSet.size === 0 || !tomlText) {
    return { text: tomlText, changed: false }
  }

  const sections = splitTomlSections(tomlText)
  let changed = false
  const kept = []

  for (const sec of sections) {
    if (sec.hooksStateKey !== null && removeSet.has(sec.hooksStateKey)) {
      changed = true
      continue
    }
    kept.push(sec)
  }

  if (!changed) {
    return { text: tomlText, changed: false }
  }

  const rebuilt = kept
    .map(sec => sec.lines.join('\n').replace(/\n+$/, ''))
    .filter(block => block.length > 0)
    .join('\n\n')

  return { text: rebuilt ? rebuilt + '\n' : '', changed: true }
}

function canonicalHooksPath(codexHome) {
  const resolvedHome = resolve(codexHome)
  let realHome = resolvedHome
  try {
    realHome = realpathSync(resolvedHome)
  } catch {
    // Directory may not exist yet (e.g. during --dry-run)
  }
  return join(realHome, 'hooks.json')
}

function collectAtuinInterruptTrustEntries(hooksObj, realHooksPath) {
  const entries = []
  if (!hooksObj || typeof hooksObj !== 'object') return entries

  for (const spec of CODEX_HOOK_SPECS) {
    const groups = hooksObj[spec.eventName]
    if (!Array.isArray(groups)) continue
    for (let g = 0; g < groups.length; g += 1) {
      const group = groups[g]
      const handlers = group && Array.isArray(group.hooks) ? group.hooks : null
      if (!handlers) continue
      for (let h = 0; h < handlers.length; h += 1) {
        const handler = handlers[h]
        const cmd = handler && typeof handler.command === 'string' ? handler.command : ''
        if (!isAtuinInterruptCodexHook(cmd)) continue
        const timeout = typeof handler.timeout === 'number' ? handler.timeout : 600
        const matcher = typeof group.matcher === 'string' ? group.matcher : null
        entries.push({
          key: `${realHooksPath}:${spec.eventKey}:${g}:${h}`,
          hash: codexHookHash(spec.eventKey, matcher, cmd, timeout),
        })
      }
    }
  }
  return entries
}

function hooksGroupMatchesDesired(group, desired) {
  if (!group || typeof group !== 'object') return false
  const groupMatcher = typeof group.matcher === 'string' ? group.matcher : null
  const desiredMatcher = typeof desired.matcher === 'string' ? desired.matcher : null
  if (groupMatcher !== desiredMatcher) return false
  if (!Array.isArray(group.hooks) || group.hooks.length !== 1) return false
  const h = group.hooks[0]
  const d = desired.hooks[0]
  return (
    h &&
    typeof h === 'object' &&
    h.type === d.type &&
    h.command === d.command &&
    h.timeout === d.timeout
  )
}

/**
 * Idempotently install or uninstall Atuin Interrupt hooks in `<codexHome>/hooks.json`
 * and record/remove their trust hashes in `<codexHome>/config.toml`.
 *
 * Preserves all existing hooks (such as `atuin hook codex`) and their array indices
 * so existing Codex trust keys remain valid.
 */
export function syncCodexConfig({ codexHome, hookScriptPath, nodeBin, dryRun = false, uninstall = false }) {
  const hooksPath = join(codexHome, 'hooks.json')
  const configPath = join(codexHome, 'config.toml')

  let root = {}
  if (existsSync(hooksPath)) {
    const raw = readFileSync(hooksPath, 'utf8').trim()
    root = raw ? JSON.parse(raw) : {}
    if (!root || typeof root !== 'object' || Array.isArray(root)) {
      throw new Error(`Invalid Codex hooks.json at ${hooksPath}: root must be an object`)
    }
  }

  let tomlText = ''
  const hadConfigToml = existsSync(configPath)
  if (hadConfigToml) {
    tomlText = readFileSync(configPath, 'utf8')
  }

  if (uninstall) {
    const hooksObj = root.hooks && typeof root.hooks === 'object' && !Array.isArray(root.hooks)
      ? root.hooks
      : null

    // Read current hook positions BEFORE modifying hooks.json so we untrust the exact keys.
    const realPath = canonicalHooksPath(codexHome)
    const existingEntries = hooksObj ? collectAtuinInterruptTrustEntries(hooksObj, realPath) : []
    const keysToRemove = existingEntries.map(e => e.key)
    const fallbackPath = join(resolve(codexHome), 'hooks.json')
    if (fallbackPath !== realPath && hooksObj) {
      for (const e of collectAtuinInterruptTrustEntries(hooksObj, fallbackPath)) {
        keysToRemove.push(e.key)
      }
    }

    const tomlRes = removeCodexTrustFromToml(tomlText, keysToRemove)

    let hooksChanged = false
    if (hooksObj) {
      for (const spec of CODEX_HOOK_SPECS) {
        const groups = hooksObj[spec.eventName]
        if (!Array.isArray(groups)) continue
        const hadSome = groups.length > 0
        for (const group of groups) {
          if (group && Array.isArray(group.hooks)) {
            const before = group.hooks.length
            group.hooks = group.hooks.filter(h => !isAtuinInterruptCodexHook(h?.command))
            if (group.hooks.length !== before) hooksChanged = true
          }
        }
        const beforeGroups = groups.length
        const filteredGroups = groups.filter(
          g => !(g && Array.isArray(g.hooks) && g.hooks.length === 0),
        )
        if (filteredGroups.length !== beforeGroups) hooksChanged = true
        if (hadSome && filteredGroups.length === 0) {
          delete hooksObj[spec.eventName]
          hooksChanged = true
        } else {
          hooksObj[spec.eventName] = filteredGroups
        }
      }
    }

    if (!dryRun) {
      if (tomlRes.changed && hadConfigToml) {
        writeFileSync(configPath, tomlRes.text, 'utf8')
      }
      if (hooksChanged && existsSync(hooksPath)) {
        writeFileSync(hooksPath, JSON.stringify(root, null, 2) + '\n', 'utf8')
      }
    }

    return {
      hooksPath,
      configPath,
      hooksChanged,
      trustChanged: tomlRes.changed,
      trustedCount: keysToRemove.length,
    }
  }

  // Install / upgrade path
  if (!root.hooks) {
    root.hooks = {}
  }
  if (typeof root.hooks !== 'object' || Array.isArray(root.hooks)) {
    throw new Error(`Invalid Codex hooks.json at ${hooksPath}: "hooks" must be an object`)
  }

  const command = buildCodexHookCommand(hookScriptPath, nodeBin)
  let hooksChanged = false

  for (const spec of CODEX_HOOK_SPECS) {
    const desired = {
      ...(spec.matcher != null ? { matcher: spec.matcher } : {}),
      hooks: [
        {
          type: 'command',
          command,
          timeout: CODEX_HOOK_TIMEOUT_SEC,
        },
      ],
    }

    if (!Array.isArray(root.hooks[spec.eventName])) {
      root.hooks[spec.eventName] = []
      hooksChanged = true
    }
    const groups = root.hooks[spec.eventName]
    const keptIdx = groups.findIndex(g => hooksGroupMatchesDesired(g, desired))

    // Remove any stale/duplicate atuin-interrupt hook entries while keeping the
    // exact match in place (so later hooks' trust indices never shift).
    for (let i = 0; i < groups.length; i += 1) {
      if (i === keptIdx) continue
      const group = groups[i]
      if (group && Array.isArray(group.hooks)) {
        const before = group.hooks.length
        group.hooks = group.hooks.filter(h => !isAtuinInterruptCodexHook(h?.command))
        if (group.hooks.length !== before) hooksChanged = true
      }
    }

    const beforeGroups = groups.length
    const cleaned = groups.filter(g => !(g && Array.isArray(g.hooks) && g.hooks.length === 0))
    if (cleaned.length !== beforeGroups) {
      root.hooks[spec.eventName] = cleaned
      hooksChanged = true
    }

    if (keptIdx === -1) {
      root.hooks[spec.eventName].push(desired)
      hooksChanged = true
    }
  }

  if (!dryRun) {
    mkdirSync(dirname(hooksPath), { recursive: true })
  }

  const realPath = canonicalHooksPath(codexHome)
  const trustEntries = collectAtuinInterruptTrustEntries(root.hooks, realPath)
  const tomlRes = upsertCodexTrustInToml(tomlText, trustEntries)

  if (!dryRun) {
    if (hooksChanged || !existsSync(hooksPath)) {
      writeFileSync(hooksPath, JSON.stringify(root, null, 2) + '\n', 'utf8')
    }
    if (tomlRes.changed) {
      writeFileSync(configPath, tomlRes.text, 'utf8')
    }
  }

  return {
    hooksPath,
    configPath,
    hooksChanged,
    trustChanged: tomlRes.changed,
    trustedCount: trustEntries.length,
  }
}
