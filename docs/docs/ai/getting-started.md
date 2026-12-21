# Get started with Atuin Threads

Atuin Threads records conversations with [supported coding agents](threads.md#supported-agents-and-capabilities)
so you can search them and pick up where you left off. If you already use
Threads, [go straight to `atuin resume`](#resume-a-conversation).

## Set up Threads

Install a supported agent such as Claude Code or Codex first. Setup starts
Atuin's daemon to record conversations and connects the supported agents it
finds to [Atuin's MCP server](mcp.md). Each connected agent can read your
shell history, saved command output and conversations from other agents.
[Amp needs a plugin](threads.md#amp) for live capture.

If you already use [personal sync or Atuin Hub](threads.md#import-and-sync-choices),
your settings may upload new and imported conversations automatically.
Personal sync is end-to-end encrypted. Hub can read conversations uploaded to it.

To install Atuin for Threads on macOS or Linux without changing your shell
configuration, run:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://setup.atuin.sh/threads | sh
```

If you already have Atuin, or [installed it on Windows](../guide/installation.md#on-windows),
run this instead:

```sh
atuin threads setup
```

If setup finds old conversations, it offers to import them. You can say no
and still record new conversations. If you resume an old conversation later,
Atuin can record it in full. You don't need an account to use Threads locally.
Restart your agent so it can connect to Atuin.

## Resume a conversation

If you didn't import anything, start a conversation in a supported agent first.
Then run:

```sh
atuin resume
```

Type a few words from the conversation. Select it and press ++enter++ to see
where you can resume it. Check the destination, then press ++enter++ to confirm.

To switch agents, choose one under **Continue in** before you confirm. For
example, choose **Codex** to start a new Codex session with the conversation
from Claude Code. Atuin transfers the [conversation](threads.md#resuming),
not your project files.

To look something up without switching conversations, [ask your agent to search
Atuin over MCP](mcp.md).
