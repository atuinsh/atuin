#!/usr/bin/env node
/**
 * Idempotent team installer for Atuin Interrupt (Claude Code, Antigravity, OpenCode v2, Codex).
 *
 * Usage:
 *   node ./scripts/install.mjs [--all] [--sidecar] [--agy] [--opencode] [--codex] [--claude] [--dry-run] [--uninstall]
 *
 * Defaults to `--sidecar` + printing quickstart commands if no harness flags are passed.
 * Pass `--all` to configure the shared sidecar, Antigravity, OpenCode, and Codex in one step.
 */

import { spawnSync } from 'node:child_process'
import {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs'
import { homedir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import { syncCodexConfig } from '../codex/helpers.mjs'

const HERE = dirname(fileURLToPath(import.meta.url))
const PKG_ROOT = resolve(HERE, '..')
const SIDECAR_SCRIPT = join(PKG_ROOT, 'scripts', 'atuin-interrupt-sidecar.mjs')
const AGY_PLUGIN_DIR = join(PKG_ROOT, 'agy')
const OPENCODE_PLUGIN_DIR = join(PKG_ROOT, 'opencode')
const CODEX_HOOK_SCRIPT = join(PKG_ROOT, 'codex', 'bin', 'hook.mjs')

function getHomeDir() {
  return process.env.ATUIN_INTERRUPT_HOME || homedir()
}

function getCodexHome(home) {
  if (process.env.ATUIN_INTERRUPT_CODEX_HOME && process.env.ATUIN_INTERRUPT_CODEX_HOME.trim()) {
    return process.env.ATUIN_INTERRUPT_CODEX_HOME.trim()
  }
  if (process.env.ATUIN_INTERRUPT_HOME) {
    return join(home, '.codex')
  }
  if (process.env.CODEX_HOME && process.env.CODEX_HOME.trim()) {
    return process.env.CODEX_HOME.trim()
  }
  return join(home, '.codex')
}

function parseFlags(argv) {
  const flags = new Set(argv.filter(a => a.startsWith('-')))
  const help = flags.has('-h') || flags.has('--help')
  const dryRun = flags.has('--dry-run')
  const uninstall = flags.has('--uninstall')
  const all = flags.has('--all')
  const explicit =
    flags.has('--sidecar') ||
    flags.has('--agy') ||
    flags.has('--opencode') ||
    flags.has('--codex') ||
    flags.has('--claude')

  return {
    help,
    dryRun,
    uninstall,
    sidecar: all || flags.has('--sidecar') || !explicit,
    agy: all || flags.has('--agy'),
    opencode: all || flags.has('--opencode'),
    codex: all || flags.has('--codex'),
    claude: all || flags.has('--claude') || !explicit,
  }
}

function printHelp() {
  console.log(`Atuin Interrupt Installer

Usage:
  node ./scripts/install.mjs [options]

Options:
  --all         Install shared sidecar link, Antigravity, OpenCode, and Codex integrations
  --sidecar     Symlink ~/.local/bin/atuin-interrupt-sidecar (default)
  --agy         Install the Antigravity plugin via \`agy plugin install\`
  --opencode    Register the OpenCode v2 plugin in ~/.config/opencode/opencode.json
  --codex       Register & trust Codex lifecycle hooks in ~/.codex/hooks.json + config.toml
  --claude      Print the Claude Code \`--plugin-dir\` launch command
  --uninstall   Remove installed sidecar symlink and OpenCode/Antigravity/Codex registrations
  --dry-run     Print planned actions without modifying files
  -h, --help    Show this help
`)
}

function installSidecarLink(home, dryRun, uninstall) {
  const localBin = join(home, '.local', 'bin')
  const targetLink = join(localBin, 'atuin-interrupt-sidecar')

  if (uninstall) {
    if (existsSync(targetLink) || isSymlink(targetLink)) {
      console.log(`[sidecar] ${dryRun ? '(dry-run) ' : ''}remove ${targetLink}`)
      if (!dryRun) rmSync(targetLink, { force: true })
    } else {
      console.log(`[sidecar] ${targetLink} not present`)
    }
    return
  }

  console.log(`[sidecar] ${dryRun ? '(dry-run) ' : ''}link ${targetLink} -> ${SIDECAR_SCRIPT}`)
  if (!dryRun) {
    mkdirSync(localBin, { recursive: true })
    try {
      chmodSync(SIDECAR_SCRIPT, 0o755)
    } catch {
      // ignore on read-only fs
    }
    if (existsSync(targetLink) || isSymlink(targetLink)) {
      rmSync(targetLink, { force: true })
    }
    symlinkSync(SIDECAR_SCRIPT, targetLink)
  }
}

function isSymlink(path) {
  try {
    return lstatSync(path).isSymbolicLink()
  } catch {
    return false
  }
}

function installOpenCodeConfig(home, dryRun, uninstall) {
  const configDir = join(home, '.config', 'opencode')
  const configPath = join(configDir, 'opencode.json')

  let data = {}
  if (existsSync(configPath)) {
    try {
      const raw = readFileSync(configPath, 'utf8').trim()
      data = raw ? JSON.parse(raw) : {}
    } catch (err) {
      console.error(
        `[opencode] Could not parse existing ${configPath}: ${err instanceof Error ? err.message : String(err)}`,
      )
      process.exitCode = 1
      return
    }
  }

  const currentPlugins = Array.isArray(data.plugins) ? data.plugins.slice() : []

  if (uninstall) {
    const filtered = currentPlugins.filter(entry => entry !== OPENCODE_PLUGIN_DIR)
    if (filtered.length === currentPlugins.length) {
      console.log(`[opencode] plugin not registered in ${configPath}`)
      return
    }
    data.plugins = filtered
    console.log(`[opencode] ${dryRun ? '(dry-run) ' : ''}remove ${OPENCODE_PLUGIN_DIR} from ${configPath}`)
    if (!dryRun) {
      writeFileSync(configPath, JSON.stringify(data, null, 2) + '\n', 'utf8')
    }
    return
  }

  if (currentPlugins.includes(OPENCODE_PLUGIN_DIR)) {
    console.log(`[opencode] already registered in ${configPath}`)
    return
  }

  data.plugins = [...currentPlugins, OPENCODE_PLUGIN_DIR]
  console.log(`[opencode] ${dryRun ? '(dry-run) ' : ''}register ${OPENCODE_PLUGIN_DIR} in ${configPath}`)
  if (!dryRun) {
    mkdirSync(configDir, { recursive: true })
    writeFileSync(configPath, JSON.stringify(data, null, 2) + '\n', 'utf8')
  }
}

function resolveAgyBinary() {
  if (process.env.ATUIN_INTERRUPT_AGY && existsSync(process.env.ATUIN_INTERRUPT_AGY)) {
    return process.env.ATUIN_INTERRUPT_AGY
  }
  const candidate = join(homedir(), '.local', 'bin', 'agy')
  return existsSync(candidate) ? candidate : 'agy'
}

function installAgyPlugin(dryRun, uninstall) {
  const agyBin = resolveAgyBinary()
  const args = uninstall ? ['plugin', 'uninstall', 'atuin-interrupt'] : ['plugin', 'install', AGY_PLUGIN_DIR]
  console.log(`[agy] ${dryRun ? '(dry-run) ' : ''}run: ${agyBin} ${args.join(' ')}`)
  if (dryRun) return

  const res = spawnSync(agyBin, args, { encoding: 'utf8', stdio: 'inherit' })
  if (res.error) {
    console.error(`[agy] Failed to run ${agyBin}: ${res.error.message}`)
    process.exitCode = 1
  } else if (res.status !== 0) {
    console.error(`[agy] ${agyBin} exited with status ${res.status}`)
    process.exitCode = res.status ?? 1
  }
}

function installCodexConfig(home, dryRun, uninstall) {
  const codexHome = getCodexHome(home)
  try {
    if (!dryRun && !uninstall) {
      try {
        chmodSync(CODEX_HOOK_SCRIPT, 0o755)
      } catch {
        // ignore on read-only fs
      }
    }
    const res = syncCodexConfig({
      codexHome,
      hookScriptPath: CODEX_HOOK_SCRIPT,
      dryRun,
      uninstall,
    })

    const prefix = dryRun ? '(dry-run) ' : ''
    if (uninstall) {
      if (!res.hooksChanged && !res.trustChanged) {
        console.log(`[codex] hooks not registered in ${res.hooksPath}`)
        return
      }
      if (res.hooksChanged) {
        console.log(`[codex] ${prefix}remove atuin-interrupt hooks from ${res.hooksPath}`)
      }
      if (res.trustChanged) {
        console.log(`[codex] ${prefix}remove hook trust entries from ${res.configPath}`)
      }
      return
    }

    if (!res.hooksChanged && !res.trustChanged) {
      console.log(`[codex] already registered and trusted in ${res.hooksPath}`)
      return
    }
    if (res.hooksChanged) {
      console.log(`[codex] ${prefix}register lifecycle hooks in ${res.hooksPath}`)
    }
    if (res.trustChanged) {
      console.log(`[codex] ${prefix}trust ${res.trustedCount} hook(s) in ${res.configPath}`)
    }
  } catch (err) {
    console.error(
      `[codex] Could not update Codex config in ${codexHome}: ${err instanceof Error ? err.message : String(err)}`,
    )
    process.exitCode = 1
  }
}

function printClaudeInstructions() {
  console.log(`[claude] Load the Claude Code mod with:
  claude --plugin-dir ${PKG_ROOT}
  # Tip: alias claude-irq='claude --plugin-dir ${PKG_ROOT}'`)
}

function main() {
  const opts = parseFlags(process.argv.slice(2))
  if (opts.help) {
    printHelp()
    return
  }

  const home = getHomeDir()
  if (opts.sidecar) installSidecarLink(home, opts.dryRun, opts.uninstall)
  if (opts.agy) installAgyPlugin(opts.dryRun, opts.uninstall)
  if (opts.opencode) installOpenCodeConfig(home, opts.dryRun, opts.uninstall)
  if (opts.codex) installCodexConfig(home, opts.dryRun, opts.uninstall)
  if (opts.claude && !opts.uninstall) printClaudeInstructions()
}

main()
