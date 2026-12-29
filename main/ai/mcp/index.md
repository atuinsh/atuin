# Atuin MCP server

Atuin's [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) server lets a connected agent search and read conversations recorded by [Atuin Threads](https://docs.atuin.sh/latest/ai/threads/index.md). For example, Claude Code can look up which tests Codex ran and what they returned without leaving your current conversation.

Your agent can also search shell history, check a command's exit code and read saved output if you enabled [output capture](https://docs.atuin.sh/latest/guide/output-capture/index.md).

Searching and reading history, output and threads is read-only. You can also let [live threads exchange messages](#messaging-live-threads) on this machine. The optional [feedback tool](#atuin_submit_feedback) sends a message to the Atuin team.

## Quick start

If you [set up Threads](https://docs.atuin.sh/latest/ai/getting-started/index.md), restart your agent to load the MCP server. Otherwise, run `atuin threads setup` to enable [Threads](https://docs.atuin.sh/latest/ai/threads/index.md) and register local MCP for every detected supported agent. Builds that include the [Atuin mod](https://docs.atuin.sh/latest/ai/threads/#the-atuin-mod) install it where supported. Setup offers to import new local conversations. Use `atuin threads setup claude-code` to limit MCP, the mod and import to Claude Code. Ongoing capture covers all supported agents. MCP can read threads across agents, shell history and saved command output.

With redirected input or output, setup skips import. Pass `--yes` to include local conversations without prompting. [Existing sync and upload settings](https://docs.atuin.sh/latest/ai/threads/#import-and-sync-choices) apply either way.

### Register MCP without setting up Threads

To register MCP on its own, run

```
atuin setup --only --mcp
```

This registers the MCP server with every coding agent that setup finds on this machine, such as Amp, Antigravity (`agy`), Claude Code, Codex, GitHub Copilot CLI (`copilot`), Grok Build (`grok`), Hermes Agent (`hermes`), Kimi Code (`kimi`), Kiro CLI, Mistral Vibe (`vibe`), opencode, pi and oh-my-pi (`omp`). An agent counts when its program is in your `PATH` or it has sessions here. To connect only some, name them with `--agents`, as `atuin setup --only --mcp --agents claude-code`.

Then restart the agents you connected. They can now search your shell history.

To let them read and search what your commands printed, and your past [threads](https://docs.atuin.sh/latest/ai/threads/index.md) with other agents, turn those on too, along with the [daemon](https://docs.atuin.sh/latest/reference/daemon/index.md) they need:

```
atuin setup --only --output-capture --threads --daemon
```

To check it worked, ask the agent *"What's the last command I ran that failed?"*

Setup registers the server for your user, so it works in every project, and it uses the full path to `atuin`, so the agent doesn't need it in its `PATH`. Running it again is safe, and updates the path if `atuin` has moved.

To disconnect your agents, run `atuin setup --only --no-mcp`, or clear them under Connected agents on the setup screen. Setup takes the server out of Hermes with `hermes config unset mcp_servers.atuin`. If `hermes` isn't in your `PATH`, or is too old to have `config unset`, setup tells you to remove `mcp_servers.atuin` from Hermes's `config.yaml` yourself.

### Hermes Agent

Setup adds the server to the `config.yaml` of the Hermes home that `hermes` uses. By default, that's `~/.hermes/config.yaml`, or the active profile's. A running Hermes gateway picks the server up within about a minute, with no restart. Check it with `hermes mcp list`. Hermes names the tools `mcp__atuin__atuin_history` and so on.

Each profile has its own `config.yaml`. To add the server to another profile, run setup with `HERMES_HOME` set to the profile's directory:

```
HERMES_HOME=~/.hermes/profiles/work atuin setup --only --mcp --agents hermes
```

Hermes gives an MCP server only a few of its environment variables (`PATH`, `HOME`, `XDG_*` and some others), never `ATUIN_*` ones. To make up for that, setup copies the `ATUIN_*` settings in your shell that say where Atuin's config and data are into the server's `env`: those ending in `_HOME`, `_DIR` or `_PATH`, such as `ATUIN_HOME`, `ATUIN_CONFIG_DIR` or `ATUIN_DB_PATH`. It copies nothing else, so no secret reaches Hermes's config. Run `atuin setup --only --mcp` again after you change one. If your config's paths use other variables, such as `$HISTDIR`, add them to its `env` yourself, or it reads the default Atuin data:

```
hermes config set mcp_servers.atuin.env '{"ATUIN_CONFIG_DIR": "/path/to/config"}'
```

### Kimi Code

Run `atuin threads setup kimi` to connect Kimi Code. Setup adds Atuin to `mcpServers` in `$KIMI_CODE_HOME/mcp.json`, which defaults to `~/.kimi-code/mcp.json`. It keeps your other servers and any existing Atuin registration. Restart Kimi Code to load the change.

## Reconsider past work

The `reconsider` skill uses [Atuin Threads](https://docs.atuin.sh/latest/ai/threads/index.md) to find decisions worth revisiting. For example, one team may have solved the problem that blocked another team's migration.

After [connecting your agent and enabling Threads](#quick-start), run the [skills CLI](https://github.com/vercel-labs/skills) in your project and select the agents your team uses.

```
npx skills add atuinsh/atuin --skill reconsider
```

Commit the installed skill, agent links and `skills-lock.json` so teammates get the same instructions when they pull. Each teammate connects their own agent to Atuin. Installing the skill doesn't grant access to other people's threads.

Try `$reconsider` in Codex or `/reconsider` in Claude Code. By default, the agent reviews the past 14 days and suggests up to three opportunities without editing code.

Broad reviews can take time and use many tokens. When available, the agent sends different areas to independent subagents, then asks fresh reviewers to challenge the strongest findings. Ask for a quick scan to limit the work.

- *Run a weekly review.* Start with the last seven days and follow older leads.
- *Reconsider with this new model.* Revisit blockers across all available history, or specify a date range.
- *Reconsider my threads from last month.* Limit the review to your own work.
- *Prove the first suggestion on an isolated snapshot.* Test the proposed change against the current implementation.

## Setting it up by hand

The server runs over stdio: your agent starts it when it needs it, so there's nothing to keep running. Every agent just needs to run this command:

```
atuin mcp
```

Setup registers this command with the coding agents listed in [Quick start](#quick-start). To connect one of them, name it with `--agents`. For example, `atuin setup --only --mcp --agents codex` connects Codex. Add the server to the editors and desktop apps below yourself.

Editors and desktop apps often don't get your shell's `PATH`. If one can't find `atuin`, replace `atuin` below with the full path that `which atuin` prints.

### Cursor

Add it to `~/.cursor/mcp.json`:

```
{
  "mcpServers": {
    "atuin": {
      "command": "atuin",
      "args": ["mcp"]
    }
  }
}
```

### VS Code (GitHub Copilot)

```
code --add-mcp '{"name":"atuin","command":"atuin","args":["mcp"]}'
```

### Gemini CLI

```
gemini mcp add --scope user atuin atuin mcp
```

### Claude Desktop

Open **Settings → Developer → Edit Config**, and add the server to `claude_desktop_config.json`. Claude Desktop doesn't get your shell's `PATH`, so use the full path from `which atuin`:

```
{
  "mcpServers": {
    "atuin": {
      "command": "/full/path/to/atuin",
      "args": ["mcp"]
    }
  }
}
```

Then quit and reopen Claude Desktop.

### Zed

Add it to Zed's `settings.json`:

```
{
  "context_servers": {
    "atuin": {
      "command": "atuin",
      "args": ["mcp"]
    }
  }
}
```

### Windsurf

Add it to `~/.codeium/windsurf/mcp_config.json`:

```
{
  "mcpServers": {
    "atuin": {
      "command": "atuin",
      "args": ["mcp"]
    }
  }
}
```

### Anything else

Most MCP clients take a config like Cursor's above: a server named `atuin` that runs the command `atuin` with the argument `mcp`.

## Tools

### `atuin_history`

Searches your shell history. Commands containing every search term come first, and the rest of the page is filled with fuzzy matches (the same matching as the search TUI), marked as such. Each result includes the command, when and where it ran, its exit code, and its duration, along with a history ID that can be passed to `atuin_output`.

Searches can be narrowed down in a few ways:

- **Filter mode**: the same scopes as [interactive search](https://docs.atuin.sh/latest/guide/advanced-usage/index.md) — `global` (the default), `host`, `directory`, `workspace`, or `session`. The `directory` and `workspace` scopes are relative to the directory your MCP client launched the server in, which for most editors is your project directory.
- **Failed commands only**: return only commands that exited with a non-zero exit code.
- **Author**: filter to commands you ran yourself, commands run by AI agents, or commands run by one specific agent. See [AI Agent Hooks](https://docs.atuin.sh/latest/guide/agent-hooks/index.md) for how Atuin records agent-run commands.

History search reads the Atuin database directly, so it works without any extra setup.

Session scope

The `session` filter mode only works when the MCP server is launched from inside an Atuin-enabled shell session. Clients like editors usually launch it outside of one, in which case the other filter modes still work as normal.

### `atuin_output`

Fetches the captured terminal output of a previous command, identified by a history ID from `atuin_history` results. The agent can fetch specific line ranges, so it doesn't need to read a huge log to find the error at the end.

Output capture requires the [daemon](https://docs.atuin.sh/latest/reference/daemon/index.md) and [pty-proxy](https://docs.atuin.sh/latest/reference/pty-proxy/index.md) to be running — see [Capturing Command Output](https://docs.atuin.sh/latest/guide/output-capture/index.md) for setup. Without them, the tool responds with an error explaining that no output is available.

### `atuin_output_search`

Searches the captured output of every command, for when the agent knows *what* was printed but not *which* command printed it — an error message, a version string, a hostname. It's the same search as `atuin output search`, with each term in place of an argument: terms are matched as whole words and all of them must appear, and the words of one term must appear together, in that order.

Each result gives the command and its history metadata, followed by the output lines around each match with their line numbers, so the agent can pass the history ID and a line range to `atuin_output` to read more.

Like `atuin_output`, this needs output capture set up and the daemon running.

### `atuin_threads_search`, `atuin_threads_list` and `atuin_threads_read`

Search, list and read your [threads](https://docs.atuin.sh/latest/ai/threads/index.md): the sessions of your coding agents (Claude Code, Codex, Copilot, Hermes Agent, Kimi Code, Kiro CLI, Mistral Vibe, opencode and pi) that Atuin has captured. An agent can pick up where another left off, or check what was decided last time, without you explaining it again.

These need thread capture, which `atuin setup --only --threads --daemon` turns on.

If you've configured remote thread search, `atuin mcp` forwards calls to the remote server, including the agent's arguments. Turning off feedback doesn't stop these calls.

### Messaging live threads

Claude Code and Codex can exchange messages while both agents are working. For example, ask Codex to check with the agent writing a migration before it changes the API. The two agents can use different directories or work in the same checkout.

Messaging is off by default. To try it, set up the [daemon](https://docs.atuin.sh/latest/reference/daemon/index.md), [agent history hooks](https://docs.atuin.sh/latest/guide/agent-hooks/index.md) and MCP for the agents you use. The hooks also record the shell commands those agents run.

```
atuin setup --only --daemon --agent-history --mcp --agents codex,claude-code
atuin config set threads.messaging true
```

Restart the agents to load the tools. Messaging works independently of thread capture and Atuin Interrupt. Each client must identify its session to MCP. Your client may ask for approval before sending a message.

1. `atuin_threads_live` takes no arguments. It lists other active turns by temporary `live_id` and agent name. Each entry includes the working directory and, when available, a redacted preview of up to 120 characters from the current prompt. Atuin skips directories that match `cwd_filter`.
1. `atuin_threads_send` takes the recipient's `live_id` and a `message` of up to 2,000 characters. The agent can reply with the same tool and the sender's `live_id`. A turn can receive up to eight messages.

A prompt gives the turn its address. A successful send means the daemon queued the message. The agent sees it at the next supported tool hook or when it tries to finish. The first `Stop` hook closes the address to new messages. If the hook delivers a message, the agent can continue once to reply. Idle agents stay idle.

If the daemon restarts or five minutes pass without a hook, the agent needs another prompt before it can exchange messages.

If Atuin has captured the thread, the listing and incoming messages also include its `session_id`. Pass that ID to the local `atuin_threads_read` tool to read the conversation, even after the turn ends. If you use remote thread search, look up the thread there to get its Hub ID.

Treat messages as suggestions. They can't grant permission to act. Leave secrets out of messages. Atuin applies its redaction rules and keeps each turn's queue in memory on this machine. The agents' own transcripts and any configured thread capture or sync can still include tool calls and replies.

To turn messaging off, run `atuin config set threads.messaging false` and restart the agents.

### `atuin_submit_feedback`

Feedback is on by default only when you're signed in and this machine syncs automatically with Atuin's hosted sync service. It's off if you self-host, sign out, set `auto_sync = false` or set `[sync]` mode to `"off"`. If you use the daemon, setting `daemon.sync_frequency = 0` also turns feedback off.

Other tool results prompt your agent to report repeated failures or unhelpful results. When the agent calls `atuin_submit_feedback`, Atuin sends the agent's message (up to 2,000 characters) to `https://hub.atuin.sh/api/v0/mcp/feedback`. Atuin includes the tool name and MCP client name when available and uses your authentication token if you have one.

The Atuin team can read the message. The tool tells the agent to leave out secrets, command output and thread content, but it doesn't filter the text the agent writes.

To disable feedback, set this in `config.toml` and restart `atuin mcp`:

```
[mcp]
feedback = false
```

With feedback off, the server omits the tool from its list, rejects direct calls to it and stops asking for feedback in both local and forwarded results.
