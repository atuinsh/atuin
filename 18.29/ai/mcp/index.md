# Atuin MCP server

Atuin's [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) server lets a connected agent search and read conversations recorded by [Atuin Threads](https://docs.atuin.sh/latest/ai/threads/index.md). For example, Claude Code can look up which tests Codex ran and what they returned without leaving your current conversation.

Your agent can also search shell history, check a command's exit code and read saved output if you enabled [output capture](https://docs.atuin.sh/latest/guide/output-capture/index.md).

The history, output and thread tools are read-only. Your agent can't use them to change or delete your history. The optional [feedback tool](#atuin_submit_feedback) sends a message to the Atuin team.

## Quick start

If you [set up Threads](https://docs.atuin.sh/latest/ai/getting-started/index.md), restart your agent to load the MCP server. Otherwise, run `atuin threads setup` to enable [Threads](https://docs.atuin.sh/latest/ai/threads/index.md) and register local MCP for every detected supported agent. Builds that include the [Atuin mod](https://docs.atuin.sh/latest/ai/threads/#the-atuin-mod) install it where supported. Setup offers to import new local conversations. Use `atuin threads setup claude-code` to limit MCP, the mod and import to Claude Code. Ongoing capture covers all supported agents. MCP can read threads across agents, shell history and saved command output.

With redirected input or output, setup skips import. Pass `--yes` to include local conversations without prompting. [Existing sync and Hub upload rules](https://docs.atuin.sh/latest/ai/threads/#import-and-sync-choices) apply either way.

### Register MCP without setting up Threads

To register MCP on its own, run

```
atuin setup --only --mcp
```

This registers the MCP server with every coding agent that setup finds on this machine, such as Amp, Antigravity (`agy`), Claude Code, Codex, GitHub Copilot CLI (`copilot`), Grok Build (`grok`), Hermes Agent (`hermes`), Kiro CLI, Mistral Vibe (`vibe`), opencode, pi and oh-my-pi (`omp`). An agent counts when its program is in your `PATH` or it has sessions here. To connect only some, name them with `--agents`, as `atuin setup --only --mcp --agents claude-code`.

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

## Reconsider past work

The `reconsider` skill uses [Atuin Threads](https://docs.atuin.sh/latest/ai/threads/index.md) to find decisions worth revisiting. For example, one team may have solved the problem that blocked another team's migration.

After [connecting your agent and enabling Threads](#quick-start), run the [skills CLI](https://github.com/vercel-labs/skills) in your project and select the agents your team uses.

```
npx skills add atuinsh/atuin --skill reconsider
```

Commit the installed skill, agent links and `skills-lock.json` so teammates get the same instructions when they pull. Each teammate connects their own agent to Atuin. Installing the skill doesn't grant access to other people's threads.

Try `$reconsider` in Codex or `/reconsider` in Claude Code. By default, the agent reviews the past 14 days and suggests up to three opportunities without editing code. With one connected Hub organization, it searches threads shared across that organization. If you belong to several, you can name one. Without an organization, it reviews your personal threads.

Broad reviews can take time and use many tokens. When available, the agent sends different areas to independent subagents, then asks fresh reviewers to challenge the strongest findings. Ask for a quick scan to limit the work.

- *Run a weekly review.* Start with the last seven days and follow older leads.
- *Reconsider with this new model.* Revisit blockers across all available history, or specify a date range.
- *Reconsider my threads from last month.* Limit the review to your own work.
- *Reconsider the failed migration across our organization.* Find related attempts across projects.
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

Search, list and read your [threads](https://docs.atuin.sh/latest/ai/threads/index.md): the sessions of your coding agents (Claude Code, Codex, Copilot, Hermes Agent, Kiro CLI, Mistral Vibe, opencode and pi) that Atuin has captured. An agent can pick up where another left off, or check what was decided last time, without you explaining it again.

These need thread capture, which `atuin setup --only --threads --daemon` turns on.

If you upload threads to Atuin Hub, `atuin mcp` can offer Hub's thread tools in place of the local ones. It forwards calls to those tools, including the agent's arguments, to Hub. The feedback setting doesn't affect these calls.

### `atuin_submit_feedback`

Feedback is on by default only when you're signed in and this machine syncs automatically with Atuin Hub. It's off if you self-host, sign out, set `auto_sync = false` or set `[sync]` mode to `"off"`. If you use the daemon, setting `daemon.sync_frequency = 0` also turns feedback off.

Other tool results prompt your agent to report repeated failures or unhelpful results. When the agent calls `atuin_submit_feedback`, Atuin sends the agent's message (up to 2,000 characters) to `https://hub.atuin.sh/api/v0/mcp/feedback`. Atuin includes the tool name and MCP client name when available and uses your Hub token if you have one.

The Atuin team can read the message. The tool tells the agent to leave out secrets, command output and thread content, but it doesn't filter the text the agent writes.

To disable feedback, set this in `config.toml` and restart `atuin mcp`:

```
[mcp]
feedback = false
```

With feedback off, the server omits the tool from its list, rejects direct calls to it and stops asking for feedback in both local and forwarded results.
