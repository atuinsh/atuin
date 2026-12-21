# Atuin

Atuin is a command-line tool for searching your shell history and past
conversations with coding agents. Connect an agent to [Atuin over MCP](ai/mcp.md)
so it can search both. For example, Claude Code can look up which tests Codex
ran and which ones failed.

Atuin stores your history locally in SQLite, so you can search it offline
without an account. Personal sync is optional and end-to-end encrypted.

## Quickstart

[Set up shell history](guide/getting-started.md) to find a command with
++ctrl+r++. Atuin records where you ran it, how long it took and whether it
succeeded.

[Set up Atuin Threads](ai/getting-started.md) to search conversations from
Claude Code, Codex and [other agents](ai/threads.md#supported-agents-and-capabilities).
Run `atuin resume` to pick up a conversation in the original agent or [continue in another
supported agent](ai/threads.md#resuming).

## Installation

If you only want Threads, use the [Threads installer](ai/getting-started.md).
For the full setup on macOS or Linux, run:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://setup.atuin.sh | sh
```

The installer runs `atuin setup`. See [Installation](guide/installation.md)
for Windows and package managers.

## Already using Atuin?

- [Search past conversations from your agent with MCP](ai/mcp.md)
- [Sync your history across machines](guide/sync.md)
- [Change your key bindings](configuration/key-binding.md)
- [Configure Atuin](configuration/config.md)

## Supported platforms

Atuin supports zsh, bash, fish, nushell, xonsh, and PowerShell. See
[Supported platforms](support.md) for the full matrix and what each tier means.

## Getting help

Open a topic on the [forum](https://forum.atuin.sh), join our
[Discord](https://discord.gg/Fq8bJSKPHh), or file an
[issue](https://github.com/atuinsh/atuin/issues). If something isn't working,
[`atuin doctor`](reference/doctor.md) collects the details we'll ask for.
