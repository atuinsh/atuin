#!/usr/bin/env bun
/**
 * Standalone entry point for the shared Atuin Interrupt local sidecar daemon.
 *
 * Usage:
 *   atuin-interrupt-sidecar [start|status|stop|on|off] [--session <id>]
 */

import { SidecarClient } from '../sidecar/client.ts'
import { startSidecarServer } from '../sidecar/server.ts'

const args = process.argv.slice(2)
const cmd = args[0] ?? 'start'
const sessionIdx = args.indexOf('--session')
const sessionId = sessionIdx !== -1 ? args[sessionIdx + 1] : undefined

if (cmd === 'start') {
  const client = new SidecarClient()
  const existing = await client.health(400)
  if (existing) {
    console.error(`[atuin-interrupt-sidecar] already running (pid ${existing.pid})`)
    process.exit(0)
  }

  let running
  try {
    running = await startSidecarServer()
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err)
    if (msg.includes('already listening')) {
      console.error(`[atuin-interrupt-sidecar] ${msg}`)
      process.exit(0)
    }
    throw err
  }
  console.error(`[atuin-interrupt-sidecar] listening on unix://${running.socketPath} (pid ${process.pid})`)

  const handleSignal = () => {
    void running.close().finally(() => process.exit(0))
  }
  process.on('SIGINT', handleSignal)
  process.on('SIGTERM', handleSignal)
} else if (cmd === 'stop') {
  const client = new SidecarClient()
  const stopped = await client.shutdown()
  console.log(stopped ? 'Sidecar stopped.' : 'Sidecar was not running.')
} else if (cmd === 'status' || cmd === 'on' || cmd === 'off') {
  const client = new SidecarClient()
  const res = await client.control({ action: cmd, ...(sessionId ? { sessionId } : {}) })
  if (!res) {
    console.error('Could not reach Atuin Interrupt sidecar.')
    process.exit(1)
  }
  console.log(res.text)
} else {
  console.error('Usage: atuin-interrupt-sidecar [start|stop|status|on|off] [--session <id>]')
  process.exit(1)
}
