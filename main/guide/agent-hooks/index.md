# AI Agent Hooks

Atuin can capture commands run by AI coding agents (like Claude Code, Codex, Copilot, Grok Build, Hermes Agent, Kiro CLI, opencode, pi, and omp) alongside your regular shell history. Atuin tags each command with the agent that ran it, so you can filter your history by author.

## Quick Start

Install hooks for your agents:

```
atuin setup --only --agent-history
```

This installs hooks for every coding agent that setup finds on this machine. An agent counts when its program is on your `PATH` or it has sessions here. To pick the agents, name them with `--agents`, as `atuin setup --only --agent-history --agents codex,claude-code`; the setup screen lists them under Connected agents, each of which gets its hooks and Atuin's [MCP server](https://docs.atuin.sh/latest/ai/mcp/index.md). Amp, Kiro, opencode, pi and omp load hooks only as they start, so setup tells you to restart them. `atuin setup` without `--only` offers the same, among its other choices.

That's it. Commands your agents run will now appear in your Atuin history, tagged with the agent's name.

To take the hooks out again, run `atuin setup --only --no-agent-history`, or name the agents with `--agents`. On the setup screen, clear an agent under Connected agents, or clear Shell history beneath it. Setup leaves the rest of each agent's config as it is.

To let your agents search your history too, connect them to Atuin's [MCP server](https://docs.atuin.sh/latest/ai/mcp/index.md) with `atuin setup --only --mcp`.

## How It Works

AI coding agents support hook systems that notify external tools when they're about to run a shell command and when the command finishes. Atuin uses these hooks to record each command as a history entry, just like commands you type yourself.

When setup installs an agent's hooks, it writes the agent's config file or extension to register Atuin as a hook handler:

| Agent        | Config file / extension                                                                                                      |
| ------------ | ---------------------------------------------------------------------------------------------------------------------------- |
| Amp          | `~/.config/amp/plugins/atuin.ts`                                                                                             |
| Claude Code  | `~/.claude/settings.json`                                                                                                    |
| Codex        | `$CODEX_HOME/hooks.json` (by default `~/.codex/hooks.json`), trusted in `$CODEX_HOME/config.toml`                            |
| Copilot      | `$COPILOT_HOME/hooks/atuin.json` (by default `~/.copilot/hooks/atuin.json`)                                                  |
| Grok Build   | `$GROK_HOME/hooks/atuin.json` (by default `~/.grok/hooks/atuin.json`)                                                        |
| Hermes Agent | `plugins/atuin/` in the Hermes home that `hermes` uses (by default `~/.hermes/plugins/atuin/`), enabled in its `config.yaml` |
| Kiro CLI     | `$KIRO_HOME/hooks/atuin.json` (by default `~/.kiro/hooks/atuin.json`)                                                        |
| opencode     | `~/.config/opencode/plugins/atuin.ts`                                                                                        |
| pi           | `~/.pi/agent/extensions/atuin.ts`                                                                                            |
| omp          | `~/.omp/agent/extensions/atuin.ts`                                                                                           |

The hook lifecycle:

1. **PreToolUse** -- the agent is about to run a Bash command. Atuin records the command, working directory, and timestamp (same as `history start`).
1. **PostToolUse / PostToolUseFailure** -- the command finished. Atuin records the exit code and duration (same as `history end`).

Atuin only captures shell tool invocations (`Bash`, Kiro's `execute_bash`, or Hermes's `terminal`). It ignores other tool types (file writes, web fetches, etc.).

Agents that load extensions rather than shelling out to a hook command -- opencode, pi and omp -- call `atuin history start` and `atuin history end` directly instead, but record the same thing. Hermes loads a plugin too, which passes Hermes's own events to `atuin hook hermes`.

## Filtering by Author

By default, Atuin's interactive search shows only your own commands. Agent-run commands are hidden so they don't clutter your history.

Today this default is built into the search UI rather than configurable via `config.toml`. Interactive search uses the equivalent of:

- `$all-user` — any entry that's **not** agent-run

For explicit author filtering, use the CLI `atuin search --author ...` flag. Special values:

| Value        | Meaning                            |
| ------------ | ---------------------------------- |
| `$all-user`  | Any entry that's **not** agent-run |
| `$all-agent` | Any agent-run entry                |

You can also use literal author names:

```
# Show only your own commands and Claude Code commands
atuin search --author '$all-user' --author 'claude-code' -- ''
```

```
# Show everything (no filtering)
atuin search -- ''
```

```
# Show only agent commands
atuin search --author '$all-agent' -- ''
```

Currently recognized agent names are: `amp`, `claude-code`, `codex`, `copilot`, `grok`, `hermes`, `kiro`, `omp`, `opencode`, and `pi`.

## Supported Agents

For support tiers, see [Supported platforms](https://docs.atuin.sh/latest/support/index.md).

`atuin setup --only --agent-history` installs the hooks of each of these agents that it finds. The sections below say what the install writes for each one.

### Amp

The install writes Atuin's plugin to `~/.config/amp/plugins/atuin.ts`, or to `$XDG_CONFIG_HOME/amp/plugins/atuin.ts` if you have set `XDG_CONFIG_HOME`. Then restart Amp.

The plugin captures Amp's sessions as [threads](https://docs.atuin.sh/latest/ai/threads/#amp). The commands that Amp runs don't reach your shell history.

### Claude Code

The install adds hook entries to `~/.claude/settings.json`. Claude Code calls `atuin hook claude-code` on each Bash tool use matching `^Bash$`, passing the event as JSON on `stdin`.

### Codex

The install adds hook entries to `$CODEX_HOME/hooks.json` (by default `~/.codex/hooks.json`). Codex calls `atuin hook codex` on each Bash tool use matching `^Bash$`.

Codex 0.160 and later only run hooks you have trusted, so the install also records Atuin's hooks as trusted in `$CODEX_HOME/config.toml` (`[hooks.state]` entries). It trusts only Atuin's own hooks, as installed, and leaves your other hooks and settings as they are. If you installed the hooks with an earlier version of Atuin, run `atuin setup --only --agent-history` again to trust them.

### Copilot

The install writes Atuin's hooks to `$COPILOT_HOME/hooks/atuin.json` (by default `~/.copilot/hooks/atuin.json`), a file of their own, so your other hooks are untouched. Copilot calls `atuin hook copilot` on each shell command, with the same event Claude Code sends.

Copilot doesn't tell the hook which call a command belongs to, so Atuin matches a command's start with its end by the session and the command text. Two identical commands running at the same time in one session are recorded as one.

### Grok Build

The install writes hook entries to `$GROK_HOME/hooks/atuin.json` (by default `~/.grok/hooks/atuin.json`). Grok Build maps the `^Bash$` matcher to its `run_terminal_command` shell tool and calls `atuin hook grok`, passing the event as JSON on `stdin`.

Grok Build also runs hooks from `~/.claude/settings.json` when Claude compatibility is enabled. Inside a Grok Build session, Atuin attributes inherited `atuin hook claude-code` events to `grok`, and skips them when native `grok` hooks are installed too so commands aren't recorded twice.

### Hermes Agent

The install writes Atuin's plugin to `plugins/atuin/` in the Hermes home that `hermes` uses (by default `~/.hermes/plugins/atuin/`) and runs `hermes plugins enable atuin`, which turns the plugin on in `config.yaml` and loads it into a running Hermes gateway, so nothing needs a restart. If `hermes` isn't on your `PATH`, or the command fails, the install says so and prints the command to run yourself.

The plugin records each command Hermes's `terminal` tool runs, with author `hermes`. Hermes runs plugins in its gateway, not in your shell, which is why the plugin calls Atuin by the full path of the `atuin` that installed it (if you move Atuin, run `atuin setup --only --agent-history` again), and looks up the directory each command runs in, following the agent's `cd`s. For the same reason, the install writes into the plugin the `ATUIN_*` settings in your shell that say where Atuin's config and data are: those ending in `_HOME`, `_DIR` or `_PATH`, such as `ATUIN_HOME` or `ATUIN_CONFIG_DIR`, and nothing else. If you change one, run the install again.

Each Hermes profile is a home of its own, with its own plugins. The install picks the home as `hermes` does: `HERMES_HOME` if you have set it to a profile's directory, else the profile that `hermes profile use` made active, else `~/.hermes` (or the `HERMES_HOME` you set). To record another profile's commands, install into it too:

```
HERMES_HOME=~/.hermes/profiles/work atuin setup --only --agent-history --agents hermes
```

Atuin records a command Hermes refused to run (blocked, or waiting for your approval) with the exit code `-1`. It doesn't record a command started in the background, nor one Hermes moved to the background after it ran too long, since neither reports an exit code.

### Kiro CLI

The install writes Atuin's hooks to `$KIRO_HOME/hooks/atuin.json` (by default `~/.kiro/hooks/atuin.json`), a file of their own, so your other hooks are untouched. Kiro calls `atuin hook kiro` before and after each `execute_bash` command (`execute_pwsh` on Windows), with the same event Claude Code sends. These hooks run under the V3 engine of Kiro CLI; on Kiro CLI 2.x, where the classic engine is still the default, run `kiro-cli --v3 chat` or set `chat.agentEngine` to `v3`.

Kiro loads hooks when a session starts, so restart any Kiro already running. Hooks in your home directory run in every workspace; a hook file in a project's `.kiro/hooks` only runs once you have trusted that workspace, which is why the install writes to your home.

Like Copilot, Kiro doesn't tell the hook which call a command belongs to, so Atuin matches a command's start with its end by the session and the command text. A command Kiro runs in the background isn't recorded, since Kiro reports it as done as soon as it starts. When Kiro reports a command that never ran (one whose permission was denied, say), it gives the exit code `-1`, and Atuin records that.

### opencode

The install writes Atuin's plugin to `~/.config/opencode/plugins/atuin.ts`, or to `$XDG_CONFIG_HOME/opencode/plugins/atuin.ts` if you have set `XDG_CONFIG_HOME`.

Then restart opencode. The plugin records every shell tool command with author `opencode`, using the tool's description as the entry's intent when opencode supplies one.

opencode 1.x and 2.x load plugins differently, so the install writes the plugin for the opencode it finds (`opencode --version`). After upgrading to opencode 2, run `atuin setup --only --agent-history` again.

A few details are worth knowing:

- Commands you deny at the permission prompt aren't recorded. With opencode 2, a command is recorded once it has finished, so its time is when it ended, and its duration includes any wait at the permission prompt. A command that timed out is recorded with exit code 124, and one left running in the background isn't recorded.
- Commands you run yourself in opencode -- with the `!command` prompt prefix or in a terminal pane -- aren't recorded either, since opencode didn't run them. Use Atuin's own shell integration for those.

### pi

The install writes Atuin's extension to `~/.pi/agent/extensions/atuin.ts`.

Then restart pi or run `/reload`. The extension listens to pi's tool events and records every `bash` tool command with author `pi` by calling `atuin history start` before execution and `atuin history end` afterward. Because it observes events rather than registering its own `bash` tool, it works alongside other extensions that replace pi's bash tool (such as sandboxes or RTK implementations).

### omp

omp, or oh-my-pi, is a fork of pi. The install writes the same extension as pi's to `~/.omp/agent/extensions/atuin.ts`.

Then restart omp. The extension records every `bash` tool command with author `omp`.

## Verifying Installation

After installing hooks and restarting your agent, run a command through the agent and then check your history:

```
# Show all history including agent commands
atuin search --author '' -- ''

# Show only agent commands
atuin search --author '$all-agent' -- ''
```

You can also check the agent's config file directly to confirm the hooks are registered:

```
# Amp
ls ~/.config/amp/plugins/atuin.ts

# Claude Code
cat ~/.claude/settings.json | grep atuin

# Codex
cat ~/.codex/hooks.json | grep atuin

# Hermes Agent
hermes plugins list

# Kiro CLI
cat ~/.kiro/hooks/atuin.json

# opencode
ls ~/.config/opencode/plugins/atuin.ts

# pi
ls ~/.pi/agent/extensions/atuin.ts

# omp
ls ~/.omp/agent/extensions/atuin.ts
```

## Re-installing

Running `atuin setup --only --agent-history` again is safe. Hooks that are already installed are left as they are.

For opencode, pi and omp, reinstalling will also skip if the installed extension already matches the one for your agent's version. For Hermes, it rewrites the plugin only if it has changed, and runs `hermes plugins enable atuin` again either way.
