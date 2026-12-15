<p align="center">
 <picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://github.com/atuinsh/atuin/assets/53315310/13216a1d-1ac0-4c99-b0eb-d88290fe0efd">
  <img alt="The Atuin turtle logo next to the word 'Atuin'" src="https://github.com/atuinsh/atuin/assets/53315310/08bc86d4-a781-4aaa-8d7e-478ae6bcd129" width="55%">
</picture>
</p>

<p align="center">
<em>Search your shell history and coding agent sessions across machines</em>
</p>

<hr/>

<p align="center">
  <a href="https://buildkite.com/atuin/atuin"><img src="https://img.shields.io/buildkite/6213f2ad159947780451bdc7fca76c8a8a0be3d3bca66b8a6d/main?style=flat-square&logo=buildkite&logoColor=white" /></a>
  <a href="https://crates.io/crates/atuin"><img src="https://img.shields.io/crates/v/atuin.svg?style=flat-square" /></a>
  <a href="https://crates.io/crates/atuin"><img src="https://img.shields.io/crates/d/atuin.svg?style=flat-square" /></a>
  <a href="https://github.com/atuinsh/atuin/blob/main/LICENSE"><img src="https://img.shields.io/crates/l/atuin.svg?style=flat-square" /></a>
  <a href="https://docs.atuin.sh"><img src="https://img.shields.io/badge/docs-docs.atuin.sh-blue?style=flat-square&logo=readthedocs&logoColor=white" /></a>
  <a href="https://forum.atuin.sh"><img src="https://img.shields.io/discourse/users?server=https%3A%2F%2Fforum.atuin.sh&style=flat-square&label=forum&logo=discourse&logoColor=white" /></a>
  <a href="https://discord.gg/Fq8bJSKPHh"><img src="https://img.shields.io/discord/954121165239115808?style=flat-square&label=discord&logo=discord&logoColor=white" /></a>
  <a href="https://web.libera.chat/#atuin"><img src="https://img.shields.io/badge/irc-%23atuin-blue?style=flat-square&logo=liberadotchat&logoColor=white" /></a>
  <a rel="me" href="https://hachyderm.io/@atuin"><img src="https://img.shields.io/mastodon/follow/109944632283122560?domain=https%3A%2F%2Fhachyderm.io&style=flat-square&logo=mastodon&logoColor=white" /></a>
  <a href="https://bsky.app/profile/atuin.sh"><img src="https://img.shields.io/bluesky/followers/atuin.sh?style=flat-square&label=follow%20%40atuin.sh&logo=bluesky&logoColor=white" /></a>
  <a href="https://twitter.com/atuinsh"><img src="https://img.shields.io/badge/follow%20%40atuinsh-000000?style=flat-square&logo=x&logoColor=white" /></a>
</p>

**Shell history:** Press <kbd>Ctrl</kbd>+<kbd>R</kbd> to search past commands.
Filter by directory, host or exit code, and see how long each command took.

**Atuin Threads:** You and your coding agents can search the same session
history. Run `atuin resume` to pick up where you left off, or ask your agent
to look up past work through Atuin’s MCP server.

Atuin stores shell history and Threads locally in SQLite. Both work offline
without an account. Sync is optional and end-to-end encrypted.

# Quick Start

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://setup.atuin.sh | sh
```

The installer runs `atuin setup`. Choose what to record and whether to import
existing history. If you enable shell history, **restart your shell**.

## History

Alongside each command, Atuin records the time it ran, how long it took, its
exit code, working directory, hostname, username and terminal session ID.
When available, it records the shell, who wrote the command (a person or an
agent) and their stated reason for running it. You can also
[save command output](https://docs.atuin.sh/latest/guide/output-capture/).

Press <kbd>Ctrl</kbd>+<kbd>R</kbd> and type part of a command. Press
<kbd>Tab</kbd> to edit the selected command or <kbd>Enter</kbd> to run it.

Themes can set an optional background for the selected history row while preserving syntax colours. See [selected history rows](docs/docs/guide/theming.md#selected-history-rows) for configuration and inheritance examples.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://atuin-demos.pages.dev/search-dark.webp">
    <img src="https://atuin-demos.pages.dev/search-light.webp" alt="Searching shell history with ctrl-r, then picking a match" width="100%" />
  </picture>
</p>

To find successful `make` commands since 3 pm yesterday:

```bash
atuin search --exit 0 --after "yesterday 3pm" make
```

Atuin supports
[<img src="assets/icons/zsh.svg" height="16" align="absmiddle" alt=""> Zsh](https://www.zsh.org/),
[<img src="assets/icons/bash.svg" height="16" align="absmiddle" alt=""> Bash](https://www.gnu.org/software/bash/),
[<img src="assets/icons/fish.svg" height="16" align="absmiddle" alt=""> fish](https://fishshell.com/),
[<img src="assets/icons/nushell.svg" height="16" align="absmiddle" alt=""> Nushell](https://www.nushell.sh/),
[<img src="assets/icons/xonsh.svg" height="16" align="absmiddle" alt=""> Xonsh](https://xon.sh/) and
[<img src="assets/icons/powershell.svg" height="16" align="absmiddle" alt=""> PowerShell](https://learn.microsoft.com/en-us/powershell/).

## Threads

Atuin Threads keeps a searchable history of prompts, replies and tool calls
across Claude Code, Codex, OpenCode and other coding agents.

Run `atuin resume` to find a conversation and reopen it. To switch agents,
choose **Continue in**. You can [continue a Claude Code session in Codex](https://atuin.sh/resources/claude-code-to-codex/)
without changing the original conversation.

Your agents can use that same history as memory across sessions. With
[Atuin’s MCP server](https://docs.atuin.sh/latest/ai/mcp/) connected, you can
ask Claude Code which tests passed in Codex last week. Claude can look up the
recorded test results without you having to find and paste them into chat.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://atuin-demos.pages.dev/threads-dark.webp">
    <img src="https://atuin-demos.pages.dev/threads-light.webp" alt="A Claude Code thread on a laptop, resumed in Codex over ssh on another machine" width="100%" />
  </picture>
</p>

To search messages and tool calls for an error:

```bash
atuin threads search 'connection refused'
```

Supported harnesses are
[<img src="assets/icons/claude-code.svg" height="16" align="absmiddle" alt=""> Claude Code](https://claude.com/product/claude-code),
[<img src="assets/icons/codex.svg" height="16" align="absmiddle" alt=""> Codex](https://openai.com/codex/),
[<picture><source media="(prefers-color-scheme: dark)" srcset="assets/icons/opencode-dark.svg"><img src="assets/icons/opencode.svg" height="16" align="absmiddle" alt=""></picture> Opencode](https://opencode.ai/),
[<picture><source media="(prefers-color-scheme: dark)" srcset="assets/icons/copilot-dark.svg"><img src="assets/icons/copilot.svg" height="16" align="absmiddle" alt=""></picture> Copilot](https://github.com/features/copilot),
[<picture><source media="(prefers-color-scheme: dark)" srcset="assets/icons/grok-dark.svg"><img src="assets/icons/grok.svg" height="16" align="absmiddle" alt=""></picture> Grok](https://x.ai/build),
[<picture><source media="(prefers-color-scheme: dark)" srcset="assets/icons/hermes-dark.svg"><img src="assets/icons/hermes.svg" height="16" align="absmiddle" alt=""></picture> Hermes](https://hermes-agent.nousresearch.com/),
and many more.

## Sync

Sync shell history and Threads across machines with [Atuin Cloud](https://atuin.sh)
or host your own sync server. In both cases, sync is end-to-end encrypted.

## MCP

Agents connected to Atuin over MCP can also search your shell history and
saved command output.

See the [documentation](https://docs.atuin.sh/) or ask for help in the
[community](#community).

## Related projects

* [Catpuccin for Atuin](https://github.com/catppuccin/atuin)
* [eshell-atuin](https://github.com/SqrtMinusOne/eshell-atuin)
* [mob (tiny creatures in your terminal)](https://github.com/bboynton97/mob)

Please open a PR for any others!

# Community

<p align="center">
  <a href="https://forum.atuin.sh"><img src="https://img.shields.io/discourse/users?server=https%3A%2F%2Fforum.atuin.sh&style=flat-square&label=forum&logo=discourse&logoColor=white" /></a>
  <a href="https://discord.gg/Fq8bJSKPHh"><img src="https://img.shields.io/discord/954121165239115808?style=flat-square&label=discord&logo=discord&logoColor=white" /></a>
  <a href="https://web.libera.chat/#atuin"><img src="https://img.shields.io/badge/irc-%23atuin-blue?style=flat-square&logo=liberadotchat&logoColor=white" /></a>
  <a rel="me" href="https://hachyderm.io/@atuin"><img src="https://img.shields.io/mastodon/follow/109944632283122560?domain=https%3A%2F%2Fhachyderm.io&style=flat-square&logo=mastodon&logoColor=white" /></a>
  <a href="https://bsky.app/profile/atuin.sh"><img src="https://img.shields.io/bluesky/followers/atuin.sh?style=flat-square&label=follow%20%40atuin.sh&logo=bluesky&logoColor=white" /></a>
  <a href="https://twitter.com/atuinsh"><img src="https://img.shields.io/badge/follow%20%40atuinsh-000000?style=flat-square&logo=x&logoColor=white" /></a>
</p>

## Contributors

We are very grateful to all our contributors!

<a href="https://github.com/atuinsh/atuin/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=atuinsh/atuin&max=300&columns=24" alt="A grid of the profile pictures of Atuin contributors" />
</a>

*Made with [contrib.rocks](https://contrib.rocks).*
