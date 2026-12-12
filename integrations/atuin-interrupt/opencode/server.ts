/**
 * OpenCode v2 server plugin for Atuin Interrupt.
 *
 * Delegates rolling context, Atuin MCP retrieval, dedupe, cooldown, and
 * formatting to the shared local sidecar, runs the fast judge natively through
 * OpenCode's `ctx.experimental.generate.text` (billed to the user's configured
 * OpenCode provider), and delivers non-blocking toasts (via RPC -> TUI) and
 * grounded interrupts (via `ctx.session.prompt({ delivery: "queue" })`).
 */

import { Plugin } from '@opencode/plugin'

import type { TriggerKind } from '../core/evaluator'
import { SidecarClient } from '../sidecar/client'

import {
  asRecord,
  extractFilePath,
  extractSessionId,
  extractShellFailure,
  pickFastModel,
  type ModelEntry,
} from './helpers'
import { AtuinInterruptRpc } from './rpc'

const POLL_INTERVAL_MS = 30_000

export { pickFastModel }

const DEBUG = process.env.ATUIN_INTERRUPT_DEBUG === '1'
function debugLog(msg: string, extra?: unknown) {
  if (!DEBUG) return
  try {
    console.error(`[atuin-interrupt:opencode] ${msg}${extra !== undefined ? ' ' + JSON.stringify(extra) : ''}`)
  } catch {
    // ignore
  }
}

export default Plugin.define({
  id: 'atuin-interrupt',
  async setup(ctx) {
    if (process.env.ATUIN_INTERRUPT_EVALUATOR === '1') {
      return
    }

    const sidecar = new SidecarClient()
    const cwd = ctx.location.directory
    const preferredModel = typeof ctx.options.model === 'string' ? ctx.options.model : undefined
    const trackedSessions = new Set<string>()
    const trackSession = (id: string) => {
      if (trackedSessions.has(id)) trackedSessions.delete(id)
      trackedSessions.add(id)
      while (trackedSessions.size > 10) {
        const oldest = trackedSessions.values().next().value
        if (oldest) trackedSessions.delete(oldest)
      }
    }
    const pendingRetry = new Map<string, string>()
    const inFlight = new Set<string>()
    const abortController = new AbortController()

    // Ensure the shared sidecar is warmed up in the background.
    void sidecar.ensureRunning().then(disc => debugLog('sidecar ready', { running: Boolean(disc) }))

    const rpcReg = await ctx.rpc.register(AtuinInterruptRpc, {
      control: async input => {
        const { sessionID, action } = input as {
          sessionID?: string
          action: 'on' | 'off' | 'status'
        }
        const res = await sidecar.control({
          action,
          ...(sessionID ? { sessionId: sessionID } : {}),
        })
        if (!res) {
          return { enabled: false, text: 'Atuin Interrupt sidecar is unreachable.' }
        }
        if (action === 'off' && sessionID) {
          pendingRetry.delete(sessionID)
        }
        return { enabled: res.enabled, text: res.text }
      },
    })

    const emitToast = (sessionID: string, text: string) => {
      void rpcReg.events.emit('toast', { sessionID, text }).catch(() => {})
    }

    const submitInterrupt = async (sessionID: string, text: string) => {
      try {
        debugLog('submitting interrupt', { sessionID, len: text.length })
        await ctx.session.prompt({
          sessionID,
          text,
          delivery: 'queue',
        })
        debugLog('interrupt submitted', { sessionID })
      } catch (err) {
        debugLog('interrupt submit failed, stashing retry', {
          sessionID,
          error: err instanceof Error ? err.message : String(err),
        })
        // Stash for automatic retry on next completed turn if interrupted/busy
        pendingRetry.set(sessionID, text)
      }
    }

    const runFastJudge = async (prompt: string): Promise<string> => {
      const listed = await ctx.model.list()
      const rawItems: Array<Record<string, unknown>> = Array.isArray(listed)
        ? (listed as Array<Record<string, unknown>>)
        : Array.isArray((listed as Record<string, unknown>)?.data)
          ? ((listed as Record<string, unknown>).data as Array<Record<string, unknown>>)
          : []
      const models: ModelEntry[] = rawItems.map(m => ({
        providerID: String(m.providerID ?? ''),
        modelID: String(m.modelID ?? m.id ?? ''),
      }))
      const def = await ctx.model.default().catch(() => undefined)
      const fallback =
        def && typeof def === 'object' && 'providerID' in def
          ? {
              providerID: String((def as Record<string, unknown>).providerID),
              modelID: String(
                (def as Record<string, unknown>).modelID ?? (def as Record<string, unknown>).id ?? '',
              ),
            }
          : undefined
      const selected = pickFastModel(models, preferredModel, fallback)
      debugLog('judge model selected', { selected, available: models.length })
      if (!selected) return '{"action":"silent"}'

      const reply = await ctx.experimental.generate.text({
        model: selected,
        prompt,
      })
      const text = typeof reply?.text === 'string' ? reply.text : '{"action":"silent"}'
      debugLog('judge reply', { text: text.slice(0, 200) })
      return text
    }

    const evaluateSession = async (sessionID: string, trigger: TriggerKind) => {
      if (inFlight.has(sessionID) || abortController.signal.aborted) return
      inFlight.add(sessionID)
      try {
        const prep = await sidecar.prepare({
          sessionId: sessionID,
          harness: 'opencode',
          trigger,
          cwd,
        })
        debugLog('prepare result', {
          sessionID,
          trigger,
          shouldJudge: prep?.shouldJudge,
          reason: prep?.reason,
        })
        if (!prep?.shouldJudge || !prep.judgePrompt) return

        const rawOutput = await runFastJudge(prep.judgePrompt)
        const recorded = await sidecar.recordVerdict({
          sessionId: sessionID,
          rawOutput,
          usedOctavoTools: prep.usedOctavoTools,
        })
        const delivery = recorded?.delivery
        debugLog('verdict recorded', {
          sessionID,
          action: recorded?.decision?.action,
          deliveredKind: delivery?.kind,
        })
        if (!delivery) return

        if (delivery.kind === 'toast') {
          emitToast(sessionID, delivery.text)
          return
        }

        void submitInterrupt(sessionID, delivery.text)
      } catch (err) {
        debugLog('evaluateSession error', {
          sessionID,
          error: err instanceof Error ? err.message : String(err),
        })
      } finally {
        inFlight.delete(sessionID)
      }
    }

    // `/atuin-irq [on|off|status]` server command
    const cmdReg = await ctx.command.transform(editor => {
      editor.add({
        name: 'atuin-irq',
        description: 'Toggle or inspect Atuin background interrupts ([on|off|status])',
        execute: async ({ sessionID, prompt }) => {
          const arg = (prompt?.text ?? '').trim().toLowerCase()
          const action: 'on' | 'off' | 'status' | null =
            arg === '' || arg === 'status'
              ? 'status'
              : arg === 'on' || arg === 'off'
                ? arg
                : null
          if (!action) {
            emitToast(sessionID, 'Usage: /atuin-irq [on|off|status]')
            return
          }
          const res = await sidecar.control({ sessionId: sessionID, action })
          const text = res?.text ?? 'Atuin Interrupt sidecar is unreachable.'
          if (action === 'off') pendingRetry.delete(sessionID)
          emitToast(sessionID, text.split('\n')[0] ?? text)
          try {
            await ctx.session.synthetic({ sessionID, text })
          } catch {
            // Synthetic notice is best-effort
          }
        },
      })
    })

    // Observe incoming user prompts without blocking or mutating, and kick off
    // background evaluation in parallel with the active turn.
    const promptHookReg = await ctx.session.hook('prompt', event => {
      const text = event.prompt?.text ?? ''
      if (!text || text.startsWith('[ATUIN INTERRUPT]')) return
      trackSession(event.sessionID)
      debugLog('prompt observed', { sessionID: event.sessionID, len: text.length })
      void sidecar
        .postEvent({
          sessionId: event.sessionID,
          harness: 'opencode',
          type: 'prompt',
          cwd,
          text,
          externalJudge: true,
        })
        .then(() => evaluateSession(event.sessionID, 'turn_complete'))
    })

    // Observe file edits and failing tool executions without blocking
    const beforeToolReg = await ctx.tool.hook('execute.before', event => {
      const filePath = extractFilePath(event.tool, event.input)
      if (!filePath) return
      trackSession(event.sessionID)
      void sidecar.postEvent({
        sessionId: event.sessionID,
        harness: 'opencode',
        type: 'tool_edit',
        cwd,
        filePath,
        externalJudge: true,
      })
    })

    const afterToolReg = await ctx.tool.hook('execute.after', event => {
      trackSession(event.sessionID)
      if (event.status === 'error') {
        const message = event.error?.message || 'Tool execution failed'
        void sidecar
          .postEvent({
            sessionId: event.sessionID,
            harness: 'opencode',
            type: 'tool_error',
            cwd,
            tool: event.tool,
            error: message,
            externalJudge: true,
          })
          .then(() => evaluateSession(event.sessionID, 'tool_error'))
        return
      }

      const shellFail = extractShellFailure(event.tool, event.result)
      if (shellFail) {
        const inputRec = asRecord(event.input)
        const cmd = typeof inputRec.command === 'string' ? inputRec.command : undefined
        void sidecar
          .postEvent({
            sessionId: event.sessionID,
            harness: 'opencode',
            type: 'tool_error',
            cwd,
            tool: event.tool,
            target: cmd,
            error: shellFail.error,
            externalJudge: true,
          })
          .then(() => evaluateSession(event.sessionID, 'tool_error'))
      }
    })

    // Subscribe to session lifecycle events for turn completion & retries
    void (async () => {
      try {
        for await (const event of ctx.event.subscribe({ signal: abortController.signal })) {
          const sessionID = extractSessionId(event.data)
          if (!sessionID) continue

          if (event.type === 'session.created') {
            trackSession(sessionID)
            void sidecar.postEvent({
              sessionId: sessionID,
              harness: 'opencode',
              type: 'session_start',
              cwd,
              externalJudge: true,
            })
            continue
          }

          if (event.type === 'session.execution.interrupted') {
            void sidecar.postEvent({
              sessionId: sessionID,
              harness: 'opencode',
              type: 'turn_complete',
              cwd,
              isAborted: true,
              externalJudge: true,
            })
            continue
          }

          if (event.type === 'session.execution.succeeded') {
            trackSession(sessionID)
            const retry = pendingRetry.get(sessionID)
            if (retry) {
              pendingRetry.delete(sessionID)
              void submitInterrupt(sessionID, retry)
            }
            void sidecar
              .postEvent({
                sessionId: sessionID,
                harness: 'opencode',
                type: 'turn_complete',
                cwd,
                isAborted: false,
                externalJudge: true,
              })
              .then(() => evaluateSession(sessionID, 'turn_complete'))
          }
        }
      } catch {
        // Subscription ended on unload
      }
    })()

    // Periodic 30s sweep for active sessions
    const pollTimer = setInterval(() => {
      for (const sessionID of trackedSessions) {
        void evaluateSession(sessionID, 'timer')
      }
    }, POLL_INTERVAL_MS)
    pollTimer.unref?.()

    return async () => {
      abortController.abort()
      clearInterval(pollTimer)
      await Promise.allSettled([
        rpcReg.dispose(),
        cmdReg.dispose(),
        promptHookReg.dispose(),
        beforeToolReg.dispose(),
        afterToolReg.dispose(),
      ])
    }
  },
})
