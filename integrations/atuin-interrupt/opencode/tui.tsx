/**
 * OpenCode v2 TUI plugin for Atuin Interrupt.
 *
 * Displays non-blocking Atuin FYI toasts emitted by the server plugin and
 * exposes `/atuin-irq [on|off|status]` in the TUI slash-command palette.
 */

import { Plugin } from '@opencode/plugin/tui'

import { AtuinInterruptRpc } from './rpc'

export default Plugin.define({
  id: 'atuin-interrupt.tui',
  setup(context) {
    const rpc = context.client.rpc(AtuinInterruptRpc)

    const unsubToast = rpc.events.on('toast', event => {
      const text = typeof event?.data?.text === 'string' ? event.data.text : ''
      if (!text) return
      context.ui.toast.show({
        title: 'Atuin',
        message: text,
        variant: 'info',
        duration: 6000,
      })
    })

    context.keymap.layer(() => ({
      mode: 'global',
      priority: 10,
      commands: [
        {
          id: 'atuin-interrupt.irq',
          title: 'Atuin background interrupts (on|off|status)',
          group: 'Atuin',
          palette: true,
          slash: { name: 'atuin-irq', arguments: true },
          run: async input => {
            const raw = (typeof input === 'string' ? input : '').trim().toLowerCase()
            const action: 'on' | 'off' | 'status' | null =
              raw === '' || raw === 'status'
                ? 'status'
                : raw === 'on' || raw === 'off'
                  ? raw
                  : null
            if (!action) {
              context.ui.toast.show({
                title: 'Atuin',
                message: 'Usage: /atuin-irq [on|off|status]',
                variant: 'warning',
              })
              return
            }

            const route = context.ui.router.current()
            const sessionID = route?.type === 'session' ? route.sessionID : undefined
            try {
              const res = (await rpc.control({
                action,
                ...(sessionID ? { sessionID } : {}),
              })) as { enabled: boolean; text: string }
              context.ui.toast.show({
                title: 'Atuin Interrupt',
                message: res.text,
                variant: res.enabled ? 'success' : 'info',
                duration: 6000,
              })
            } catch {
              context.ui.toast.show({
                title: 'Atuin Interrupt',
                message: 'Could not reach Atuin Interrupt server plugin.',
                variant: 'error',
              })
            }
          },
        },
      ],
    }))

    return () => {
      unsubToast()
    }
  },
})
