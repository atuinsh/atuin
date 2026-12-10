import { afterEach, describe, expect, test } from 'bun:test'
import { spawnSync } from 'node:child_process'
import { existsSync, lstatSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'

import { extractFilePath, extractSessionId, extractShellFailure, pickFastModel } from './helpers'

const ROOT = resolve(import.meta.dir, '..')
const INSTALLER = join(ROOT, 'scripts', 'install.mjs')
const tempDirs: string[] = []

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix))
  tempDirs.push(dir)
  return dir
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const d = tempDirs.pop()
    if (d) rmSync(d, { recursive: true, force: true })
  }
})

describe('OpenCode helpers', () => {
  test('pickFastModel prefers explicit provider/model, then haiku/flash/mini, then fallback', () => {
    const models = [
      { providerID: 'anthropic', modelID: 'claude-opus-5-5' },
      { providerID: 'opencode-go', modelID: 'claude-haiku-5-5' },
      { providerID: 'google', modelID: 'gemini-3-flash' },
    ]

    expect(pickFastModel(models)).toEqual({ providerID: 'opencode-go', id: 'claude-haiku-5-5' })
    expect(pickFastModel(models, 'google/gemini-3-flash')).toEqual({
      providerID: 'google',
      id: 'gemini-3-flash',
    })
    expect(pickFastModel(models, 'flash')).toEqual({
      providerID: 'google',
      id: 'gemini-3-flash',
    })
    expect(
      pickFastModel(
        [{ providerID: 'openai', modelID: 'gpt-5-codex' }],
        undefined,
        { providerID: 'openai', modelID: 'gpt-5-fallback' },
      ),
    ).toEqual({ providerID: 'openai', id: 'gpt-5-fallback' })
    expect(pickFastModel([])).toBeNull()
  })

  test('extractFilePath, extractSessionId, and extractShellFailure handle common OpenCode shapes', () => {
    expect(extractFilePath('edit', { filePath: '/repo/src/lib.rs' })).toBe('/repo/src/lib.rs')
    expect(extractFilePath('read', { filePath: '/repo/src/lib.rs' })).toBeNull()

    expect(extractSessionId({ sessionID: 'ses_123' })).toBe('ses_123')
    expect(extractSessionId({ info: { id: 'ses_nested' } })).toBe('ses_nested')
    expect(extractSessionId({})).toBeNull()

    expect(extractShellFailure('shell', { metadata: { exit: 0 } })).toBeNull()
    expect(
      extractShellFailure('shell', {
        metadata: { exit: 101 },
        output: { output: 'error[E0308]: mismatched types' },
      }),
    ).toEqual({ error: 'error[E0308]: mismatched types' })
    expect(extractShellFailure('read', { metadata: { exit: 1 } })).toBeNull()
  })
})

describe('scripts/install.mjs team installer', () => {
  test('dry-run makes no changes; install & uninstall are idempotent and preserve existing opencode.json', () => {
    const fakeHome = makeTempDir('atuin-interrupt-home-')
    const env = { ...process.env, ATUIN_INTERRUPT_HOME: fakeHome }

    // 1) --dry-run creates nothing
    const dry = spawnSync('node', [INSTALLER, '--sidecar', '--opencode', '--dry-run'], {
      encoding: 'utf8',
      env,
    })
    expect(dry.status).toBe(0)
    expect(dry.stdout).toContain('(dry-run)')
    expect(existsSync(join(fakeHome, '.local', 'bin', 'atuin-interrupt-sidecar'))).toBe(false)
    expect(existsSync(join(fakeHome, '.config', 'opencode', 'opencode.json'))).toBe(false)

    // 2) Pre-seed opencode.json with another plugin + custom field
    const ocDir = join(fakeHome, '.config', 'opencode')
    spawnSync('mkdir', ['-p', ocDir])
    writeFileSync(
      join(ocDir, 'opencode.json'),
      JSON.stringify({ theme: 'dark', plugins: ['other-plugin'] }, null, 2),
      'utf8',
    )

    // 3) Install sidecar + opencode
    const inst = spawnSync('node', [INSTALLER, '--sidecar', '--opencode'], {
      encoding: 'utf8',
      env,
    })
    expect(inst.status).toBe(0)
    const linkPath = join(fakeHome, '.local', 'bin', 'atuin-interrupt-sidecar')
    expect(lstatSync(linkPath).isSymbolicLink()).toBe(true)

    const ocConfig = JSON.parse(readFileSync(join(ocDir, 'opencode.json'), 'utf8')) as {
      theme: string
      plugins: string[]
    }
    expect(ocConfig.theme).toBe('dark')
    expect(ocConfig.plugins).toEqual(['other-plugin', join(ROOT, 'opencode')])

    // 4) Running install a second time is idempotent (no duplicate plugin entry)
    const inst2 = spawnSync('node', [INSTALLER, '--sidecar', '--opencode'], {
      encoding: 'utf8',
      env,
    })
    expect(inst2.status).toBe(0)
    expect(inst2.stdout).toContain('already registered')
    const ocConfig2 = JSON.parse(readFileSync(join(ocDir, 'opencode.json'), 'utf8')) as {
      plugins: string[]
    }
    expect(ocConfig2.plugins).toHaveLength(2)

    // 5) --uninstall cleanly removes symlink and plugin registration without touching other settings
    const uninst = spawnSync('node', [INSTALLER, '--sidecar', '--opencode', '--uninstall'], {
      encoding: 'utf8',
      env,
    })
    expect(uninst.status).toBe(0)
    expect(existsSync(linkPath)).toBe(false)
    const ocConfig3 = JSON.parse(readFileSync(join(ocDir, 'opencode.json'), 'utf8')) as {
      theme: string
      plugins: string[]
    }
    expect(ocConfig3.theme).toBe('dark')
    expect(ocConfig3.plugins).toEqual(['other-plugin'])
  })
})
