#!/usr/bin/env node
/**
 * Antigravity App managed sidecar launcher.
 * Resolves `bun` and runs the shared `atuin-interrupt-sidecar` in foreground
 * so Antigravity App supervises its lifecycle and exposes `agentapi` on PATH.
 */

import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { homedir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

function resolveBun() {
  if (process.env.ATUIN_INTERRUPT_BUN && existsSync(process.env.ATUIN_INTERRUPT_BUN)) {
    return process.env.ATUIN_INTERRUPT_BUN
  }
  for (const c of [
    join(homedir(), '.bun', 'bin', 'bun'),
    '/opt/homebrew/bin/bun',
    '/usr/local/bin/bun',
    '/usr/bin/bun',
  ]) {
    if (existsSync(c)) return c
  }
  return 'bun'
}

function resolveSidecar() {
  if (process.env.ATUIN_INTERRUPT_SIDECAR && existsSync(process.env.ATUIN_INTERRUPT_SIDECAR)) {
    return process.env.ATUIN_INTERRUPT_SIDECAR
  }
  const here = dirname(fileURLToPath(import.meta.url))
  for (const c of [
    resolve(here, '..', '..', 'scripts', 'atuin-interrupt-sidecar.mjs'),
    join(homedir(), '.local', 'bin', 'atuin-interrupt-sidecar'),
  ]) {
    if (existsSync(c)) return c
  }
  console.error('atuin-interrupt-sidecar not found; run the installer or set ATUIN_INTERRUPT_SIDECAR')
  process.exit(1)
}

const child = spawn(resolveBun(), [resolveSidecar(), 'start'], {
  stdio: 'inherit',
  env: { ...process.env },
})

for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, () => child.kill(sig))
}

child.on('exit', code => process.exit(code ?? 0))
