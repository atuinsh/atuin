#!/usr/bin/env node
/**
 * Zero-dep CLI control helper for Codex (`status|on|off [--session <id>]`).
 * Communicates with the shared sidecar directly over Unix Domain Socket IPC.
 */

import { existsSync } from 'node:fs'
import { createConnection } from 'node:net'
import { homedir } from 'node:os'
import { join } from 'node:path'

const SOCKET_PATH =
  process.env.ATUIN_INTERRUPT_SOCKET || join(homedir(), '.atuin', 'interrupt-sidecar.sock')

const args = process.argv.slice(2)
const action = (args[0] || 'status').trim().toLowerCase()
const sessionIdx = args.indexOf('--session')
const sessionId =
  sessionIdx !== -1 && args[sessionIdx + 1] ? args[sessionIdx + 1].trim() : undefined

if (action !== 'on' && action !== 'off' && action !== 'status') {
  console.log('Usage: ctl.mjs [on|off|status] [--session <id>]')
  process.exit(0)
}

if (!existsSync(SOCKET_PATH)) {
  console.log('Atuin Interrupt sidecar is not running yet (starts automatically on next turn).')
  process.exit(0)
}

function sendControl() {
  return new Promise((resolve, reject) => {
    let buf = ''
    const conn = createConnection(SOCKET_PATH)
    const timer = setTimeout(() => {
      conn.destroy()
      reject(new Error('timed out'))
    }, 1000)
    timer.unref?.()

    conn.setEncoding('utf8')
    conn.once('connect', () => {
      conn.write(
        JSON.stringify({
          op: 'control',
          payload: { action, ...(sessionId ? { sessionId } : {}) },
        }) + '\n',
      )
    })
    conn.on('data', chunk => {
      buf += chunk
      const nl = buf.indexOf('\n')
      if (nl !== -1) {
        clearTimeout(timer)
        conn.end()
        try {
          resolve(JSON.parse(buf.slice(0, nl).trim()))
        } catch (err) {
          reject(err)
        }
      }
    })
    conn.once('error', err => {
      clearTimeout(timer)
      reject(err)
    })
  })
}

try {
  const resp = await sendControl()
  if (resp && resp.ok && resp.data) {
    console.log(resp.data.text || JSON.stringify(resp.data))
  } else {
    console.log(resp?.error || 'Could not reach Atuin Interrupt sidecar.')
  }
} catch (err) {
  console.log(
    `Could not reach Atuin Interrupt sidecar: ${err instanceof Error ? err.message : String(err)}`,
  )
}
