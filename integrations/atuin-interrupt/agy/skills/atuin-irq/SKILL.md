---
name: atuin-irq
description: Toggle or inspect Atuin background interrupts (on, off, status) for the current Antigravity conversation.
---

# `/atuin-irq`

Control or inspect the shared Atuin Interrupt sidecar for the current Antigravity session.

## Procedure

Run the bundled control script with the user's requested action (`status`, `on`, or `off`, defaulting to `status` if none was given):

```bash
node "${PLUGIN_ROOT:-.}/bin/ctl.mjs" <on|off|status> --session "${ANTIGRAVITY_CONVERSATION_ID:-}"
```

If `PLUGIN_ROOT` is not set in the shell, invoke `atuin-interrupt-sidecar <on|off|status> --session "${ANTIGRAVITY_CONVERSATION_ID:-}"` directly.

Report the command's stdout concisely to the user without making further changes.
