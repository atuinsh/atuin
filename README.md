<p align="center">
 <picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://github.com/atuinsh/atuin/assets/53315310/13216a1d-1ac0-4c99-b0eb-d88290fe0efd">
  <img alt="The Atuin turtle logo next to the word 'Atuin'" src="https://github.com/atuinsh/atuin/assets/53315310/08bc86d4-a781-4aaa-8d7e-478ae6bcd129" width="55%">
</picture>
</p>

<p align="center">
<em>making your terminal magical — local-first Rust CLI for shell history &amp; AI coding agent sessions</em>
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

Atuin is an open-source (MIT), local-first Rust CLI that gives you — and your coding agents — a fast, indexed SQLite history of everything that happened in your terminal.

- **Shell history:** Replaces flat shell history files with an indexed SQLite database recording exit codes, working directories, hostnames, durations, and author (human vs AI agent). Hit <kbd>Ctrl</kbd>+<kbd>R</kbd> to search any command across every machine.
- **Atuin Threads (coding agent session search, sync &amp; resume):** Captures prompts, replies, and tool calls from **12 AI coding agents** — Claude Code, Codex, opencode, Antigravity (`agy`), GitHub Copilot CLI, Grok Build, Hermes Agent, Kiro, Pi, oh-my-pi (`omp`), Mistral Vibe, and Amp. Search all sessions from the terminal (`atuin threads search`), resume on another machine (`atuin resume`), fork safely (`--fork`), or hand off across agents (`--in codex`, `--in antigravity`, `--in claude-code`).
- **Built-in MCP server (`atuin mcp`):** Lets any MCP-compatible coding agent search your past agent threads, shell history, and command output without pasting summaries.
- **Atuin Sync (end-to-end encrypted, or 100% offline):** Client-side PASETO v4 / PASERK v4 envelope encryption for both shell history and Threads — the sync server only sees ciphertext. Use free hosted Atuin Sync, self-host the MIT Rust server (PostgreSQL, SQLite, or MySQL), or run completely offline.
- **Atuin Hub (not E2EE; personal + Teams early access):** Opt-in server-indexed web threads, link sharing, hosted MCP search (`mcp.atuin.sh`), and repo-scoped org collaboration via `.atuin.lua`, with fail-closed secret redaction on ingest and clean org ownership on offboarding. **Atuin for Teams** is in early access — email [ellie@atuin.sh](mailto:ellie@atuin.sh) or [book a call](https://cal.com/ellieh/atuin-chat).

# Quick Start

Install Atuin (runs `atuin setup` interactively for shell history, Threads, MCP, and optional sync):

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://setup.atuin.sh | sh
```

Or install via Homebrew or Cargo:

```bash
brew install atuin
# or
cargo install atuin --locked
```

Then **restart your shell** and configure Threads, MCP, and optional sync:

```bash
# Interactive setup for shell history, Threads, MCP, and optional E2EE sync
atuin setup

# Import existing local sessions from all 12 supported coding agents
atuin threads import

# Search past agent conversations or launch the interactive resume picker
atuin threads search "migration flaky test"
atuin resume
```

## Atuin Threads (AI Coding Agent Sessions)

Atuin Threads captures what your coding agents do into a local indexed SQLite database — surviving Claude Code's 30-day transcript cleanup (`cleanupPeriodDays`) and working offline at native Rust speed.

Start a session in Claude Code on your workstation, then `atuin resume` it on your laptop — or continue it natively in Codex, Antigravity (`agy`), or opencode with tool calls mapped over.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://atuin-demos.pages.dev/threads-dark.webp">
    <img src="https://atuin-demos.pages.dev/threads-light.webp" alt="A Claude Code thread on a laptop, resumed in Codex over ssh on another machine" width="100%" />
  </picture>
</p>

### Common CLI Commands

```bash
# Full-text search across prompts, replies, titles, and tool calls
atuin threads search "oauth refresh token"
atuin threads search --harness claude-code "deadlock"
atuin threads search --style json "migration"      # machine-readable JSON for scripts/agents

# List and inspect captured sessions
atuin threads list --workspace . --limit 20
atuin threads show latest
atuin threads tail                                 # stream new agent messages live

# Interactive picker (reads local SQLite directly; ctrl-r scopes, ctrl-t filters agent)
atuin resume

# Resume on another machine (decrypts and restores native transcript automatically)
atuin resume 5d02b9f4

# Fork a session safely without changing the original
atuin resume 5d02b9f4 --fork

# Hand off a session natively into another coding agent (maps shell/read/write/edit tool calls)
atuin resume 5d02b9f4 --in codex
atuin resume 5d02b9f4 --in antigravity             # alias: --in agy
atuin resume 5d02b9f4 --in claude-code
atuin resume 5d02b9f4 --in opencode
```

### Supported Coding Agents (12 Harnesses)

| Coding Agent | CLI / Alias | Capture &amp; Search | Native Resume &amp; Restore | Fork (`--fork`) | Continue-In (`--in`) | MCP Auto-Setup |
| --- | --- | :---: | :---: | :---: | :---: | :---: |
| [<img src="assets/icons/claude-code.svg" height="16" align="absmiddle" alt=""> Claude Code](https://claude.com/product/claude-code) | `claude-code` (`claude`) | ✓ | ✓ | ✓ | ✓ | ✓ |
| [<img src="assets/icons/codex.svg" height="16" align="absmiddle" alt=""> Codex](https://openai.com/codex/) | `codex` | ✓ | ✓ | ✓ | ✓ | ✓ |
| [<picture><source media="(prefers-color-scheme: dark)" srcset="assets/icons/opencode-dark.svg"><img src="assets/icons/opencode.svg" height="16" align="absmiddle" alt=""></picture> opencode](https://opencode.ai/) | `opencode` | ✓ | ✓ | ✓ | ✓ | ✓ |
| **Antigravity** (`agy`) | `antigravity` (`agy`) | ✓ | ✓ | ✓ | ✓ | ✓ |
| [<picture><source media="(prefers-color-scheme: dark)" srcset="assets/icons/copilot-dark.svg"><img src="assets/icons/copilot.svg" height="16" align="absmiddle" alt=""></picture> GitHub Copilot CLI](https://github.com/features/copilot) | `copilot` | ✓ | ✓ | ✓ | ✓ | ✓ |
| [<picture><source media="(prefers-color-scheme: dark)" srcset="assets/icons/grok-dark.svg"><img src="assets/icons/grok.svg" height="16" align="absmiddle" alt=""></picture> Grok Build](https://x.ai/build) | `grok` (`grok-build`) | ✓ | ✓ | ✓ | ✓ | ✓ |
| [<picture><source media="(prefers-color-scheme: dark)" srcset="assets/icons/hermes-dark.svg"><img src="assets/icons/hermes.svg" height="16" align="absmiddle" alt=""></picture> Hermes Agent](https://hermes-agent.nousresearch.com/) | `hermes` (`hermes-agent`) | ✓ | ✓ | ✓ | ✓ | ✓ |
| **Kiro** | `kiro` (`kiro-cli`) | ✓ | ✓ | ✓ | ✓ | ✓ |
| **Pi** | `pi` | ✓ | ✓ | ✓ | ✓ | ✓ |
| **oh-my-pi** | `omp` | ✓ | ✓ | ✓ | ✓ | ✓ |
| **Mistral Vibe** | `vibe` (`mistral-vibe`) | ✓ | ✓ | ✓ | ✓ | ✓ |
| **Amp** | `amp` | ✓ | Via Amp | — | Continue-out only | ✓ |

> [!TIP]
>
> AI functionality is completely opt-in: `atuin setup` asks whether you want Threads or MCP, or you can compile a binary with zero AI features by disabling the `ai` feature flag:
>
> ```bash
> cargo install atuin --locked --no-default-features \
>   --features client,sync,check-update,daemon,pty-proxy
> ```

## Built-in MCP Server (`atuin mcp`)

Atuin ships a local stdio MCP server (`atuin mcp`) so coding agents can search past sessions, shell commands, and terminal output directly. Wire it into every installed agent in one command:

```bash
atuin setup --mcp
```

**Local / E2EE-only MCP tools** (read-only over your local SQLite store):

| Tool | What it does |
| --- | --- |
| `atuin_threads_search` | Full-text search across captured prompts, replies, titles, and tool names |
| `atuin_threads_list` | List recent agent sessions filtered by harness, directory (`cwd`), or time (`since`) |
| `atuin_threads_read` | Page through or search inside a captured thread transcript (`start`, `limit`, `query`, `roles`) |
| `atuin_history` | Search shell history by query, scope (`global`, `workspace`, `directory`, `host`), exit status (`only_failed`), or `authors` |
| `atuin_output` | Read captured terminal output for a past command ID (supports negative tail line ranges) |
| `atuin_output_search` | Full-text search across captured command output to locate an error message or test failure |

When opt-in **Atuin Hub** is enabled (`atuin setup --hub`), `atuin mcp` also proxies personal and org-scoped Hub thread tools (`list_orgs`, `search_threads`, `tally_threads`, `list_recent_threads`, `get_thread`, `find_in_thread`, `get_activity`) from `https://mcp.atuin.sh` alongside local shell history and output tools. See the [MCP documentation](https://docs.atuin.sh/latest/ai/mcp/).

## Shell History

Atuin captures everything you do in the terminal into a local SQLite database. Hitting <kbd>Ctrl</kbd>+<kbd>R</kbd> opens an interactive search pane with *exit codes*, *working directories*, *hostnames*, *command duration*, and *author* (human vs agent). Press <kbd>Enter</kbd> to execute a command or <kbd>Tab</kbd> to edit it.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://atuin-demos.pages.dev/search-dark.webp">
    <img src="https://atuin-demos.pages.dev/search-light.webp" alt="Searching shell history with ctrl-r, then picking a match" width="100%" />
  </picture>
</p>

Search shell history from the CLI as well:

```bash
# Search for all successful `make` commands recorded after 3pm yesterday
atuin search --exit 0 --after "yesterday 3pm" make

# Filter by current directory or by commands executed by coding agents
atuin search --cwd . --exit 0
atuin search --author all-agent
```

Atuin supports
[<img src="assets/icons/zsh.svg" height="16" align="absmiddle" alt=""> Zsh](https://www.zsh.org/),
[<img src="assets/icons/bash.svg" height="16" align="absmiddle" alt=""> Bash](https://www.gnu.org/software/bash/),
[<img src="assets/icons/fish.svg" height="16" align="absmiddle" alt=""> fish](https://fishshell.com/),
[<img src="assets/icons/nushell.svg" height="16" align="absmiddle" alt=""> Nushell](https://www.nushell.sh/),
[<img src="assets/icons/xonsh.svg" height="16" align="absmiddle" alt=""> Xonsh](https://xon.sh/) and
[<img src="assets/icons/powershell.svg" height="16" align="absmiddle" alt=""> PowerShell](https://learn.microsoft.com/en-us/powershell/).

## Atuin Sync (End-to-End Encrypted) &amp; Self-Hosting

**Atuin Sync** syncs both shell history and agent threads across all your machines (including ephemeral boxes) — or works completely offline. **Everything sent through Atuin Sync is end-to-end encrypted.**

- **Envelope encryption (`PASETO v4` / `PASERK v4`):** Every record is encrypted client-side with a fresh random 32-byte content encryption key (CEK) and nonce (`v4.local`), wrapped with your 32-byte master key via PASERK v4 PIE (`k4.local-wrap.pie`). Record metadata (`id`, `idx`, `version`, `tag`, `host`) is bound as a PASETO implicit assertion to prevent tampering or reordering.
- **Client-only keys:** Your key stays in a `0600` local file (zeroized in memory on drop) and exports as a 24-word BIP39 mnemonic via `atuin key` when setting up another machine.
- **Free hosted or MIT self-hosted:** Use free hosted Atuin Sync or [self-host `atuin-server`](https://docs.atuin.sh/latest/self-hosting/server-setup/) backed by **PostgreSQL**, **SQLite**, or **MySQL**:

```bash
# Point any machine at your self-hosted sync server
atuin setup --sync https://atuin.example.com
```

## Atuin Hub &amp; Atuin for Teams (Not E2EE)

Unlike Atuin Sync, **Atuin Hub is not end-to-end encrypted** — both personal Atuin Hub and **Atuin for Teams** index uploaded threads server-side (with fail-closed secret redaction) to power web browsing, link sharing, and hosted MCP search (`mcp.atuin.sh`). **Atuin for Teams** is currently in **early access** — email [ellie@atuin.sh](mailto:ellie@atuin.sh) or [book a call](https://cal.com/ellieh/atuin-chat) to onboard your engineering team.

- **Repo-scoped org sharing via `atuin workspace init`:** Run `atuin workspace init --org <slug>` at a repo root and commit the `.atuin.lua` it writes (verify any directory with `atuin workspace orgs`). Only work in linked repos routes to your organization; unlinked directories stay private to you.
- **Secret redaction &amp; privacy controls:** Team uploads are redacted for secrets on ingest (failing closed if redaction errors), and any thread can be made private (`atuin hub unshare <id>`), shared by link (`atuin hub share <id>`), or labeled (`atuin hub label <id> <label>`).
- **Org-owned threads for offboarding:** Shared threads are owned by the organization, not the individual author — removing a departing member immediately revokes their access while keeping the team's searchable thread archive intact.

Atuin does so much more — see the [full documentation](https://docs.atuin.sh/), [guides on atuin.sh/resources](https://atuin.sh/resources/), or reach out through our [communities](#community).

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
