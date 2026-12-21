# Atuin

Atuin is a command-line tool for searching your shell history and past conversations with coding agents. Connect an agent to [Atuin over MCP](https://docs.atuin.sh/latest/ai/mcp/index.md) so it can search both. For example, Claude Code can look up which tests Codex ran and which ones failed.

Atuin stores your history locally in SQLite, so you can search it offline without an account. Personal sync is optional and end-to-end encrypted.

## Quickstart

[Set up shell history](https://docs.atuin.sh/latest/guide/getting-started/index.md) to find a command with `Ctrl`+`R`. Atuin records where you ran it, how long it took and whether it succeeded.

[Set up Atuin Threads](https://docs.atuin.sh/latest/ai/getting-started/index.md) to search conversations from Claude Code, Codex and [other agents](https://docs.atuin.sh/latest/ai/threads/#supported-agents-and-capabilities). Run `atuin resume` to pick up a conversation in the original agent or [continue in another supported agent](https://docs.atuin.sh/latest/ai/threads/#resuming).

## Installation

If you only want Threads, use the [Threads installer](https://docs.atuin.sh/latest/ai/getting-started/index.md). For the full setup on macOS or Linux, run:

```
curl --proto '=https' --tlsv1.2 -LsSf https://setup.atuin.sh | sh
```

The installer runs `atuin setup`. See [Installation](https://docs.atuin.sh/latest/guide/installation/index.md) for Windows and package managers.

## Already using Atuin?

- [Search past conversations from your agent with MCP](https://docs.atuin.sh/latest/ai/mcp/index.md)
- [Sync your history across machines](https://docs.atuin.sh/latest/guide/sync/index.md)
- [Change your key bindings](https://docs.atuin.sh/latest/configuration/key-binding/index.md)
- [Configure Atuin](https://docs.atuin.sh/latest/configuration/config/index.md)

## Supported platforms

Atuin supports zsh, bash, fish, nushell, xonsh, and PowerShell. See [Supported platforms](https://docs.atuin.sh/latest/support/index.md) for the full matrix and what each tier means.

## Getting help

Open a topic on the [forum](https://forum.atuin.sh), join our [Discord](https://discord.gg/Fq8bJSKPHh), or file an [issue](https://github.com/atuinsh/atuin/issues). If something isn't working, [`atuin doctor`](https://docs.atuin.sh/latest/reference/doctor/index.md) collects the details we'll ask for.
