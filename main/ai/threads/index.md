# Threads

Atuin saves conversations with coding agents as threads. You can search for a conversation you started in Claude Code and continue it in Codex.

On macOS or Linux, this command installs Atuin and sets up Threads without enabling shell history recording.

```
curl --proto '=https' --tlsv1.2 -LsSf https://setup.atuin.sh/threads | sh
```

On Windows, [install Atuin with WinGet](https://docs.atuin.sh/latest/guide/installation/#on-windows) and run `atuin threads setup` in a new terminal.

Follow the [Threads quickstart](https://docs.atuin.sh/latest/ai/getting-started/index.md) to import and resume a conversation. You can use Threads locally without an account.

Setup registers the [local MCP server](https://docs.atuin.sh/latest/ai/mcp/index.md) for every supported agent it finds through your `PATH`, local session stores or MCP configuration files. It keeps existing Atuin registrations. Restart your agent and ask *"What did we work on in my last Atuin thread?"*

Setup enables the daemon and ongoing capture for **all supported agents**. To limit MCP, mod installation and historical import to one agent, give its name. For example, run `atuin threads setup claude-code`. A conversation you resume can be captured in full, even if you declined import or chose a different agent. Amp stores conversations remotely and needs a [separate plugin](#amp) for live capture.

Each connected agent can read threads across agents, shell history and saved command output. `atuin threads setup` leaves shell initialization files, keybinding settings and command logging hooks alone. It doesn't import shell history. If your shell already loads Atuin, `atuin init` can bind Ctrl-T on the next shell start when `bind_ai_resume` is on.

## The Atuin mod

Builds with the `ai-harness` feature also install the mod automatically, including with `--yes`. Restart Claude Code, Pi or opencode 2 or later and type `/atuin` to open the thread pane. The agent must be on your `PATH`. Setup keeps existing mod registrations, including ones you turned off. If an installation fails, setup reports the reason and continues with Threads.

Codex supports the status line only. Its plugin runs a separate Node.js server and needs a recent Node.js with explicit resource management. Approve the plugin in `/hooks`, enable **Custom status line** in `/experimental` and select `atuin` in `/statusline`.

The mod uses its own agent events to check sharing when directories change. If you've enabled remote search, the mod can send words from failed commands' output to the server to find related threads. It doesn't enable shell capture or add commands to Atuin history. The [agent command hooks](https://docs.atuin.sh/latest/guide/agent-hooks/index.md) are a separate choice.

## Import and sync choices

Setup estimates the number of new local conversations by agent. It compares session IDs with the Threads index without reading every message. Empty or unreadable transcripts can make the estimate differ from the final count. When there are candidates, **Import existing conversations? [Y/n]** defaults to yes. Answering no leaves MCP and ongoing capture on. Setup skips the question when it finds nothing new. Run `atuin threads import` to check for missing messages in conversations that Atuin already knows.

**Existing upload settings still apply.** Atuin Sync can automatically upload imported and new threads with end-to-end encryption. If you've also configured separate uploads for team sharing, the receiving server can read those copies. Import alone doesn't share threads with teammates. Live capture can trigger your sharing rules. Your existing [MCP feedback setting](https://docs.atuin.sh/latest/ai/mcp/#atuin_submit_feedback) also applies.

After enabling capture for the first time with default sync settings and no signed-in account, setup asks **Sync your threads across machines? [y/N]**. The default is no. Sync includes threads, shell history, scripts, key-value data and any saved aliases and variables. If you answer yes, setup shows how to finish separately with `atuin register` for a new account or `atuin login` for an existing account. Setup keeps your [sync](https://docs.atuin.sh/latest/guide/sync/index.md) and upload settings unchanged.

If either standard input or standard output is redirected, setup skips both questions and historical import. To import without prompts, run `atuin threads setup --yes` or `atuin threads setup claude-code --yes`. The flag never signs you in or enables cloud services. Existing upload rules still apply.

## Capture without registration or import

```
atuin setup --only --threads --daemon --no-import
```

That sets `enabled = true` under `[threads]`, and turns on the daemon that capture needs if it isn't on already. `atuin setup` without `--only` offers the same, and then offers to import the sessions your agents already have. `atuin resume` offers to turn capture on each time it runs while capture is off, and `atuin setup --only --no-threads` turns it off again.

With `enabled = true` under `[threads]`, the Atuin daemon records the sessions of your AI coding agents across **13 supported harnesses** (Claude Code, Codex, opencode, GitHub Copilot CLI, Antigravity (`agy`), Grok Build, Hermes Agent, Kimi Code, Kiro, Pi, oh-my-pi (`omp`), Mistral Vibe, and Amp) as threads into the encrypted record store. If you enable sync, Atuin encrypts both threads and shell history end to end before uploading them. `atuin threads` lists, shows, searches, imports, and follows them; `atuin resume` picks and resumes them across machines or agents; and `atuin mcp` exposes them to any MCP-compatible agent.

The daemon keeps a local search index of these threads beside the record store, and brings it up to date as threads are captured, synced in from your other machines, or imported.

Capture starts from when you turn it on: a session your agents already had then is left alone until you go on with it, and then it's captured whole. To bring in the rest too, import them:

```
atuin threads import
```

That imports every session the agents have on this machine (or just one agent's, with `--harness`), and running it again imports only what's new.

## Supported agents and capabilities

- **Supported coding agents:** 13 harnesses (11 locally stored agents with full cross-machine restore, `--fork`, and `--in` continue-in handoff, plus Amp and Kimi Code with capture, native resume, and continue-out). Kimi Code also supports restore and local forks.
- **End-to-end encrypted sync:** **Yes** — opt-in client-side E2EE via Atuin Cloud (free for personal use) or a self-hosted MIT-licensed sync server.
- **MCP server (`atuin mcp`):** **Yes** — run `atuin setup --only --mcp` to register Atuin's local stdio MCP server (`atuin_threads_search`, `atuin_threads_list`, `atuin_threads_read`, `atuin_history`, `atuin_output`, `atuin_output_search`) with any of the 13 supported agents.
- Claude Code and Codex can also [message other live threads](https://docs.atuin.sh/latest/ai/mcp/#messaging-live-threads) on the same machine when you enable messaging.

| Agent                   | `--harness` / alias      | Capture & search                      | Native resume                | E2EE sync & cross-machine restore     | Fork & `--in` target                        | Agent command hooks | MCP (`atuin mcp`) |
| ----------------------- | ------------------------ | ------------------------------------- | ---------------------------- | ------------------------------------- | ------------------------------------------- | ------------------- | ----------------- |
| **Claude Code**         | `claude-code`, `claude`  | Yes                                   | Yes                          | Yes                                   | Yes                                         | Yes                 | Yes               |
| **Codex**               | `codex`                  | Yes                                   | Yes                          | Yes                                   | Yes                                         | Yes                 | Yes               |
| **opencode**            | `opencode`               | Yes                                   | Yes                          | Yes                                   | Yes                                         | Yes                 | Yes               |
| **GitHub Copilot CLI**  | `copilot`                | Yes                                   | Yes                          | Yes                                   | Yes                                         | Yes                 | Yes               |
| **Antigravity (`agy`)** | `antigravity`, `agy`     | Yes (CLI and desktop apps)            | Yes (`agy`)                  | Yes                                   | Yes                                         | No                  | Yes               |
| **Grok Build**          | `grok`, `grok-build`     | Yes                                   | Yes                          | Yes                                   | Yes                                         | Yes                 | Yes               |
| **Hermes Agent**        | `hermes`, `hermes-agent` | Yes                                   | Yes                          | Yes (via plugin)                      | Yes (via plugin)                            | Yes                 | Yes               |
| **Kimi Code**           | `kimi`, `kimi-code`      | Yes                                   | Yes (main session)           | Yes (completed turns)                 | Local fork only                             | No                  | Yes               |
| **Kiro**                | `kiro`, `kiro-cli`       | Yes                                   | Yes                          | Yes                                   | Yes                                         | Yes                 | Yes               |
| **Pi**                  | `pi`                     | Yes                                   | Yes                          | Yes                                   | Yes                                         | Yes                 | Yes               |
| **oh-my-pi (`omp`)**    | `omp`                    | Yes                                   | Yes                          | Yes                                   | Yes                                         | Yes                 | Yes               |
| **Mistral Vibe**        | `vibe`, `mistral-vibe`   | Yes (local only)                      | Yes                          | Yes                                   | Yes                                         | No                  | Yes               |
| **Amp**                 | `amp`                    | Yes (plugin + `import --harness amp`) | Yes (`amp threads continue`) | Yes (E2EE sync; server-hosted resume) | Continue-out only (no fork / `--in` target) | Yes                 | Yes               |

Not currently supported

**Gemini CLI**, **Cursor IDE sidebar** (editor UI), **Cline**, and **Aider** are **not currently supported** for Atuin Threads capture or resume. MCP-capable clients — including Cursor and Gemini CLI — can still connect manually to `atuin mcp` to search your shell history and threads captured from the 13 supported agents; see [MCP Server](https://docs.atuin.sh/latest/ai/mcp/index.md).

### Amp

Amp keeps its threads on its servers, not on disk, so a plugin hands them to Atuin instead:

```
atuin setup --only --agent-history
```

That installs the hooks of every agent that setup finds, Amp's among them. For Amp, it writes Atuin's plugin to `~/.config/amp/plugins/atuin.ts`, or to `$XDG_CONFIG_HOME/amp/plugins/atuin.ts` if you have set `XDG_CONFIG_HOME`. Then restart Amp. At the end of each turn, the plugin pushes the turn's messages with `atuin threads push`. Only turns taken with the plugin installed, while the daemon is running, are captured. To bring in the rest (threads from before the plugin, or turns it missed), import them from Amp's servers:

```
atuin threads import --harness amp
```

That exports each of your threads with `amp threads export`, as the Amp you're logged in as, and stores only what Atuin doesn't have yet. Without `--harness amp`, `atuin threads import` leaves Amp out.

`atuin threads push --harness <agent> --session <id>` takes messages in Atuin's own format, one JSON object per line on standard input, so any agent with hooks or plugins can hand its sessions over the same way: `atuin threads push --help` describes the format. Pushing a message again changes nothing.

`atuin resume` reopens an Amp thread with `amp threads continue <id>`, which fetches it from Amp's servers. An Amp thread can be continued in another agent, but Atuin can't write Amp threads, so it can't fork one or continue another agent's session in Amp.

### Hermes Agent

Hermes keeps every session in one database, `state.db` in its home (`$HERMES_HOME`, else `~/.hermes`), and one more for each profile (`profiles/<name>/state.db`). Atuin reads them all, but only coding work becomes a thread: sessions from the `hermes` command line, its TUI, Desktop, ACP and one-shot (`-q`) runs, and the subagents those sessions delegate to (`delegate_task`), each a child of the session it works for. Atuin leaves out gateway chats (Telegram and the rest), scheduled jobs, and their subagents. It opens the database only for each read and closes it again, so it never stops Hermes's own maintenance.

When you `/undo`, `/retry` or edit a turn, the turn it drops stays in the thread, as a branch the conversation left. A compaction keeps each message once. Atuin reads stores from Hermes v0.23.0 and later in full, and an older store as far as its columns allow.

`atuin resume` reopens a session with `hermes -p <profile> --resume <id>`, the profile whose store holds it (`default` for the home's own, since a bare `hermes` follows `hermes profile use`), from any directory: Hermes goes back to the session's own.

Atuin writes Hermes sessions through its Hermes plugin, so restoring a session recorded on another machine, forking one, or continuing another agent's session in Hermes needs it installed, as Amp's capture does:

```
atuin setup --only --agent-history
```

That installs it into the profile a bare `hermes` uses, which is where Atuin writes. Only Hermes's gateway writes its database, so the plugin adds a `hermes atuin import` command that hands the gateway one new session. Hermes takes only new sessions that way, so Atuin never catches up or switches a Hermes copy: it forks instead. Titles are unique in a Hermes store, so a fork, or a restore whose title is taken, gets the next of its line, as `/branch` names one. For example, a fork of `Fix the flaky test` is `Fix the flaky test #2`.

A restored or forked session holds the branch Hermes resumes, so a turn undone with `/undo` stays out of it. Atuin can tell a turn was undone only once a turn came after it. A restored fork names the session it was forked from, as the fork itself does, so it stays grouped under it as a fork.

A restored or forked session keeps the model it ran on, and its provider, only when the profile's own provider is the same one. That's `model.provider` in the profile's `config.yaml`. A provider the profile isn't set up for would have no credentials there. Otherwise, as for a session continued from another agent, it runs on the profile's default model.

Hermes takes at most 10,000 messages and 5 MiB in one session. A session over 5 MiB has its oldest tool output cut, one result at a time, until it fits, and Atuin says how many it cut. A shell command's result keeps its exit code. Atuin still holds the whole session. A session over 10,000 messages, or still over 5 MiB with every tool output cut, isn't written, and Atuin says which limit it's over.

### Kimi Code

Atuin reads the logs that Kimi Code keeps under `$KIMI_CODE_HOME`. The default is `~/.kimi-code`. Each agent has a log at `sessions/<workspace>/<session>/agents/<agent>/wire.jsonl`. The session's `state.json` supplies its title, working directory and fork parent.

To import existing sessions, run `atuin threads import --harness kimi`. Atuin captures prompts, replies, reasoning, tool calls and their results, token usage, failed turns and compaction summaries. An undone turn stays on its own branch. Each subagent appears as a child thread.

`atuin resume <id>` runs `kimi -S <id>` in the local session's working directory. Resume the parent to return to a subagent. Atuin checks the session lock under `locks/sessions/` to see whether Kimi Code has the session open.

When the main session is missing, accepting **Resume** in the picker or running `atuin resume <id> --print` restores it from sync. The latter writes the session before printing the launch command. Atuin uses the usual working directory fallback to a matching checkout or the current directory. It registers the workspace in `projects.json` and appends one entry to `session_index.jsonl`. Subsequent resumes use that local copy.

Restore keeps the original `session_` ID and the text of user prompts and assistant replies. Kimi loads completed tool calls and their results as history. It doesn't run them. If a step lacks a captured input or text result, Atuin omits that step's tool activity. Atuin also omits tool activity when it detects credentials. Reasoning, injected instructions, titles, permissions and goals stay out of the restored session. Treat the files as private because the conversation itself can contain secrets.

The main agent uses Kimi's environment alias when `KIMI_MODEL_NAME` is set. It falls back to the local `default_model` from Kimi's `config.toml` when available. Otherwise select a model in Kimi before sending a new prompt.

Atuin follows parent links and excludes turns marked as withdrawn. Older captures can lack an undo marker. If an undo had no replacement turn, those captures can look like a single uninterrupted conversation. Import the original log again when available. Restore refuses ambiguous branches, missing parents, unsupported media, compactions, incomplete conversations, and explicit `--branch` selection. It also refuses an occupied session ID, a stale index entry for that ID, or a session or project write lock. Restore accepts up to 100,000 synced rows, 1 MiB per generated wire record and 32 MiB for the log. It also limits each input registry file to 32 MiB.

If an interrupted restore leaves `.projects-write-lock.lock`, first make sure that all Kimi Code and Atuin restore processes using that Kimi home have finished. Wait at least ten seconds, then open `kimi` in a trusted directory with the same `KIMI_CODE_HOME`. Kimi Code 2.10.1 automatically checks for a stale project lock when it opens the workspace. Once the prompt appears, exit Kimi and retry the restore. You can leave the prompt empty. This check covers only the project catalog. If a session lock remains or startup fails, leave the locks in place and seek Kimi support. Never delete lock files or directories by hand.

Close the session before you run `atuin resume <id> --fork` or choose **Fork** in the picker. Atuin writes the active conversation under a fresh session ID, registers it in Kimi Code's session index and runs `kimi -S <new-id>` in the original workspace. The fork names the original in `forkedFrom`. The original stays unchanged. Undone turns, goals and permission settings stay behind.

Forking requires a complete local main session with a registered workspace, version 2 state and a version 1.5 wire log. Atuin refuses sessions with subagents, unsupported events or media, and requests for a specific `--branch`. Synced messages support search and continuation in another agent even when the original is gone. For example, run `atuin resume <id> --in codex`. Atuin can't switch or catch up a Kimi Code session or create one with `--in kimi`.

### Mistral Vibe

Every Vibe surface that runs on your machine keeps its sessions in one store: the `vibe` terminal UI, `vibe -p`, the editors that run `vibe-acp` (the VS Code extension, Zed, JetBrains IDEs and Xcode), and Vibe Desktop's local sessions. The store is `logs/session/unified/` in Vibe's home (`$VIBE_HOME`, else `~/.vibe`). Atuin captures a turn as it runs: each tool call once it has settled, with its output, and an edit or a file write with its diff. Vibe keeps token usage only for its latest turns, so a session Atuin captures long after it ran has no usage for its older turns. A subagent is a thread of its own, a child of the session that spawned it. Vibe Code Web's sessions live on Mistral's servers, so Atuin can't capture them. Atuin reads stores from Vibe 3.1.3. Vibe doesn't document its store, so a newer Vibe may change what Atuin can read.

`atuin resume` reopens a session with `vibe --resume <id>`, in the directory the session worked in.

Vibe's store is private to Vibe, so Atuin never writes it. To restore a session, fork one, or continue another agent's session in Vibe, Atuin writes it out as one of the session folders Vibe 2 kept, beside the store. Vibe imports such a folder into its store when the session is resumed, and resumes that import whenever the session is resumed again. Atuin reads the import as the session it wrote. A system message, such as a compaction summary, goes in as a user message, since Vibe's import drops system messages. Vibe needs a result for every tool call, so a call that has none is answered with a note that says so. Until Vibe has imported the folder, Atuin can catch it up with messages from your other machines. After that, Atuin can't catch up the session or switch its branch, so it forks instead.

Atuin doesn't yet use Vibe's hooks (added in Vibe 3.1.1) to record the commands it runs, but its threads are captured all the same.

### Antigravity

Atuin watches two directories for Antigravity conversations.

- `~/.gemini/antigravity-cli` holds conversations from the CLI (`agy`).
- `~/.gemini/antigravity` holds conversations from the Antigravity desktop app and Antigravity sessions started in Gemini for Mac.

Desktop capture works without installing `agy`. Run `atuin threads import --harness antigravity` to import past conversations from both directories. Use `--harness antigravity` to search them together.

Atuin reads each transcript from `brain/<id>/.system_generated/logs/` and looks up its title, workspace and subagent parent in the same app's `conversation_summaries.db`. A `/fork` is a child of the conversation it was forked from, and a turn `/rewind` dropped stays in the thread as a branch the conversation left.

`atuin resume` runs `agy --conversation <id>` in the conversation's workspace. For a local desktop session, Atuin adds `--app_data_dir=antigravity` so that `agy` opens the desktop copy. Atuin writes a conversation into agy's CLI store (`conversations/<id>.db`) to restore one recorded on another machine, fork one, or continue another agent's session in agy, with the other agent's shell, read, write and edit calls as agy's `run_command`, `read_file`, `write_file` and `edit_file`. agy keeps a conversation as one line of steps, so what Atuin writes is the branch agy resumes: a turn undone with `/rewind` stays out of it. Beside it, `brain/<id>/atuin.json` holds the messages Atuin wrote, which agy doesn't put in its own transcript. agy takes no messages added to a conversation it has, so Atuin never catches up or switches an agy copy: a copy behind, or gone another way, forks.

agy's store isn't documented, and Atuin writes it as agy 1.5 does. If a later agy can't open a conversation Atuin wrote, `agy --conversation` starts a new one instead, and the thread is still in Atuin.

## What's captured

Capture keeps the conversation (what you and the agent said) and its tool calls: each call's input and output (the commands run and what they printed, the files read and written). A session resumed from them, on this machine or another, has its tool calls back as they were, and so does a session continued in another agent (see [Resuming](#resuming)). Reasoning is kept only as a marker that the model reasoned.

When an agent edits a file, capture also keeps the diff the agent recorded for the edit (Claude Code, Codex, Copilot, Mistral Vibe, opencode and pi each keep one; for Grok Build, Atuin works it out from the file as the turn found it), so a resumed session shows its edits as the agent showed them, and `atuin threads show` prints them. A session continued in another agent keeps its diffs too, except in Hermes Agent and Kiro, which have nowhere to keep them. A diff names its file and the lines changed, with a few lines around them, not the whole file. Search covers the names of the files a session changed.

Secrets Atuin recognises are replaced with `****`, in the conversation and the tool calls alike: the [same patterns](https://docs.atuin.sh/latest/configuration/config/#secrets_filter) as for captured command output, and your own [`redact_patterns`](https://docs.atuin.sh/latest/configuration/config/#redact_patterns). Images are left out, and the input or output of a single call is clipped to 64 KiB, keeping its start and its end. An edit's diff past 64 KiB keeps only the files it changed. Search covers a call's input, but not its output.

The rules that keep things out of your history and your captured output apply to your agents' tool calls too:

- A command [`history_filter`](https://docs.atuin.sh/latest/configuration/config/#history_filter) excludes, or one [`secrets_filter`](https://docs.atuin.sh/latest/configuration/config/#secrets_filter) recognises a credential in, is kept as the name of its tool only, without its input or output. Every call in a directory [`cwd_filter`](https://docs.atuin.sh/latest/configuration/config/#cwd_filter) excludes is kept the same way.
- A command whose output is never stored is kept without its output: one [`command_filter`](https://docs.atuin.sh/latest/configuration/config/#command_filter) matches, one of Atuin's own credential commands (such as `atuin key` and `atuin login`), or another tool's that prints a credential, such as `gh auth token` or `kubectl get secret`.
- A file holding credentials (`.env`, `~/.ssh/id_ed25519`, `~/.aws/credentials`, any of your [`sensitive_files`](https://docs.atuin.sh/latest/configuration/config/#sensitive_files)) is never captured: a call that reads one, or a command naming one, is kept without its output, and a call that writes to one without what it wrote.
- Codex runs its tools through a script, and each command and patch in the script is judged as above. A script Atuin can't read in full (one that builds a command or a file name as it runs) is kept as the name of its tool only. The commands it runs still reach your history, filtered, through [Codex's hooks](https://docs.atuin.sh/latest/guide/agent-hooks/#codex).

Text that can't be redacted quickly isn't kept. To keep more out, see [Keeping Secrets Out of Atuin](https://docs.atuin.sh/latest/guide/excluding-commands/index.md).

Tool calls can be a lot of your codebase, not just your conversations. To keep only the name of each tool called (and whether the call failed), and no diffs, set `capture_tools = false` under `[threads]`:

```
[threads]
enabled = true
capture_tools = false
```

These settings, and the filters above, apply to threads captured or imported after the daemon restarts. Threads already captured keep what they had.

## Searching

```
atuin threads search "flaky test"
```

- Each word of the query matches a whole word: `atuin threads search "migration"` finds threads mentioning migration, but `"migr"` doesn't. The `atuin resume` picker searches as you type, so there the last word also matches as a prefix once it's at least two characters long.
- Quoted words, as in the example above, match only together, in that order. Unquoted, `atuin threads search flaky test` finds both words anywhere.
- An empty query (`atuin threads search ""`) lists the newest threads first, rather than returning nothing.
- `--harness` limits the search to one agent.

## Deleting threads and messages

Run `atuin threads list` to find a thread ID. To remove one message, run `atuin threads show` with the thread ID and copy the short ID beside the message's timestamp. Replace the example IDs below with yours.

```
atuin threads show 1badcafe
atuin threads delete 1badcafe --message a1b2c3d4
atuin threads delete 1badcafe
atuin threads delete 9fe8a741 70b4a287 --dry-run
```

A short ID must identify just one thread or, for `--message`, one message within that thread. If a thread ID is ambiguous, use the full `atuin_id` from `atuin threads list --style json`. For a message, use the full `id` from `atuin threads show 1badcafe --style json`. You can also use a harness's thread ID or `latest` for the most recently active thread.

To select a group, combine any of `--workspace`, `--harness` and `--before`. The thread must match every filter. This example previews Codex threads whose recorded working directory is in the current directory or below it and whose last activity was strictly before the specified time.

```
atuin threads delete --workspace . --harness codex --before 2026-11-01T00:00:00Z --dry-run
```

- `--dry-run` lists the selection without deleting anything. Running a new command selects again. Use `--all --dry-run` to preview every local thread.
- Without `--dry-run`, Atuin asks for confirmation. Pressing Enter cancels. Use `--yes` to skip the prompt, including in scripts.
- Deleting one message keeps the rest of the thread open for new replies. If you delete a tool call, Atuin withholds any output that arrives for that call later. If you delete the last known working directory, Atuin withholds tool inputs and outputs until the agent supplies a directory. Deleting a thread also stops Atuin from capturing new messages with that same agent and session ID. A separately identified fork or subagent survives unless you select it too.

Deletion takes effect locally, including offline. With [sync](https://docs.atuin.sh/latest/guide/sync/index.md) enabled for Threads, other updated devices apply the deletion when they sync. They receive the exact selection, so the filters won't remove a new thread that matches later. Re-importing the same transcript or rebuilding the index won't bring the deleted items back. You can't undo a deletion.

**This affects your personal Threads.** Your agent's own transcript, copies you shared elsewhere and text quoted in other messages stay in place. Resuming an agent's existing local transcript can still show that text. Older Atuin versions can still show deleted messages. Encrypted sync history and backups can retain their contents.

## Resuming

`atuin resume` (or [a key bound to it](https://docs.atuin.sh/latest/configuration/key-binding/#thread-resume-key)) opens a picker over your threads. It works like the history search: type to search, `Ctrl`+`O` inspects the selected thread, and `Esc` leaves. `atuin threads resume` is the same command, under its longer name.

`Ctrl`+`T` opens `atuin resume` when `threads.enabled` is true. This key might replace your shell's built-in `transpose-chars` binding in emacs mode. To disable the keybinding, set `bind_ai_resume = false` in your config, or run `atuin setup --only --no-ai-resume`.

To bind the `resume` widget yourself, add these lines after the `atuin init` line:

```
bindkey -M emacs '^T' atuin-ai-resume
bindkey -M viins '^T' atuin-ai-resume-viins
bindkey -M vicmd '^T' atuin-ai-resume-vicmd
```

```
atuin-bind -m emacs      '\C-t' atuin-ai-resume-emacs
atuin-bind -m vi-insert  '\C-t' atuin-ai-resume-viins
atuin-bind -m vi-command '\C-t' atuin-ai-resume-vicmd
```

```
bind ctrl-t _atuin_ai_resume
bind -M insert ctrl-t _atuin_ai_resume
```

Through the widget, the command it picks lands in your shell, as with the history search.

Each thread is two lines: its title (`untitled` when it has none), then, dimmed, when it was last active, its agent (`CC`, `CX`, `OC` or `PI`), where it ran (its repository, branch and, for a thread recorded on another machine, that machine, by the end of its host id), and how many messages it has. Newest first, the threads are grouped under a heading for each day, the top one staying in sight as you scroll; with search text they're ranked by relevance instead.

```
Today ──────────────────────────────────────────────
  Add an interactive resume picker to atuin ai
  ● now · CC · atuin · ai-resume · 142 msgs
```

The scopes are listed beside the query, the one shown highlighted: `all` threads (where the picker opens), the current `repo`'s, its `branch`'s, the current `dir`'s, and this machine's (`host`). `Ctrl`+`R` moves to the next. `repo` and `branch` are left out outside a git repository, and `branch` on a detached `HEAD`.

The help line says what the keys do to the selected thread.

Words in the query of the form `filter:value` narrow the search further, and show as chips in the input:

- `agent:<name>` (or `a:<name>` for short): only that agent's threads, with `claude-code` (or `claude`, `cc`), `codex` (`cx`), `opencode` (`oc`), `kimi` (`km`) or `pi` among the choices. `Ctrl`+`T` cycles through them in turn, and back to all agents.
- `m:<model>`: only threads whose model contains this, as in `m:opus`.
- `b:<branch>`: only threads on this git branch.

Put a `\` before a word to search for it as text instead (`\b:main`).

The preview under the list starts with how many forks the session has, if any:

```
       2 forks
first  …
last   …
```

At first the preview shows a line or two of the first prompt, the match and the last reply. Scroll it to read them in full, one after another: with the mouse wheel over it, or with `Shift`+`Down` and `Shift`+`Up` (a line) and `Shift`+`Page Down` and `Shift`+`Page Up` (a page). `Alt` works in place of `Shift`, for terminals that keep shift and the arrows for themselves. Scroll back to the top for the overview again.

On a wide terminal (120 columns or more) the pane beside the list, and Inspect, show the whole conversation instead: your prompts and the agent's replies under their headings, with each run of tool calls folded into a line (`⚙ Read ×3 · Edit`). With search text it opens at the message that matched, the query's words highlighted; otherwise at the start. It scrolls with the same keys. The wheel over the list moves the selection, as in the history search, and a scrollbar shows when there's more than fits.

While the picker has the mouse, your terminal can't select text the usual way. Most terminals still select with `Shift` held while you drag (`Option` in iTerm2, `Fn` in macOS Terminal). To leave the mouse to the terminal (the top-level `no_mouse = true` does the same for both the picker and the history search):

```
[threads]
mouse = false
```

- Forks of a session (including Claude Code `--resume` copies, and continuations in another agent) are grouped under it. Inspect (`Ctrl`+`O`) lists them, and `C` there expands the list.
- Subagents aren't listed at all, as they can't be resumed. A search that matches something a subagent said still finds the session it worked for, and `atuin resume <subagent-id>` resumes that session. Atuin records whether a child session is a subagent, a fork or a continuation as it captures it. Sessions captured by older versions don't say, and for Codex and opencode nearly all such children are subagents, so the picker treats them as such (they still resume by id). A Kiro subagent's id is the bare id Kiro files it under, without the `sess_` prefix its parent's has.

Once you choose a thread, with `Enter` (or `Tab` to edit the command first), Atuin asks where to resume it, under the thread in the list, the two in a border:

```
╭─────────────────────────────────────────────────────────╮
│  Add an interactive resume picker to atuin ai           │
│  ● now · CC · atuin · ai-resume · 142 msgs              │
│  > 1 Claude Code  resume                                │
│    2 Claude Code  fork: new session, same history       │
│  Continue in ──────────────────────────────────         │
│    3 Codex                                              │
│    4 opencode                                           │
╰─────────────────────────────────────────────────────────╯
```

The help line says what the keys do there: `Enter` resumes (or edits, opened with `Tab`), `Tab` edits the command first, and `Esc` goes back.

- The session's own agent comes first and is already selected, so `Enter` `Enter` resumes it. If the session was recorded on another machine, or its transcript was deleted, Atuin writes the transcript back out from the synced messages before resuming it ("from sync").
- Right under it, forking writes the session out as a new session of the same agent, with the same history, tool calls and all, and resumes that. The original is left as it is. The fork is linked to it the way the agent links its own forks (Claude Code's and Kimi Code's `forkedFrom`, Codex's `forked_from_id`, Grok Build's `parent_session_id`, Hermes Agent's `_branched_from`, Kiro's `parentSessionId`, Pi's `parentSession`, Antigravity's parent reference; Copilot's start event gets a note it keeps; opencode gets a line it keeps from the model), so it's grouped under the original, with an Atuin id of its own. It keeps the original's title. In Hermes Agent, it gets the next of its line, `#2`. Pi names the original by its file, so a Pi session that isn't on this machine is written out first. Forking is selected instead of the original when the original can't resume here, or its agent has it open on this machine. Sessions with no messages can't be forked.
- Every other agent installed on this machine follows. Picking one continues the session there as a new session: the conversation carries over, and so do the tool calls captured with their input and output (`capture_tools`), with what they returned. Each becomes the new agent's own tool where it has one that does the same (a shell command, reading, writing or editing a file, a search), and stays the tool it was otherwise: the agent reads it, it just can't call it again. Calls captured without their input, calls that never got a result, and web searches the model's provider ran itself become notes in the text, and reasoning is dropped. The new session opens with a note to the agent naming the session it continues, by its own agent's id and its Atuin id. In Pi and Hermes Agent, the note opens the first prompt, so you see it too. Agents that aren't installed aren't listed, and with nothing else to offer (no other agent installed, and a session that can't be forked) `Enter` resumes straight away.
- If the session's own agent can't resume it here (an agent that isn't installed, or a session whose transcript is here but whose directory is gone, for an agent that needs it), its line is dimmed with the reason, and the next one is selected instead.

A session keeps one id on every machine. When you resume one in its own agent and its transcript is on this machine, Atuin first catches it up with the synced messages:

- If the session continued on another machine since, the messages this copy lacks are appended to it, and it resumes in place. The status line says `caught up: 12 messages from @3f9a12bc`.
- If this copy is up to date, or went on past the newest messages along the same branch, it resumes unchanged.
- Otherwise Atuin writes nothing and asks, with the chooser saying why: when the agent is running this session here (`Claude Code is running this session here`), when this copy went another way than the newest messages, when it has messages sync hasn't got, or when this copy can't be caught up (`couldn't catch up: ...`). Its first line resumes this copy unchanged, and a fork line for each branch of the session, newest first, forks from that branch (`fork @3f9a12bc's · +11 since they split · 20m ago`). With the agent running here, the newest fork is selected.
- When this copy went another way, sync holds every message of it, and the agent isn't running it here, a switch line for each other branch comes after the first line (`switch to @3f9a12bc's · replaces this copy, yours stays in atuin`). It moves this copy onto that branch, in place, under the same session id, and resumes it. The history this copy shares with that branch stays exactly as it was, and the messages this copy went on with are taken out. The branch's messages since the two split are added from sync, so, like a restore, they carry what Atuin keeps of them: the conversation and which tools were called, but not the other machine's tool input and output, or its images. Before anything changes, your copy is saved whole to `ai/switched/<agent>/` in Atuin's data directory, where no agent lists it, and the status line says where: `switched to @3f9a12bc's branch: 24 messages (your copy is at ...)`. Atuin never deletes these copies. The branch this copy was on stays in Atuin too, so forking it brings it back. Claude Code, Codex, Copilot, Grok Build, Kiro and Pi sessions can switch. These can only fork, and get no switch line: a Codex session that was reverted, so its history spans several files, or that Codex wrote in its older format; a Pi session file Pi hasn't opened since version 2 of its format; and opencode sessions, which live in a database. Hermes Agent and Antigravity sessions are neither caught up nor switched, since they take only new sessions from Atuin: a copy behind, or gone another way, forks. Grok Build 2.0 ("unified") sessions catch up and switch in Grok Build's own database. Grok Build shows the messages Atuin adds like its own. Shell commands, file reads, globs and edits show as Grok Build's own tools, edits with their diffs; other tool calls show as calls of an `atuin` MCP server. A switch can't cut into what Grok Build copied from a session it kept before version 2, so a branch that leaves there forks.

Atuin never merges branches, and never writes to a session its agent has open. Claude Code, Copilot, and Codex where it keeps session locks, say which session they have open. Kiro says while a turn runs (its header's status), and so does Hermes Agent (a turn's lease in its database). Antigravity holds a lock on `presence/<id>.lock` while a conversation is open, and Grok Build 2.0 holds a lock on `agent-host/session-writers/<id>.lock`. Grok Build 1.0, opencode, Pi, Kiro between turns and other Codex installs don't, so Atuin treats a session as possibly open, and doesn't catch it up, while one of that agent's processes works in the session's directory or below it: the directory this copy records, or else where the session works on this machine. A process elsewhere counts when its command line names the session (`grok --resume <id>`, `opencode -s <id>`, `codex resume <id>`, `pi --session <file>`). While the session's transcript has changed in the last two minutes, any running process of that agent counts, wherever it works.

A session written back out from sync, or continued in another agent, resumes in the directory the session ran in when that exists here. Otherwise, when you're in a checkout of a repository with the same name, it resumes in the same place in that checkout (or at its root), and otherwise in the current directory. The picker says which. A Kiro session Atuin writes opens in Kiro's default agent profile (`kiro-cli agent set-default`, else `vibe`): Kiro resumes a session in the profile its header names, whatever `--agent` says.

In the chooser, `Up` / `Down` (or `K` / `J`) move, `F` moves to the fork, a digit picks that line, and `Esc` goes back to the list. `Enter` does what the key that opened the chooser did: it resumes, and after `Tab` it edits. `Tab` in the chooser always edits. `Ctrl`+`Y` copies the command.

`Ctrl`+`X` in the list or Inspect opens the chooser with the fork selected (`Shift`+`F` in vim's normal mode, `F` in Inspect).

To resume in the session's own agent straight away, without the chooser:

```
[threads]
resume_chooser = false
```

The chooser still opens for a session its own agent can't resume.

From the command line, `atuin resume <id>` resumes a session in its own agent directly (an id prefix works too), writing it out from sync first when it isn't on this machine, and `atuin resume <id> --in codex` continues it in another (`claude-code`, `codex`, `copilot`, `antigravity`, `grok`, `hermes`, `kiro`, `opencode`, `pi`, `omp` or `vibe`; `claude` is short for `claude-code` wherever Atuin takes an agent's name, `agy` for `antigravity`, and `kiro-cli` for `kiro`). `atuin resume <id> --fork` forks it. It catches the session up with sync as the picker does, and fails when that needs a choice, saying which: `--as-is` resumes this copy unchanged, `--switch` switches it to another branch, and `--fork` forks it from its newest branch. `--branch` picks the branch to catch up to, to switch to, to fork from, or to continue with `--in`: `this`, `@<host id>`, or the start of the id the error lists. A session that went different ways on several machines needs `--branch` with `--in`, and with `--switch` when more than one branch could be switched to; without it, Atuin lists the branches to choose from. `--as-is`, `--switch` and `--branch` need an id that names a single session: when it names several, Atuin lists them and asks you to be more specific. `--print` prints the command instead of running it.

The id can be the agent's own, or the thread's Atuin id, which Inspect and the MCP threads tools show. An Atuin id is a UUIDv7, written as 32 hex digits like a history id. It's fixed when Atuin first records the session, and is the same for every agent and on every machine. Its first 12 digits are when the session started, so a prefix needs more digits than that to name a single session.

## Settings

The picker follows the history search's `style`, `invert`, `show_preview`, `max_preview_height`, `keymap_mode` and theme settings. `Enter` always resumes, whatever `enter_accept` says. Its own go under `[threads]`:

```
[threads]
## The filter the picker opens in: "global" (the default), "workspace", "host",
## "directory" or "branch". "workspace" and "branch" open in "global" outside a
## git repository, "branch" opens in "workspace" on a detached HEAD, and
## "workspace" opens in "global" when the workspace has no threads at all.
## `--filter-mode` overrides it.
filter_mode = "global"

## Height of the inline picker; 0 for fullscreen. Defaults to the top-level
## inline_height. `--inline-height` overrides it.
inline_height = 40

## Take the mouse (see above). Defaults to the top-level no_mouse.
mouse = true
```

To resume an agent's sessions with a command of your own in place of the built-in one, give a template per agent under `[threads.resume]` (`claude`, `codex`, `copilot`, `grok`, `hermes`, `kiro`, `opencode`, `pi`, `omp`, `vibe`, `amp`, `kimi` or `antigravity`). It runs after `cd -- <cwd> &&`, with these substituted:

- `{id}`: the agent's own id for the session;
- `{path}`: the session's transcript on this machine (for a session written back out from sync, the one Atuin wrote);
- `{cwd}`: the directory the session worked in.

```
[threads.resume]
claude = "claude --resume {id} --model opus"
codex = "rex run -c {cwd} -- ~/.config/rex/scripts/start-agent.sh codex resume {id}"
pi = "pi --session {path}"
```

Atuin expands `~` on its own or at the start of a path like `~/bin`. It also expands environment variables like `$HOME` and `${HOME}`. If a variable is unset, Atuin reports an error unless you supply a default such as `${EDITOR:-vi}`.

Double quotes allow variables to expand and keep `~` literal. To pass both literally, use single quotes inside the template, as in `'$HOME'` or `'~/bin'`. You can also escape them with a backslash. In a double-quoted TOML string, write `\\$HOME` or `\\~/bin`.

Atuin then fills in `{id}`, `{path}` and `{cwd}`. Each value stays in its word, even if it contains spaces, `$` or `~`. Leave the placeholders unquoted and avoid passing them through another shell (`sh -c "..."`), which could split or expand them. Give the program's path or a name in `PATH`. Atuin can't look up shell aliases or functions.

Before `[threads]`, these settings were `capture_sessions` and `capture_tools` under `[ai]`, and the picker's under `[ai.sessions]`. Those still work for any setting `[threads]` doesn't set, as do the old `atuin ai session` and `atuin ai resume` commands.

## Rebuilding the index

The index is derived entirely from the record store. If it ever looks wrong or incomplete, rebuild it:

```
atuin store rebuild threads
```

The daemon deletes the index and replays every thread record into it in the background (`atuin threads` waits for it meanwhile), so this needs the daemon enabled. `atuin resume` doesn't wait: it stays usable, and its status row says how far the rebuild has got, as its results may be incomplete until it finishes. `atuin store purge` and `atuin store pull --force` do the same after deleting records, and commands that re-encrypt the records (`atuin store rekey`, `atuin login`) have the daemon replay them the next time it starts.

If `atuin resume` reports that the threads database is at an older schema version, the running daemon is an older Atuin than the command: restart it (`atuin daemon restart`) so it upgrades the database. If it reports that the threads database was made by another build of Atuin (a development build, say), the daemon deletes it and rebuilds it from the record store when it starts: restart it (`atuin daemon restart`), and threads reappear as the rebuild replays them.
