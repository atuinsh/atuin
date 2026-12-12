# Atuin Interrupt

Non-blocking background interrupts powered by local **Atuin Threads** (and shared **Atuin Hub / Octavo** org threads when enabled) + shell history, across **Claude Code**, **Antigravity (`agy`)**, **OpenCode v2**, and **Codex**.

- **Zero extra backend**: runs 100% locally on your machine using `atuin mcp` and your existing Claude / Antigravity / OpenCode / Codex subscription.
- **Never blocks a turn or tool call**: context collection and background evaluation always run asynchronously off the critical path.
- **Silence-by-default (90%+ silent)**: only surfaces concrete, verifiable prior work (e.g. a teammate's Hub thread solving the same problem, a prior fix for the exact error you just hit, or an active collision) with exact thread IDs and timestamps.
- **Shared local sidecar**: one lightweight Unix domain socket daemon (`~/.atuin/interrupt-sidecar.sock`, mode `0600`, zero TCP ports / zero HTTP server) powers Antigravity, OpenCode, and Codex, sharing `core/` logic (rolling context, dedupe, cooldown, decision parsing, prompt formatting) with Claude Code.

---

## Quickstart (30 seconds)

Prerequisites:
- `atuin` (`>= 18.x`) with `atuin mcp` working (`atuin mcp --help`)
- `bun` (used to run the shared local sidecar daemon for Antigravity, OpenCode, and Codex)
- `node` (`>= 20`) for zero-dependency Antigravity and Codex hook/control shims

From `atuin/integrations/atuin-interrupt/`:

```bash
# Preview what the installer will configure
node ./scripts/install.mjs --all --dry-run

# Install shared sidecar symlink (~/.local/bin/atuin-interrupt-sidecar),
# Antigravity plugin, OpenCode v2 plugin, and Codex lifecycle hooks:
node ./scripts/install.mjs --all
```

Or set up each harness individually:

### 1. Claude Code (Mods API)

Claude Code runs the native Mods API plugin directly (no sidecar required — spawns a background Haiku subagent via `$.agent.spawn` with read-only Atuin MCP access):

```bash
claude --plugin-dir /path/to/mono/atuin/integrations/atuin-interrupt

# Optional shell alias:
alias claude-irq='claude --plugin-dir /path/to/mono/atuin/integrations/atuin-interrupt'
```

Inside Claude Code, control it with:
- `/atuin-irq status` — show state, evaluation counts, cooldown, and rolling context
- `/atuin-irq off` — instant kill switch (clears retry buffer too)
- `/atuin-irq on` — re-enable

### 2. Antigravity (`agy` CLI & App)

```bash
# 1) Expose the shared sidecar binary on PATH (~/.local/bin/atuin-interrupt-sidecar)
node ./scripts/install.mjs --sidecar

# 2) Install the native Antigravity plugin
agy plugin install /path/to/mono/atuin/integrations/atuin-interrupt/agy
```

How delivery works in Antigravity:
- **Antigravity App** (managed sidecar): pushes high-signal interrupts proactively into your conversation via `agentapi send-message` (waking the conversation even between turns).
- **Antigravity CLI** (standalone): auto-starts the shared sidecar on `SessionStart` and injects ready high-signal `interrupt`s non-blockingly on the next `PreInvocation` (or `Stop` continuation with single-shot loop guard). Medium-signal `toast`s are intentionally skipped on Antigravity CLI so they never invalidate the model's prompt prefix cache mid-turn.

Inside Antigravity, use the `/atuin-irq` skill (`status`, `off`, `on`), or run from any shell:

```bash
atuin-interrupt-sidecar status
atuin-interrupt-sidecar off
atuin-interrupt-sidecar on
atuin-interrupt-sidecar stop
```

### 3. OpenCode v2 (`>= 2.4`)

```bash
# Registers the shared sidecar link and adds ./opencode to ~/.config/opencode/opencode.json
node ./scripts/install.mjs --sidecar --opencode
```

Or add it manually to `~/.config/opencode/opencode.json` (or a workspace `opencode.json`):

```json
{
  "plugins": [
    "/path/to/mono/atuin/integrations/atuin-interrupt/opencode"
  ]
}
```

How OpenCode works:
- Uses the shared local sidecar for rolling context, persistent `atuin mcp` retrieval, dedupe, and cooldown.
- Runs the fast judge natively via OpenCode's `ctx.experimental.generate.text` (auto-selecting a fast Haiku/Flash/Mini model from your configured providers — billed to your existing OpenCode setup).
- Delivers medium-signal FYIs as non-blocking TUI toasts (via plugin RPC) and high-signal interrupts via `ctx.session.prompt({ delivery: "queue" })` (with automatic retry on interruption).
- Control with `/atuin-irq [on|off|status]` in the OpenCode TUI or `atuin-interrupt-sidecar status|off|on`.

### 4. Codex CLI (`>= 0.160`)

```bash
# Registers the shared sidecar link, appends lifecycle hooks to ~/.codex/hooks.json
# (preserving existing hooks such as `atuin hook codex`), and trusts them in ~/.codex/config.toml:
node ./scripts/install.mjs --sidecar --codex
```

How delivery works in Codex:
- Registers 5 lightweight lifecycle hooks (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`) pointing at `codex/bin/hook.mjs` and records their SHA-256 trust hashes under `[hooks.state."..."]` in `$CODEX_HOME/config.toml` (defaults to `~/.codex`).
- `SessionStart` and `UserPromptSubmit` auto-start the shared sidecar and enqueue non-blocking background evaluation.
- Ready high-signal `interrupt`s are drained and injected non-blockingly via `hookSpecificOutput.additionalContext` on `UserPromptSubmit`, `PreToolUse`, or `PostToolUse`, or via single-shot `Stop` continuation (`{"decision":"block","reason":...}`, strictly guarded by `stop_hook_active` so it never loops).
- Medium-signal `toast`s are intentionally skipped on Codex (no out-of-band UI toast hook surface) so prompt prefix caching is never invalidated mid-turn by low/medium-signal noise.
- Control from any shell with `atuin-interrupt-sidecar status|off|on` (or `node ./codex/bin/ctl.mjs status|off|on`).

Codex-specific notes & caveats:
- **Hook trust (`>= 0.160`)**: Codex only runs hooks whose SHA-256 hash is trusted in `config.toml` keyed by `<realCodexHome>/hooks.json:<event>:<group>:<handler>`. The installer appends Atuin Interrupt's hooks last (leaving pre-existing hooks like `atuin hook codex` at their original indices) and keeps them in place on reinstall. If you manually reorder hooks in `hooks.json`, re-run `node ./scripts/install.mjs --codex` to refresh trust hashes.
- **No proactive between-turn push**: Codex hooks run at lifecycle boundaries (`UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`), so if a single-turn answer with no tool calls completes before the background judge finishes, the interrupt is delivered cleanly on the next `UserPromptSubmit`.
- **Recursion safety**: Every judge subprocess sets `ATUIN_INTERRUPT_EVALUATOR=1` (short-circuiting `codex/bin/hook.mjs` immediately with `{}`), and the `codex` judge backend also passes `--disable hooks`.

---

## Architecture

```mermaid
flowchart LR
  subgraph Core["Shared Pure Core (core/)"]
    C1["Rolling RecentContext"]
    C2["Dedupe, Cooldown & Kill Switch"]
    C3["Judge Prompts, Parser & Formatter"]
  end

  subgraph Sidecar["Shared Local Sidecar (sidecar/ + scripts/)"]
    S1["Unix Socket NDJSON IPC (0600, no HTTP/TCP)"]
    S2["Persistent stdio atuin mcp Client"]
    S3["Candidate Retrieval + Tail Fetch"]
    S4["Multi-Session Engine + 30s Sweep"]
  end

  Core --> CC["Claude Code Mod (hooks/register.ts)\n$.agent.spawn(haiku) + $.prompt.submit / $.ui.toast"]
  Core --> Sidecar
  S2 --> MCP["atuin mcp\n(Local Threads + Hub/Octavo Org Threads + Shell History)"]
  Sidecar <--> AGY["Antigravity Plugin (agy/)\nLifecycle Hooks + agentapi push + /atuin-irq skill"]
  Sidecar <--> OC["OpenCode v2 Plugin (opencode/)\nctx.experimental.generate.text + queued prompt + TUI toast"]
  Sidecar <--> CX["Codex Adapter (codex/)\nhooks.json + config.toml trust + additionalContext / Stop guard"]
```

### Delivery Actions

Every background evaluation returns strict JSON:
`{ action: "silent" | "toast" | "interrupt", threadId?, author?, orgSlug?, harness?, timestamp?, summary?, inspectTool? }`

- **`silent` (90%+ of runs)**: does nothing. Also skips the LLM judge entirely (0 tokens) when Atuin retrieval finds no unseen candidate threads or history.
- **`toast`** (medium signal): non-intrusive FYI that never burns a main agent turn.
- **`interrupt`** (high signal): concise 2–3 line grounded pointer:
  ```text
  [ATUIN INTERRUPT] Relevant prior context found:
  - Thread <id> (<author> via <harness>, org:<slug>, <timestamp>): <1-line verbatim takeaway>
  Inspect with `get_thread(thread_id="<id>")` if useful; ignore if not relevant.
  ```
  (Uses `atuin_threads_read(session_id="<id>")` automatically when running in local-only Atuin mode without Hub/Octavo.)

### Guardrails

- **Deduplication**: `seenThreadIds` guarantees the same thread is never surfaced twice in a session.
- **Self-exclusion**: ignores the active session/conversation ID.
- **Cooldown**: 4-minute cooldown between `interrupt` deliveries (medium-signal `toast`s are unaffected).
- **Zero recursion**: every judge subprocess spawned by the sidecar sets `ATUIN_INTERRUPT_EVALUATOR=1`, causing all hooks/plugins to short-circuit immediately.
- **Local-only security**: sidecar communicates exclusively over a `0600` owner-only Unix domain socket (`~/.atuin/interrupt-sidecar.sock`) — no HTTP server and no listening TCP ports.

---

## Configuration (Environment Variables)

| Variable | Default | Purpose |
| --- | --- | --- |
| `ATUIN_INTERRUPT_JUDGE` | `auto` (`agy` / `claude` / `opencode` / `codex` per harness) | Override the sidecar's internal fast-judge backend |
| `ATUIN_INTERRUPT_CODEX_MODEL` | `gpt-6-luna` | Override the Codex judge model name |
| `ATUIN_INTERRUPT_MODEL` | Harness fast default (`gemini-4-hydrogen-low` / `haiku` / `gpt-6-luna`) | Override the judge model name |
| `ATUIN_INTERRUPT_SOCKET` | `~/.atuin/interrupt-sidecar.sock` | Custom Unix domain socket path (great for isolated testing) |
| `ATUIN_INTERRUPT_DEBUG` | unset | Set to `1` to emit debug traces from the OpenCode plugin |

---

## Development & Testing

```bash
# 1) Validate & test the Claude Code mod
claude plugin validate .
claude plugin test .

# 2) Validate the Antigravity plugin (strict mode)
agy plugin validate --strict ./agy

# 3) Run shared sidecar, Antigravity hook, OpenCode, Codex, installer, and benchmark integrity tests
bun test ./sidecar/sidecar.spec.ts ./opencode/opencode.spec.ts ./codex/codex.spec.ts ./bench/bench.spec.ts

# 4) Run the full live benchmark (22-case Retrieval+Judge + 30-task Adversarial A/B with cost & latency)
bun ./bench/run.ts --all --concurrency 5 --judge-backend claude --out ./bench/BENCHMARK_RESULTS.md
```

See [bench/BENCHMARK_RESULTS.md](./bench/BENCHMARK_RESULTS.md) for the latest measured Precision/Recall/Noise and Baseline-vs-Interrupt A/B numbers.

## Troubleshooting

- **Sidecar not starting?** Verify `bun` is installed (`~/.bun/bin/bun` or on `PATH`) and run `atuin-interrupt-sidecar status` or `atuin-interrupt-sidecar start` to inspect stderr.
- **No Hub/teammate threads found?** Verify `atuin mcp` has Octavo/Hub configured (`list_orgs` returns your org slug). The sidecar automatically falls back to local `atuin_threads_search` when Hub is not configured.
- **Want to reset everything?** Run `atuin-interrupt-sidecar stop` and `node ./scripts/install.mjs --all --uninstall`.
