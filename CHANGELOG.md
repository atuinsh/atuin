# Changelog

All notable changes to this project will be documented in this file.

## 18.30.1

### Bug Fixes

- *(clipboard)* Also send OSC 52 when copying in tmux ([#5129](https://github.com/atuinsh/atuin/issues/5129))
- *(inspector)* Keep exit counts visible on short bars ([#4201](https://github.com/atuinsh/atuin/issues/4201))
- *(nushell)* Redraw multi-line prompts in place after search ([#2979](https://github.com/atuinsh/atuin/issues/2979))
- *(search)* Keep running commands out of --exclude-exit 0 ([#4054](https://github.com/atuinsh/atuin/issues/4054))
- *(threads)* Replace a smolqlite database whose message metadata is damaged ([#5112](https://github.com/atuinsh/atuin/issues/5112))


### Documentation

- Document history list --timezone and -f ([#4508](https://github.com/atuinsh/atuin/issues/4508))


### Performance

- *(linux)* Use jemalloc in the musl binaries ([#5120](https://github.com/atuinsh/atuin/issues/5120))
- *(release)* Build ratatui at opt-level 3 ([#5121](https://github.com/atuinsh/atuin/issues/5121))
- *(server)* Batch record inserts ([#4933](https://github.com/atuinsh/atuin/issues/4933))


### Refactor

- *(clipboard)* Split into backends, and copy through tmux ([#5118](https://github.com/atuinsh/atuin/issues/5118))
- *(deps)* Bump ws from 8.23.0 to 8.23.4 in /integrations/ai-harness in the npm_and_yarn group across 1 directory ([#5116](https://github.com/atuinsh/atuin/issues/5116))


### Testing

- Fix two flaky daemon tests and explain pty-proxy timeouts ([#5127](https://github.com/atuinsh/atuin/issues/5127))


### Bench

- *(client)* Keep the databases the same size between iterations ([#5117](https://github.com/atuinsh/atuin/issues/5117))
- *(search)* Time to the first frame and to the first result ([#5126](https://github.com/atuinsh/atuin/issues/5126))
- *(server)* Requests that a sync sends ([#5111](https://github.com/atuinsh/atuin/issues/5111))
- *(sync)* Build history from a sync with thread messages ([#5128](https://github.com/atuinsh/atuin/issues/5128))
- The paths that people hit most ([#5113](https://github.com/atuinsh/atuin/issues/5113))


## 18.30.0

### Upgrade Notes

- After this version has opened your history, 18.29.0 can't open it anymore. If you might want to go back, first back up your Atuin data directory.
- `%`, `_`, `*`, `?` and `[` match literally in fulltext and fuzzy search. For patterns, use a regex such as `r/^git (push|pull)/`.
- `atuin search` rejects `--limit 0`, and negative values of `--limit` and `--offset`. To get every match, leave `--limit` out.
- `[threads.resume]` templates now expand `~` and environment variables. If a template needs a literal `$`, as in `sh -c '... "$1"'`, put it in single quotes. A variable that isn't set is an error, unless you give it a default such as `${VAR:-default}`.
- You can log in to Atuin Hub with an API token, for example on a server or in CI: `atuin login --token - < token.txt`, or set `ATUIN_API_TOKEN`. You still need your encryption key. A token gives full access to your account and doesn't expire, so keep it secret.


### Bug Fixes

- *(atuin-pty-proxy)* Restore Ghostty zsh integration inside the PTY proxy ([#4556](https://github.com/atuinsh/atuin/issues/4556))
- *(common)* Lock SQLite migrations across processes ([#4736](https://github.com/atuinsh/atuin/issues/4736))
- *(doctor)* Report the configured sync target in auth_state ([#5072](https://github.com/atuinsh/atuin/issues/5072))
- *(hooks)* Support native Copilot tool events ([#5073](https://github.com/atuinsh/atuin/issues/5073))
- *(login)* Ignore an empty ATUIN_API_TOKEN ([#5104](https://github.com/atuinsh/atuin/issues/5104))
- *(pty-proxy)* Keep Ghostty's Zsh integration off if it was off ([#5103](https://github.com/atuinsh/atuin/issues/5103))
- *(resume)* Expand shell syntax in resume templates ([#4984](https://github.com/atuinsh/atuin/issues/4984))
- *(search)* Match `[`, `*` and `?` literally in uppercase terms ([#5024](https://github.com/atuinsh/atuin/issues/5024))
- *(search)* Keep every match when paging a fuzzy search ([#5099](https://github.com/atuinsh/atuin/issues/5099))
- *(threads)* Keep the summary and conversation when continuing a long thread in another agent ([#5044](https://github.com/atuinsh/atuin/issues/5044))
- *(threads)* Capture Antigravity Desktop and Gemini for Mac sessions ([#5056](https://github.com/atuinsh/atuin/issues/5056))
- *(threads)* Close a damaged database before replacing it on Windows
- *(threads)* Limit how deep a Codex exec script can nest ([#5081](https://github.com/atuinsh/atuin/issues/5081))
- *(threads)* Resolve a session id without listing every session ([#4935](https://github.com/atuinsh/atuin/issues/4935))
- *(threads)* Limit redaction by size, not by time ([#5094](https://github.com/atuinsh/atuin/issues/5094))
- *(threads)* Replace a smolqlite database whose schema is damaged ([#5097](https://github.com/atuinsh/atuin/issues/5097))
- *(threads)* Wait for a VACUUM before recovering threads ([#5100](https://github.com/atuinsh/atuin/issues/5100))
- *(threads)* Match nothing when a search has only punctuation ([#5102](https://github.com/atuinsh/atuin/issues/5102))
- *(watchers)* Fall back to polling when file notifications fail ([#5054](https://github.com/atuinsh/atuin/issues/5054))
- *(windows)* Give release builds an 8 MiB stack ([#5105](https://github.com/atuinsh/atuin/issues/5105))
- *(zsh)* Set the session id before Zsh 5.3 ([#5101](https://github.com/atuinsh/atuin/issues/5101))
- Stack overflow on Windows ([#5062](https://github.com/atuinsh/atuin/issues/5062))
- Daemon autostart on Windows blocking first command ([#4328](https://github.com/atuinsh/atuin/issues/4328))
- Support macOS 12 and stop editing smolqlite's checkpoints ([#5076](https://github.com/atuinsh/atuin/issues/5076))
- Exit quietly when the reader of stdout goes away ([#5108](https://github.com/atuinsh/atuin/issues/5108))


### Documentation

- *(threads)* Put the installer and quickstart on the Threads page
- Give shell history and Atuin Threads separate quickstarts ([#5036](https://github.com/atuinsh/atuin/issues/5036))
- Leave Atuin Hub out of public docs until general availability ([#5038](https://github.com/atuinsh/atuin/issues/5038))


### Features

- *(login)* Log in to Atuin Hub with an API token ([#5095](https://github.com/atuinsh/atuin/issues/5095))
- *(search)* Add --filter-modes for ordered multi-mode history search ([#3535](https://github.com/atuinsh/atuin/issues/3535))
- *(search)* Support passing `--limit` to `atuin search --delete` ([#3184](https://github.com/atuinsh/atuin/issues/3184))
- *(threads)* Replace SQLite FTS with a rebuildable Tantivy index ([#5011](https://github.com/atuinsh/atuin/issues/5011))
- *(threads)* Sync personal thread and message deletions ([#5053](https://github.com/atuinsh/atuin/issues/5053))
- *(threads)* Let active agents message each other locally ([#5055](https://github.com/atuinsh/atuin/issues/5055))
- *(threads)* Support Kimi Code sessions ([#5040](https://github.com/atuinsh/atuin/issues/5040))


### Miscellaneous Tasks

- Refresh stable docs without cutting a CLI release ([#5037](https://github.com/atuinsh/atuin/issues/5037))
- Abort on panic in the released client ([#5078](https://github.com/atuinsh/atuin/issues/5078))
- Bump openssl-src to 400.1.1 and notify to 9.0.1 ([#5107](https://github.com/atuinsh/atuin/issues/5107))


### Performance

- *(bash)* Generate UUIDv7 ATUIN_SESSION in-shell on Bash 5.1+ ([#5084](https://github.com/atuinsh/atuin/issues/5084))
- *(client)* Speed up live history count and user-filtered search ([#5028](https://github.com/atuinsh/atuin/issues/5028))
- *(client)* Stop directory and session searches from rescanning their rows ([#5082](https://github.com/atuinsh/atuin/issues/5082))
- *(daemon)* Build the fuzzy search at opt-level "s" ([#5106](https://github.com/atuinsh/atuin/issues/5106))
- *(record)* Avoid full index scan in sqlite status ([#4998](https://github.com/atuinsh/atuin/issues/4998))
- *(release)* Optimise cold crates for size ([#5083](https://github.com/atuinsh/atuin/issues/5083))
- *(search)* Show recent commands as they load ([#5043](https://github.com/atuinsh/atuin/issues/5043))
- *(search)* Find the shortest fuzzy match without a prefix table ([#5057](https://github.com/atuinsh/atuin/issues/5057))
- *(search)* Avoid rescanning overlapping fuzzy matches ([#5059](https://github.com/atuinsh/atuin/issues/5059))
- *(threads)* Reclaim free pages after large sidecar migrations ([#5010](https://github.com/atuinsh/atuin/issues/5010))
- *(threads)* Build the harness tools' blocking and watcher code once
- *(threads)* Index turn ids only on rows that have one ([#4972](https://github.com/atuinsh/atuin/issues/4972))
- *(threads)* Store model calls without a rowid ([#4976](https://github.com/atuinsh/atuin/issues/4976))
- *(zsh)* Generate UUIDv7 ATUIN_SESSION in-shell ([#5091](https://github.com/atuinsh/atuin/issues/5091))
- Stop exporting symbols from the macOS binary ([#5074](https://github.com/atuinsh/atuin/issues/5074))


### Refactor

- *(deps)* Bump debian from bookworm-20261123-slim to bookworm-20261218-slim ([#5070](https://github.com/atuinsh/atuin/issues/5070))


### Testing

- *(wrapped)* Fix player tests under cargo test --release and one test thread ([#5050](https://github.com/atuinsh/atuin/issues/5050))


### Bench

- *(client)* Search the history database ([#5096](https://github.com/atuinsh/atuin/issues/5096))
- *(daemon)* Fuzzy search with criterion and CodSpeed ([#5085](https://github.com/atuinsh/atuin/issues/5085))
- Result ranking, history records and encryption ([#5086](https://github.com/atuinsh/atuin/issues/5086))


## 18.29.0

### Bug Fixes

- *(common)* Retry opening database when locked by another connection ([#5006](https://github.com/atuinsh/atuin/issues/5006))
- *(daemon)* Keep history available while the threads database migrates ([#5014](https://github.com/atuinsh/atuin/issues/5014))
- *(history)* ANALYZE on rebuild ([#5012](https://github.com/atuinsh/atuin/issues/5012))
- *(mcp)* Forward complete thread results and capture OpenCode tool errors ([#4968](https://github.com/atuinsh/atuin/issues/4968))
- *(mcp)* Search threads selectively and bound transcript pages
- *(mcp)* Recover from daemon version mismatches without dropping the session ([#4981](https://github.com/atuinsh/atuin/issues/4981))
- *(search)* Rank exact terms above spread-out fuzzy matches ([#5019](https://github.com/atuinsh/atuin/issues/5019))
- *(setup)* Warn when an agent's existing MCP server can't be updated ([#4979](https://github.com/atuinsh/atuin/issues/4979))
- *(threads)* Keep messages written after a delete from looking idle ([#5022](https://github.com/atuinsh/atuin/issues/5022))
- *(threads)* Truncate the WAL once readers let go of it ([#5021](https://github.com/atuinsh/atuin/issues/5021))


### Documentation

- *(atuin)* Fix Vale spelling error in the MCP guide
- *(readme)* Introduce shell history and Atuin Threads side by side ([#5009](https://github.com/atuinsh/atuin/issues/5009))


### Features

- *(daemon)* Native Atuin Interrupt engine in atuin-daemon
- *(threads)* Add atuin threads setup to connect MCP, install the mod and import conversations ([#5000](https://github.com/atuinsh/atuin/issues/5000))
- *(threads)* Compress message content with smolqlite ([#4957](https://github.com/atuinsh/atuin/issues/4957))
- *(threads)* Runtime feature-flag smolqlite ([#5020](https://github.com/atuinsh/atuin/issues/5020))


### Miscellaneous Tasks

- Run macOS jobs on Buildkite hosted queues again ([#4985](https://github.com/atuinsh/atuin/issues/4985))
- Say "in `PATH`" instead of "on `PATH`" ([#4980](https://github.com/atuinsh/atuin/issues/4980))


### Performance

- *(mcp,hub)* Use buffered I/O when writing to tool cache ([#5003](https://github.com/atuinsh/atuin/issues/5003))
- *(threads)* Drop the unused index on message ids ([#4975](https://github.com/atuinsh/atuin/issues/4975))


### Refactor

- *(client)* Add/improve time range parsing utilities ([#4971](https://github.com/atuinsh/atuin/issues/4971))
- *(deps)* Bump interim from 0.2.1 to 0.2.3 ([#4993](https://github.com/atuinsh/atuin/issues/4993))
- *(deps)* Bump prost-types from 0.14.3 to 0.14.6 ([#4992](https://github.com/atuinsh/atuin/issues/4992))
- *(deps)* Bump sqlx from 0.9.0 to 0.9.1 ([#4995](https://github.com/atuinsh/atuin/issues/4995))


### Testing

- Trim redundant tests ([#5017](https://github.com/atuinsh/atuin/issues/5017))


### Build

- *(deps)* Bump serde to 1.0.230 ([#5016](https://github.com/atuinsh/atuin/issues/5016))


## 18.28.0

### Bug Fixes

- *(bash)* Silence stty error when stdin isn't a terminal ([#4950](https://github.com/atuinsh/atuin/issues/4950))
- *(hermes)* Emit usage rows for cache_write and reasoning tokens ([#4929](https://github.com/atuinsh/atuin/issues/4929))
- *(login)* Hide the encryption key while it is typed ([#4967](https://github.com/atuinsh/atuin/issues/4967))
- *(opencode)* Handle pre-1.3 imports, untitled v2 sessions, and JSONC MCP configs ([#4921](https://github.com/atuinsh/atuin/issues/4921))
- *(sync)* Index gaps result in repeated uploads of the same record ([#4953](https://github.com/atuinsh/atuin/issues/4953))
- *(threads)* Ordering of rows with the same timestamp ([#4946](https://github.com/atuinsh/atuin/issues/4946))
- *(threads)* Checkpoint 16 KiB-page sidecars as often as 4 KiB ones ([#4966](https://github.com/atuinsh/atuin/issues/4966))
- *(wrapped)* Show oldest and youngest habits for ages in the middle ([#4948](https://github.com/atuinsh/atuin/issues/4948))
- Cli command errors being printed twice ([#4943](https://github.com/atuinsh/atuin/issues/4943))


### Features

- *(ai)* Capture and resume Grok Build 2.0 unified sessions ([#4909](https://github.com/atuinsh/atuin/issues/4909))
- *(client)* Replace atuin.lua's orgs with one org that may be a function ([#4947](https://github.com/atuinsh/atuin/issues/4947))
- *(common)* Report available disk space ([#4949](https://github.com/atuinsh/atuin/issues/4949))
- *(mcp)* Add a setting to turn off the feedback tool ([#4960](https://github.com/atuinsh/atuin/issues/4960))
- Reset your account and start over with a new key ([#4886](https://github.com/atuinsh/atuin/issues/4886))


### Miscellaneous Tasks

- Exclude screenshot requirement from greptile rules ([#4952](https://github.com/atuinsh/atuin/issues/4952))


### Performance

- *(threads)* Reduce future threads.db usage by 3%. ([#4964](https://github.com/atuinsh/atuin/issues/4964))
- *(threads)* Save 8.8% of storage in threads.db via binary UUIDs ([#4958](https://github.com/atuinsh/atuin/issues/4958))


### Refactor

- *(common)* Add `shell::login_shell_name` ([#4944](https://github.com/atuinsh/atuin/issues/4944))
- *(deps)* Bump notify from 8.2.0 to 8.2.2 ([#4899](https://github.com/atuinsh/atuin/issues/4899))
- *(deps)* Bump tree-sitter from 0.27.0 to 0.27.2 ([#4898](https://github.com/atuinsh/atuin/issues/4898))
- *(deps)* Bump indicatif from 0.18.4 to 0.18.6 ([#4896](https://github.com/atuinsh/atuin/issues/4896))


## 18.27.0

### Bug Fixes

- *(amp)* Map summary and redacted thinking blocks in push plugin ([#4919](https://github.com/atuinsh/atuin/issues/4919))
- *(common)* Split FTS5 match terms at NUL bytes ([#4871](https://github.com/atuinsh/atuin/issues/4871))
- *(copilot)* Keep interleaved call usage and match patches by path ([#4920](https://github.com/atuinsh/atuin/issues/4920))
- *(daemon)* Recognize `sh.brew.` Homebrew service labels ([#4872](https://github.com/atuinsh/atuin/issues/4872))
- *(daemon)* Retry loading the search index on failure ([#4884](https://github.com/atuinsh/atuin/issues/4884))
- *(hooks)* Support Claude Code PowerShell tool ([#4828](https://github.com/atuinsh/atuin/issues/4828))
- *(nu)* Avoid multiline keybinding commands ([#3880](https://github.com/atuinsh/atuin/issues/3880))
- *(pty-proxy)* Skip fish pty-proxy exec when invoked with -c, -C, or script ([#4879](https://github.com/atuinsh/atuin/issues/4879))
- *(pty-proxy)* Percent-decode a `unix://` REX_SERVER path ([#4903](https://github.com/atuinsh/atuin/issues/4903))
- *(pty-proxy)* Never replace the shell in a Rex terminal ([#4911](https://github.com/atuinsh/atuin/issues/4911))
- *(search)* Show ultracompact prompt for empty results ([#3588](https://github.com/atuinsh/atuin/issues/3588))
- *(wrapped)* Show the logotype in VS Code with its images off
- *(wrapped-gfx)* Match the cell film's top command titles and Escape in the game
- *(wrapped-gfx)* Keep collage art whole on big grids
- *(wrapped-gfx)* Play the cell film where the shader film would look or play badly
- *(wrapped-gfx)* Play the gfx film only in known-good terminals
- *(wrapped-gfx)* Refuse a tmux pane with several clients in gfx mode
- *(xonsh)* Ignore empty $ATUIN_HISTORY_ID in postcommand ([#3562](https://github.com/atuinsh/atuin/issues/3562))
- Retry transient record upload failures ([#3956](https://github.com/atuinsh/atuin/issues/3956))
- Create output dir (if not exists) for `gen_completions` command ([#3519](https://github.com/atuinsh/atuin/issues/3519))
- Honour store_failed for negative exit codes and daemon mode ([#3495](https://github.com/atuinsh/atuin/issues/3495))


### Documentation

- *(search)* What's new notes for 18.27.0 ([#4922](https://github.com/atuinsh/atuin/issues/4922))
- *(threads)* Fix statement about Vibe's hooks ([#4890](https://github.com/atuinsh/atuin/issues/4890))
- Require screenshots in pull requests that change the UI


### Features

- *(pty-proxy)* Read a Rex tab's output from Rex instead of proxying ([#4885](https://github.com/atuinsh/atuin/issues/4885))
- *(threads)* Interpret `since` durations in `atuin_threads_list` as "ago" ([#4873](https://github.com/atuinsh/atuin/issues/4873))
- *(wrapped-gfx)* Play atuin wrapped with GPU shaders over kitty graphics and sixel
- *(wrapped-gfx)* Draw kitty frames at the window's own pixels
- Add native mcfly import support ([#2847](https://github.com/atuinsh/atuin/issues/2847))
- Revamped end-of-year summary ([#4915](https://github.com/atuinsh/atuin/issues/4915))


### Miscellaneous Tasks

- Remove dead dotfiles, AI-agent, and unused helper code ([#4894](https://github.com/atuinsh/atuin/issues/4894))
- Run macOS jobs on the atuin-mac-small queue ([#4910](https://github.com/atuinsh/atuin/issues/4910))
- Build the Cachix-pushing macOS Nix build on hosted macos-large ([#4913](https://github.com/atuinsh/atuin/issues/4913))


### Performance

- *(deps)* Drop zstd's and tiny-bip39's unused default features
- *(history)* Lazily compile secret regexes and filter start in daemon ([#4907](https://github.com/atuinsh/atuin/issues/4907))
- *(search)* Highlight PowerShell on Windows only
- *(threads)* Speed up thread search and resume picker


### Refactor

- *(ai)* Make tool argument errors generic across tool definitions ([#4892](https://github.com/atuinsh/atuin/issues/4892))
- *(common)* Move shared helpers into atuin-common ([#4875](https://github.com/atuinsh/atuin/issues/4875))
- *(common)* Replace `duration_schema` bool with enum ([#4891](https://github.com/atuinsh/atuin/issues/4891))
- *(common)* Add `process::is_alive_u32` ([#4893](https://github.com/atuinsh/atuin/issues/4893))
- *(daemon)* Group services into a struct, and stop components when startup fails ([#4880](https://github.com/atuinsh/atuin/issues/4880))
- *(daemon)* Move output capture's GC and flusher into modules ([#4881](https://github.com/atuinsh/atuin/issues/4881))
- *(deps)* Bump palette from 0.7.6 to 0.7.7 ([#4900](https://github.com/atuinsh/atuin/issues/4900))
- *(hooks)* Split JSON hook edits into reusable steps ([#4877](https://github.com/atuinsh/atuin/issues/4877))
- *(hooks)* Replace string harness name with `AnyHarness` ([#4878](https://github.com/atuinsh/atuin/issues/4878))
- *(secrets)* Add `BuiltinSecrets` enum and read the clock less ([#4876](https://github.com/atuinsh/atuin/issues/4876))
- *(setup)* Split code into separate modules/functions, replace bool params with enums ([#4882](https://github.com/atuinsh/atuin/issues/4882))
- *(test)* Fix macOS clippy warning in `e2e_ai_resume_picker` ([#4889](https://github.com/atuinsh/atuin/issues/4889))


## 18.26.0

### Bug Fixes

- *(agent-integration)* Avoid race conditions and better rendering
- *(ai)* Link Antigravity workflow subagents to their parent ([#4864](https://github.com/atuinsh/atuin/issues/4864))
- *(ai-harness)* Call `atuin hub unshare` and `atuin hub share`
- *(ai-harness)* A close still queued names its orgs as @org links
- *(ci)* Record cache misses in the agent's current log format
- *(config)* Print parsed string values ([#4424](https://github.com/atuinsh/atuin/issues/4424))
- *(daemon)* Keep the octavo client open once octavo has been on here
- *(import)* Check ZDOTDIR when locating zsh history ([#4833](https://github.com/atuinsh/atuin/issues/4833))
- *(import)* Keep a literal \n in fish history commands ([#4825](https://github.com/atuinsh/atuin/issues/4825))
- *(import)* Convert Nushell SQLite durations to nanoseconds ([#4677](https://github.com/atuinsh/atuin/issues/4677))
- *(nu)* Preserve multiline Up navigation ([#4140](https://github.com/atuinsh/atuin/issues/4140))
- *(pty-proxy)* Errors when started in inaccessible cwd ([#4809](https://github.com/atuinsh/atuin/issues/4809))
- *(search)* Fuzzy ranking operator coverage ([#3818](https://github.com/atuinsh/atuin/issues/3818))
- *(search)* Handle narrow terminal widths ([#4682](https://github.com/atuinsh/atuin/issues/4682))
- *(search)* Show previews for commands truncated by custom columns ([#3601](https://github.com/atuinsh/atuin/issues/3601))
- *(secrets)* Redact credentials carried in cookies, API key headers and URL parameters ([#4697](https://github.com/atuinsh/atuin/issues/4697))
- *(setup)* Remember if a user disabled sync ([#4800](https://github.com/atuinsh/atuin/issues/4800))
- *(setup)* Show threads.db rebuild progress instead of waiting silently ([#4861](https://github.com/atuinsh/atuin/issues/4861))
- *(theme)* Fix low-contrast annotation color in default and autumn themes ([#3646](https://github.com/atuinsh/atuin/issues/3646))
- *(threads)* `atuin resume` confirmation dialog ([#4796](https://github.com/atuinsh/atuin/issues/4796))
- *(threads)* Drop doubled newlines from Vibe edit patches ([#4799](https://github.com/atuinsh/atuin/issues/4799))
- *(threads)* Read opencode 2.4 assistant parts from session_part rows ([#4813](https://github.com/atuinsh/atuin/issues/4813))
- *(threads)* Pair Copilot subagent events by agent id ([#4798](https://github.com/atuinsh/atuin/issues/4798))
- *(threads)* Keep Codex voice transcripts written as frames ([#4797](https://github.com/atuinsh/atuin/issues/4797))
- *(threads)* Status says Atuin Hub, and nothing about sharing when it is off
- *(threads)* Read Vibe transcript chunks stored gzip-compressed ([#4827](https://github.com/atuinsh/atuin/issues/4827))
- *(threads)* Count Copilot 1.0.115+ tokens by the usage record's accounting.usageId ([#4826](https://github.com/atuinsh/atuin/issues/4826))
- *(threads)* Use tempfile for OpenCode imports ([#4742](https://github.com/atuinsh/atuin/issues/4742))
- *(threads)* Skip Codex guardian-review sessions ([#4746](https://github.com/atuinsh/atuin/issues/4746))
- *(threads)* Keep each step's own time when continuing in another agent ([#4663](https://github.com/atuinsh/atuin/issues/4663))
- *(threads)* Recover lost Claude Code rows, Hermes tokens and Antigravity subagents ([#4863](https://github.com/atuinsh/atuin/issues/4863))
- *(threads)* Carry Codex exec script calls into other agents as their own tools ([#4664](https://github.com/atuinsh/atuin/issues/4664))
- Fix wrapped command if not full year ([#2557](https://github.com/atuinsh/atuin/issues/2557))
- Keep resume clipboard alive on X11 ([#4836](https://github.com/atuinsh/atuin/issues/4836))
- Defer early Bash binds like macro chain ([#2969](https://github.com/atuinsh/atuin/issues/2969)) ([#2970](https://github.com/atuinsh/atuin/issues/2970))
- Saturate the cache_creation sum in the Claude Code usage parser ([#4272](https://github.com/atuinsh/atuin/issues/4272))


### Documentation

- *(search)* Document the date format for `--before`/`--after` ([#3909](https://github.com/atuinsh/atuin/issues/3909))
- *(threads)* Add optimization note for future threads migrations ([#4862](https://github.com/atuinsh/atuin/issues/4862))
- Improve the README ([#4808](https://github.com/atuinsh/atuin/issues/4808))
- README adjustments ([#4822](https://github.com/atuinsh/atuin/issues/4822))
- Point canonical URLs at /latest/ and fix llms.txt links ([#4845](https://github.com/atuinsh/atuin/issues/4845))
- Fix the secret links in the server setup page ([#4846](https://github.com/atuinsh/atuin/issues/4846))


### Features

- *(account)* Ask for the new password twice on register and change-password ([#4858](https://github.com/atuinsh/atuin/issues/4858))
- *(ai)* Ask agents for feedback on every Atuin tool result ([#4855](https://github.com/atuinsh/atuin/issues/4855))
- *(ai-harness)* Native agent integrations
- *(ai-harness)* The /atuin pane
- *(ai-harness)* Improve statusbar
- *(ai-harness)* Communicate when threads are private
- *(ai-harness)* Generally useful /atuin pane
- *(ai-harness)* Thread search in the /atuin pane + resume in place
- *(docs)* Rebuild the docs site on Astro Starlight
- *(history)* Add --style json and ndjson to history list, last and search ([#4857](https://github.com/atuinsh/atuin/issues/4857))
- *(mcp)* Add atuin_submit_feedback tool ([#4782](https://github.com/atuinsh/atuin/issues/4782))
- *(search)* Index tool output and tool input as their own fields, split compound words, skip Atuin's own search calls
- *(setup)* Optional, experimental harness integration
- *(setup)* Install agent mods by default
- *(sync)* Add sync.mode config and setup flag ([#4850](https://github.com/atuinsh/atuin/issues/4850))
- *(threads)* `atuin threads status` and gRPC octavo service
- *(threads)* Who a new thread will be shared with, before its first message
- *(threads)* Add Google Antigravity CLI support ([#4851](https://github.com/atuinsh/atuin/issues/4851))
- *(workspace)* Show which orgs a directory's threads are shared with
- `atuin doctor` prints feature flags ([#4810](https://github.com/atuinsh/atuin/issues/4810))
- Standardize keybinding config and enable ctrl-t by default ([#4817](https://github.com/atuinsh/atuin/issues/4817))
- Add a bunch more secret patterns ([#3872](https://github.com/atuinsh/atuin/issues/3872))
- More accurate time in inspector ([#4622](https://github.com/atuinsh/atuin/issues/4622))


### Miscellaneous Tasks

- *(atuin)* Build atuin's main only on the nightly schedule
- *(atuin)* Check feature combinations on Linux only in PR builds
- *(atuin)* Check --all-features in the macOS tests job
- *(nix)* Enable aarch64-linux aarch64-darwin cachix ([#4829](https://github.com/atuinsh/atuin/issues/4829))
- Check that atuin builds without the ai feature ([#4811](https://github.com/atuinsh/atuin/issues/4811))
- Cache GitHub release downloads and commit Vale's packages, so GitHub rate limits can't fail CI ([#4849](https://github.com/atuinsh/atuin/issues/4849))
- Run cargo-deny only when a manifest or the lockfile changes
- Pin GitHub Actions dependencies in actions.lock ([#4859](https://github.com/atuinsh/atuin/issues/4859))


### Performance

- *(powershell)* Use native Guid.CreateVersion7 on PS 7.5+ for ATUIN_SESSION ([#4823](https://github.com/atuinsh/atuin/issues/4823))


### Refactor

- *(ai-harness)* Commonize utilities
- *(deps)* Bump rusqlite from 0.32 to 0.39 (bundled SQLite 3.51.3) ([#4814](https://github.com/atuinsh/atuin/issues/4814))
- *(deps)* Bump prost from 0.14.3 to 0.14.6 ([#4805](https://github.com/atuinsh/atuin/issues/4805))
- *(deps)* Bump libc from 0.2.190 to 0.2.191 ([#4806](https://github.com/atuinsh/atuin/issues/4806))
- *(deps)* Bump ref-cast from 1.0.25 to 1.0.27 ([#4751](https://github.com/atuinsh/atuin/issues/4751))
- *(deps)* Bump debian from bookworm-20261020-slim to bookworm-20261123-slim ([#4843](https://github.com/atuinsh/atuin/issues/4843))
- *(deps)* Bump tar from 7.5.23 to 7.5.24 in /integrations/ai-harness in the npm_and_yarn group across 1 directory ([#4854](https://github.com/atuinsh/atuin/issues/4854))
- *(deps)* Bump arboard from 3.6.1 to 3.7.0 ([#4629](https://github.com/atuinsh/atuin/issues/4629))
- *(deps)* Bump actions/setup-node from 6 to 7 ([#4844](https://github.com/atuinsh/atuin/issues/4844))
- *(deps)* Bump minijinja from 2.18.0 to 3.1.0 ([#4749](https://github.com/atuinsh/atuin/issues/4749))
- Fix `clippy -p atuin-common` warnings ([#4807](https://github.com/atuinsh/atuin/issues/4807))


### Testing

- *(common)* Use F_DUPFD in close_fds tests ([#4740](https://github.com/atuinsh/atuin/issues/4740))
- *(daemon)* Await rebuild progress via channel  ([#4739](https://github.com/atuinsh/atuin/issues/4739))
- *(threads)* Delay Grok turn-end test writes ([#4741](https://github.com/atuinsh/atuin/issues/4741))


### Build

- *(atuin,ai)* Remove the clipboard feature ([#4812](https://github.com/atuinsh/atuin/issues/4812))
  - **BREAKING**: remove the clipboard feature ([#4812](https://github.com/atuinsh/atuin/issues/4812))


### Dist

- Release a native Windows ARM64 build ([#4575](https://github.com/atuinsh/atuin/issues/4575))


## 18.25.1

### Bug Fixes

- *(config)* Rename `threads.capture` to `threads.enabled` ([#4785](https://github.com/atuinsh/atuin/issues/4785))
- *(setup)* Contrast on default Terminal.app ([#4780](https://github.com/atuinsh/atuin/issues/4780))
- *(setup)* Preserve line breaks in error messages ([#4784](https://github.com/atuinsh/atuin/issues/4784))
- *(setup)* Show the sign-in code to match against the Hub ([#4791](https://github.com/atuinsh/atuin/issues/4791))
- *(setup,common)* Keep stray log lines off the setup screen


### Features

- *(threads)* Support Mistral Vibe threads and MCP ([#4778](https://github.com/atuinsh/atuin/issues/4778))
- *(threads)* Change ctrl-] binding to ctrl-t ([#4786](https://github.com/atuinsh/atuin/issues/4786))


### Miscellaneous Tasks

- Enable `debug-embed` in `rust-embed` ([#4777](https://github.com/atuinsh/atuin/issues/4777))
- Update AGENTS.md disclosure instructions ([#4789](https://github.com/atuinsh/atuin/issues/4789))
- Fix/debug macOS tests ([#4790](https://github.com/atuinsh/atuin/issues/4790))


### Refactor

- *(deps)* Bump rmcp from 3.9.0 to 3.10.0 ([#4752](https://github.com/atuinsh/atuin/issues/4752))
- *(deps)* Bump tonic-prost from 0.14.6 to 0.14.9 ([#4750](https://github.com/atuinsh/atuin/issues/4750))


## 18.25.0

### Bug Fixes

- *(ai)* Parse SKILL.md frontmatter with CRLF line endings ([#4758](https://github.com/atuinsh/atuin/issues/4758))
- *(ai)* Resolve in-flight tools when the chat stream fails ([#4759](https://github.com/atuinsh/atuin/issues/4759))
- *(ai)* Don't re-prompt the model after server-side tool calls ([#4310](https://github.com/atuinsh/atuin/issues/4310))
- *(daemon)* Search index race conditions ([#4730](https://github.com/atuinsh/atuin/issues/4730))
- *(mcp)* Keep the Atuin for Teams tool list cached from the daemon, and keep it through a failed call ([#4726](https://github.com/atuinsh/atuin/issues/4726))
- *(mcp)* Tell Atuin for Teams which thread is calling, and load atuin_history up front ([#4768](https://github.com/atuinsh/atuin/issues/4768))
- *(nushell)* Make keybindings work in helix mode ([#4738](https://github.com/atuinsh/atuin/issues/4738))
- *(opencode)* Write handed-off tool calls as opencode 2's own shell, read, write and edit ([#4665](https://github.com/atuinsh/atuin/issues/4665))
- *(pty-proxy)* Don't spawn pty when piped ([#4734](https://github.com/atuinsh/atuin/issues/4734))
- *(pty-proxy)* Propagate outer terminal pixel size to inner PTY ([#4619](https://github.com/atuinsh/atuin/issues/4619))
- *(setup)* Let enter expand/close submenus ([#4771](https://github.com/atuinsh/atuin/issues/4771))
- *(setup)* Ignore comments in shell init files ([#4772](https://github.com/atuinsh/atuin/issues/4772))
- *(threads)* Don't offer agents atuin can't write to as --in targets ([#4662](https://github.com/atuinsh/atuin/issues/4662))
- *(threads)* Catch a Claude Code copy up past its own turn_duration line ([#4733](https://github.com/atuinsh/atuin/issues/4733))
- *(threads)* Keep omp background job results and notices ([#4773](https://github.com/atuinsh/atuin/issues/4773))
- *(userio)* Escape control characters in messages for the user ([#4757](https://github.com/atuinsh/atuin/issues/4757))
- Standardize path to `atuin` in external config ([#4766](https://github.com/atuinsh/atuin/issues/4766))
- Create the key file without a hard link on Android/Termux ([#4767](https://github.com/atuinsh/atuin/issues/4767))


### Documentation

- *(readme)* Rework the README around rendered demos
- Adjust readme ([#4747](https://github.com/atuinsh/atuin/issues/4747))


### Features

- *(config)* Warn about and avoid setting unknown keys ([#4727](https://github.com/atuinsh/atuin/issues/4727))
- *(setup)* Make atuin setup the way to set atuin up
- *(setup)* Further atuin setup improvements
- *(setup)* Individually select arrow and checkbox ([#4774](https://github.com/atuinsh/atuin/issues/4774))
- *(threads)* Read content blocks of kinds a newer atuin added ([#4735](https://github.com/atuinsh/atuin/issues/4735))
- Move datetime handling to jiff, with DST-aware time zones ([#4765](https://github.com/atuinsh/atuin/issues/4765))


### Miscellaneous Tasks

- *(ai)* Remove the Atuin AI agent ([#4764](https://github.com/atuinsh/atuin/issues/4764))
- *(theme)* Remove theme.max_depth and theme.debug ([#4755](https://github.com/atuinsh/atuin/issues/4755))
- Update agent instructions ([#4754](https://github.com/atuinsh/atuin/issues/4754))
- Move release skill to `.agents` ([#4775](https://github.com/atuinsh/atuin/issues/4775))


### Performance

- *(daemon)* Update the search index in place on delete ([#4743](https://github.com/atuinsh/atuin/issues/4743))


### Refactor

- Ensure ai features are gated by "ai" crate feature ([#4756](https://github.com/atuinsh/atuin/issues/4756))


### Testing

- *(common)* Keep repo walk proptest clear of Windows device names


## 18.24.8

### Bug Fixes

- *(release)* Build musl artifacts with a musl C++ toolchain for Luau ([#4723](https://github.com/atuinsh/atuin/issues/4723))


### Documentation

- List the Threads page in the AI section of the nav ([#4722](https://github.com/atuinsh/atuin/issues/4722))


### Features

- Update whats-new.txt ([#4724](https://github.com/atuinsh/atuin/issues/4724))


## 18.24.7

### Bug Fixes

- *(ai)* Leave no line for a paragraph whose glyphs are all too wide ([#4712](https://github.com/atuinsh/atuin/issues/4712))
- *(client)* Read history on storage that refuses writes ([#4711](https://github.com/atuinsh/atuin/issues/4711))
- *(daemon)* Give the launchd agent every harness's home variables ([#4713](https://github.com/atuinsh/atuin/issues/4713))
- *(hooks)* Follow XDG_CONFIG_HOME for Amp's plugin and MCP detection ([#4714](https://github.com/atuinsh/atuin/issues/4714))
- *(nix)* Add libstdc++ to atuin's rpath for the luau vm
- *(nix)* Check atuin starts before generating completions
- *(threads)* Keep a restored fork's stored parent through a read from the start ([#4702](https://github.com/atuinsh/atuin/issues/4702))
- *(threads)* Keep an import from deadlocking on capture's locks ([#4708](https://github.com/atuinsh/atuin/issues/4708))
- *(threads)* Keep messages omp agents send each other ([#4716](https://github.com/atuinsh/atuin/issues/4716))


### Features

- *(config)* Read atuin.lua and .atuin.lua config files
- *(hub)* Open org threads at /<org>/threads/<id>
- *(hub,client)* Name CLI login tokens for the machine they log in from
- *(mcp)* Forward thread tools to Atuin for Teams while it is on, from a cached tool list ([#4720](https://github.com/atuinsh/atuin/issues/4720))
- *(search)* Show hand-written what's new notes once after an upgrade ([#4704](https://github.com/atuinsh/atuin/issues/4704))
- *(threads)* Hermes Agent harness ([#4689](https://github.com/atuinsh/atuin/issues/4689))
- *(threads)* Capture Hermes subagents as child sessions ([#4691](https://github.com/atuinsh/atuin/issues/4691))
- *(threads)* Write, fork and continue into Hermes sessions ([#4701](https://github.com/atuinsh/atuin/issues/4701))


### Miscellaneous Tasks

- *(release)* Publish stable releases to WinGet ([#4695](https://github.com/atuinsh/atuin/issues/4695))


### Performance

- *(daemon)* Reduce index rebuilds on startup from shell mismatch ([#4698](https://github.com/atuinsh/atuin/issues/4698))
- *(daemon)* Cap fuzzy matcher at 8 threads ([#4703](https://github.com/atuinsh/atuin/issues/4703))


### Refactor

- *(deps)* Bump proptest from 1.11.0 to 1.12.0 ([#4628](https://github.com/atuinsh/atuin/issues/4628))



## 18.24.6

### Bug Fixes

- *(api)* Move to the fixed cowboy, cowlib and grpc_server
- *(copilot)* Register the hook as exec/args so PowerShell can run it ([#4634](https://github.com/atuinsh/atuin/issues/4634))
- *(daemon)* Close inherited fds before autostarting, fixing indefinite pty-proxy hang on shell exit ([#4668](https://github.com/atuinsh/atuin/issues/4668))
- *(daemon)* Don't manage the socket with launchd ([#4669](https://github.com/atuinsh/atuin/issues/4669))
- *(deps)* Bump rmcp for three advisories, and hold the SQLite one until sqlx allows the fix ([#4690](https://github.com/atuinsh/atuin/issues/4690))
- *(setup)* Don't warn about uninstalled harnesses ([#4680](https://github.com/atuinsh/atuin/issues/4680))
- *(threads)* Capture Claude Code shell edits' diffs, and keep the patch of a write that names atuin key ([#4670](https://github.com/atuinsh/atuin/issues/4670))
- *(threads)* Fix mislabeling of omp child transcripts as Pi ([#4694](https://github.com/atuinsh/atuin/issues/4694))
- Include workaround for buggy VTE versions ([#4679](https://github.com/atuinsh/atuin/issues/4679))


### Features

- *(search)* Support jj workspace filters ([#4457](https://github.com/atuinsh/atuin/issues/4457))
- *(setup)* Sharper capture and search labels, and give sync its own section ([#4659](https://github.com/atuinsh/atuin/issues/4659))


### Miscellaneous Tasks

- Add "Writing style" section to AGENTS.md ([#4675](https://github.com/atuinsh/atuin/issues/4675))
- Prefer `cfg!()` over `#[cfg()]` in AGENTS.md ([#4676](https://github.com/atuinsh/atuin/issues/4676))
- Prefer `let _ = ...` over `_ = ...` in AGENTS.md ([#4678](https://github.com/atuinsh/atuin/issues/4678))


### Refactor

- *(deps)* Bump hyper-util from 0.1.20 to 0.1.21 ([#4626](https://github.com/atuinsh/atuin/issues/4626))
- *(deps)* Bump unicode-normalization from 0.1.25 to 0.1.26 ([#4686](https://github.com/atuinsh/atuin/issues/4686))


### Build

- *(atuin)* Make octavo a default feature, still off at runtime ([#4693](https://github.com/atuinsh/atuin/issues/4693))
- *(release)* Compile octavo into release artifacts, still off by default ([#4671](https://github.com/atuinsh/atuin/issues/4671))

## 18.24.5

### Bug Fixes

- *(daemon)* Include pre-session history in session-preload search ([#4536](https://github.com/atuinsh/atuin/issues/4536))
- *(deps)* Bump pulldown-cmark to 0.13.6 for RUSTSEC-2026-0433 ([#4631](https://github.com/atuinsh/atuin/issues/4631))
- *(mcp)* Show the input schema on bad arguments, and accept query and a string as search terms ([#4640](https://github.com/atuinsh/atuin/issues/4640))
- *(scripts)* Run scripts with process's original umask ([#4651](https://github.com/atuinsh/atuin/issues/4651))
- *(threads)* Open written pi and omp sessions on one root, and on a model omp can use ([#4649](https://github.com/atuinsh/atuin/issues/4649))
- *(threads)* Key a Grok tool result by its call, not its output ([#4652](https://github.com/atuinsh/atuin/issues/4652))


### Features

- *(ai)* Remove TERMINAL.md user context ([#4646](https://github.com/atuinsh/atuin/issues/4646))
- *(api)* Delete a thread with its descendants, and refuse threads under a deleted one
- *(client)* Load ai-session records by id
- *(daemon)* Upload captured threads to octavo
- *(devenv)* A dev shell with CI's toolchain and a sandboxed Atuin ([#4616](https://github.com/atuinsh/atuin/issues/4616))
- *(setup)* New onboarding that asks what to capture and how to search it ([#4637](https://github.com/atuinsh/atuin/issues/4637))
- *(setup)* Ask what to import on a screen of its own, with checkboxes and a button to continue ([#4650](https://github.com/atuinsh/atuin/issues/4650))
- *(threads)* Add Grok Build session capture, resume, and sync ([#4583](https://github.com/atuinsh/atuin/issues/4583))
- *(threads)* Capture Amp threads through a generic atuin threads push, and import them ([#4635](https://github.com/atuinsh/atuin/issues/4635))
- *(threads)* Kiro CLI harness ([#4611](https://github.com/atuinsh/atuin/issues/4611))
- *(threads)* Capture Kiro subagents as child sessions ([#4612](https://github.com/atuinsh/atuin/issues/4612))
- *(threads)* Write, fork, continue into and sync Kiro sessions ([#4614](https://github.com/atuinsh/atuin/issues/4614))
- *(threads)* Carry Kiro's write, edit and search tools, and fix its read offset ([#4633](https://github.com/atuinsh/atuin/issues/4633))
- *(web)* Derive thread state and transcripts, and fake thread rpcs


### Miscellaneous Tasks

- Remove vestigial mentions of TERMINAL.md ([#4648](https://github.com/atuinsh/atuin/issues/4648))


### Refactor

- *(threads)* Replace manual enum dispatches with `enum_dispatch` ([#4639](https://github.com/atuinsh/atuin/issues/4639))


### Testing

- Keep two tests from reading the real environment ([#4617](https://github.com/atuinsh/atuin/issues/4617))

## 18.24.4

### Bug Fixes

- *(ai-session)* Keep the objective of an opencode /goal ([#4599](https://github.com/atuinsh/atuin/issues/4599))
- *(hooks)* Honour CLAUDE_CONFIG_DIR when installing Claude Code hooks ([#4597](https://github.com/atuinsh/atuin/issues/4597))
- *(threads)* Open pi and omp sessions on the agent's default model ([#4598](https://github.com/atuinsh/atuin/issues/4598))
- *(threads)* Take `claude` and `claude-code` alike wherever a harness is named ([#4602](https://github.com/atuinsh/atuin/issues/4602))
- *(threads)* Restore a non-diverged session with no row before its parent ([#4604](https://github.com/atuinsh/atuin/issues/4604))


### Features

- *(cli)* Spooky atuin ([#4605](https://github.com/atuinsh/atuin/issues/4605))
- *(threads)* Capture, search and resume GitHub Copilot CLI sessions ([#4567](https://github.com/atuinsh/atuin/issues/4567))
- *(threads)* Capture Copilot subagents as child sessions ([#4568](https://github.com/atuinsh/atuin/issues/4568))
- *(threads)* Write Copilot sessions: restore, catch up, switch, fork, continue ([#4580](https://github.com/atuinsh/atuin/issues/4580))
- *(threads)* Name the recording host in threads JSON and atuin info ([#4600](https://github.com/atuinsh/atuin/issues/4600))
- *(server)* Add support for X-Forwarded-For ([#4595](https://github.com/atuinsh/atuin/issues/4595))

## 18.24.3

### Bug Fixes

- *(ai)* Parse history and output tool arguments with serde and reject unknown ones ([#4554](https://github.com/atuinsh/atuin/issues/4554))
- *(client)* Keep the logging guard alive until the command finishes ([#4528](https://github.com/atuinsh/atuin/issues/4528))
- *(daemon)* Build kv and scripts after a sync, not only history ([#4544](https://github.com/atuinsh/atuin/issues/4544))
- *(daemon,sync)* Rebuild search index after `atuin sync` ([#4574](https://github.com/atuinsh/atuin/issues/4574))
- *(deps)* Bump ctutils and tokio for RUSTSEC-2026-0385 and -0386 ([#4525](https://github.com/atuinsh/atuin/issues/4525))
- *(deps)* Bump bandit to 1.14.0 and zstd to 0.14 for the open security advisories
- *(deps)* Bump docs gitpython to 3.2.1 for GHSA-83vg-56qc-22m7 ([#4559](https://github.com/atuinsh/atuin/issues/4559))
- *(deps)* Bump pulldown-cmark to 0.13.5 ([#4581](https://github.com/atuinsh/atuin/issues/4581))
- *(docker)* Ship patched ca-certificates in the server image ([#4522](https://github.com/atuinsh/atuin/issues/4522))
- *(i18n)* Say force *pull* in the store pull --force help ([#4523](https://github.com/atuinsh/atuin/issues/4523))
- *(login)* Restart the daemon on the new key when login changes it ([#4555](https://github.com/atuinsh/atuin/issues/4555))
- *(mcp)* Reject arguments a tool doesn't take instead of ignoring them ([#4553](https://github.com/atuinsh/atuin/issues/4553))
- *(pty-proxy)* Don't auto-spawn on Linux virtual consoles ([#4564](https://github.com/atuinsh/atuin/issues/4564))
- *(release)* Regenerate CONTRIBUTORS on every release ([#4561](https://github.com/atuinsh/atuin/issues/4561))
- *(scripts)* Name the editor when launching it fails ([#4533](https://github.com/atuinsh/atuin/issues/4533))
- *(server)* Check the password before deleting an account ([#4572](https://github.com/atuinsh/atuin/issues/4572))
- *(sync)* Stop re-downloading history the server doesn't have
- *(threads)* Stop reading claude code api-request blobs as messages ([#4538](https://github.com/atuinsh/atuin/issues/4538))
- *(threads)* Keep opencode subagent prompts and other dropped content ([#4546](https://github.com/atuinsh/atuin/issues/4546))
- *(threads)* Keep Claude Code recaps, safeguard notices, retried API errors and skill prompts ([#4547](https://github.com/atuinsh/atuin/issues/4547))
- *(threads)* Keep omp python runs, file mentions, narration and subagent links ([#4548](https://github.com/atuinsh/atuin/issues/4548))
- *(threads)* Keep codex subagent answers and voice transcripts, read compressed rollouts ([#4549](https://github.com/atuinsh/atuin/issues/4549))
- *(threads)* Ignore enter_accept for resume ([#4573](https://github.com/atuinsh/atuin/issues/4573))
- Undo i18n of `__internal` docs ([#4560](https://github.com/atuinsh/atuin/issues/4560))


### Features

- *(cli)* Categorized help via clap-couture ([#4384](https://github.com/atuinsh/atuin/issues/4384))
- *(common)* Userio::log macros and sinks for user messages ([#4562](https://github.com/atuinsh/atuin/issues/4562))
- *(dist)* Add a Windows MSI installer for atuin ([#4527](https://github.com/atuinsh/atuin/issues/4527))
- *(mcp)* Install for all configured agents with `atuin mcp install` ([#4557](https://github.com/atuinsh/atuin/issues/4557))
- *(search)* Add shell-up-key-binding keybinding condition ([#4552](https://github.com/atuinsh/atuin/issues/4552))
- *(server)* Add admin commands to create, reset and delete users ([#4526](https://github.com/atuinsh/atuin/issues/4526))
- *(threads)* Say how long writing the session file took before starting the harness ([#4537](https://github.com/atuinsh/atuin/issues/4537))
- More correct numeric math ([#4585](https://github.com/atuinsh/atuin/issues/4585))


### Miscellaneous Tasks

- Skip nix build, illumos and package on mono's land/* builds ([#4551](https://github.com/atuinsh/atuin/issues/4551))
- Move the Windows jobs to Buildkite ([#4571](https://github.com/atuinsh/atuin/issues/4571))


### Performance

- Improve search index performance ([#4586](https://github.com/atuinsh/atuin/issues/4586))


### Refactor

- *(client)* Report a wrong encryption key through a typed error ([#4529](https://github.com/atuinsh/atuin/issues/4529))
- *(deps)* Bump axoupdater from 0.10.0 to 0.10.3 ([#4539](https://github.com/atuinsh/atuin/issues/4539))
- *(deps)* Bump futures-util from 0.3.33 to 0.3.34 ([#4540](https://github.com/atuinsh/atuin/issues/4540))
- *(deps)* Bump serde_json from 1.0.151 to 1.0.154 ([#4541](https://github.com/atuinsh/atuin/issues/4541))
- *(deps)* Bump tokio-util from 0.7.19 to 0.7.20 ([#4542](https://github.com/atuinsh/atuin/issues/4542))
- *(deps)* Bump serde_with from 3.21.0 to 3.24.0 ([#4543](https://github.com/atuinsh/atuin/issues/4543))
- *(pty-proxy)* Clean up tty ownership checks ([#4565](https://github.com/atuinsh/atuin/issues/4565))


### Testing

- *(secrets)* Remove the redaction timing tests ([#4566](https://github.com/atuinsh/atuin/issues/4566))



## 18.24.2

### Bug Fixes

- *(ai)* Import IntoStaticStr from strum_macros, not strum ([#4480](https://github.com/atuinsh/atuin/issues/4480))
- *(ai)* Improve detection of git repositories ([#4450](https://github.com/atuinsh/atuin/issues/4450))
- *(client)* Resolve relative config paths beside config.toml, not the cwd ([#4479](https://github.com/atuinsh/atuin/issues/4479))
- *(config)* Don't print errors twice ([#4501](https://github.com/atuinsh/atuin/issues/4501))
- *(daemon)* Fetch the server's capabilities until a fetch succeeds
- *(daemon)* Spare a stale pidfile's PID when evicting ([#4512](https://github.com/atuinsh/atuin/issues/4512))
- *(daemon)* Handle daemons not spawned by atuin ([#4516](https://github.com/atuinsh/atuin/issues/4516))
- *(output)* Keep quoted words together in output search ([#4502](https://github.com/atuinsh/atuin/issues/4502))
- *(packfile)* Load only the records inside a manifest's range
- *(pty-proxy)* Standalone init with `atuin pty-proxy init` ([#4449](https://github.com/atuinsh/atuin/issues/4449))
- *(pty-proxy)* Wait for input on a non-blocking inherited stdin ([#4486](https://github.com/atuinsh/atuin/issues/4486))
- *(pty-proxy)* Don't re-exec shells running commands from a string or file ([#4414](https://github.com/atuinsh/atuin/issues/4414))
- *(search)* Don't panic when copying with no results ([#4426](https://github.com/atuinsh/atuin/issues/4426))
- *(server)* Let `ATUIN_*` environment variables override server.toml ([#4456](https://github.com/atuinsh/atuin/issues/4456))
- *(update)* Accept ATUIN_GITHUB_TOKEN ([#4262](https://github.com/atuinsh/atuin/issues/4262))
- Remove duplicated word in the no-history stats message ([#4451](https://github.com/atuinsh/atuin/issues/4451))
- Error printing in `?` handler ([#4448](https://github.com/atuinsh/atuin/issues/4448))
- Normalize relative gitdir paths in worktree resolution ([#4506](https://github.com/atuinsh/atuin/issues/4506))
- Upgrade regressions found in release QA ([#4519](https://github.com/atuinsh/atuin/issues/4519))


### Documentation

- Fix ctrl_n_shortcuts default value ([#4458](https://github.com/atuinsh/atuin/issues/4458))
- List all history list --format variables ([#4460](https://github.com/atuinsh/atuin/issues/4460))
- Fix the --reverse default for history list ([#4472](https://github.com/atuinsh/atuin/issues/4472))
- Mention December default in wrapped --year help ([#4476](https://github.com/atuinsh/atuin/issues/4476))


### Features

- *(common)* AbsPath and AbsPathBuf, Path and PathBuf checked to be absolute ([#4481](https://github.com/atuinsh/atuin/issues/4481))
- *(common)* Find a process's cgroup under cgroup v1 and v2 ([#4513](https://github.com/atuinsh/atuin/issues/4513))
- *(daemon)* Run the daemon as a launchd agent on macOS ([#4517](https://github.com/atuinsh/atuin/issues/4517))
- *(pty-proxy)* Window title follows child process ([#4447](https://github.com/atuinsh/atuin/issues/4447))
- *(secrets)* Keep HashiCorp tokens out of history ([#4445](https://github.com/atuinsh/atuin/issues/4445))


### Miscellaneous Tasks

- Give mono its own nixfmt step and scope atuin's to atuin/
- Say a /merge's landed commit gets CI on main
- Rebuild the apt .deb cache for Ubuntu 24.04 ([#4504](https://github.com/atuinsh/atuin/issues/4504))
- Remove the benchmarks ([#4511](https://github.com/atuinsh/atuin/issues/4511))


### Performance

- *(common)* Compile the vendor regexes once ([#4485](https://github.com/atuinsh/atuin/issues/4485))
- *(common)* Drop the tree watcher's file-id cache ([#4492](https://github.com/atuinsh/atuin/issues/4492))
- *(common)* Release a line reader's buffer at the end of the file ([#4494](https://github.com/atuinsh/atuin/issues/4494))
- *(common)* Keep no tree watcher entry for a rejected file ([#4493](https://github.com/atuinsh/atuin/issues/4493))
- *(daemon)* Warm up only a resumed session's unanswered calls ([#4490](https://github.com/atuinsh/atuin/issues/4490))
- *(packfile)* Compress packs in one shot ([#4484](https://github.com/atuinsh/atuin/issues/4484))


### Refactor

- *(daemon)* Managed daemon service with multiple backends ([#4488](https://github.com/atuinsh/atuin/issues/4488))
- *(daemon)* Move daemon startup into the service module ([#4503](https://github.com/atuinsh/atuin/issues/4503))
- *(daemon)* Keep where the daemon listens behind service::address ([#4514](https://github.com/atuinsh/atuin/issues/4514))
- *(daemon)* Take up the daemon's socket in SocketHolder, not Backend ([#4515](https://github.com/atuinsh/atuin/issues/4515))
- *(deps)* Bump clap_complete_nushell from 4.6.0 to 4.6.2 ([#4473](https://github.com/atuinsh/atuin/issues/4473))
- *(deps)* Bump clap_complete from 4.6.9 to 4.6.11 ([#4396](https://github.com/atuinsh/atuin/issues/4396))
- *(deps)* Bump ratatui from 0.30.0 to 0.30.2 ([#4474](https://github.com/atuinsh/atuin/issues/4474))
- *(deps)* Bump certifi from 2025.11.12 to 2026.10.19 in /docs in the uv group across 1 directory ([#4500](https://github.com/atuinsh/atuin/issues/4500))
- *(pty-proxy)* Run on tokio with the parser on its own runtime ([#4482](https://github.com/atuinsh/atuin/issues/4482))
- *(pty-proxy)* Forward captures to the daemon on the proxy's runtime ([#4487](https://github.com/atuinsh/atuin/issues/4487))
- *(pty-proxy)* Rename the screen's parser to Emulator ([#4510](https://github.com/atuinsh/atuin/issues/4510))
- *(pty-proxy)* Migrate output parsing to vte ([#4518](https://github.com/atuinsh/atuin/issues/4518))


### Testing

- *(daemon)* Run the output index tests under rstest ([#4496](https://github.com/atuinsh/atuin/issues/4496))


## 18.24.1

### Bug Fixes

- *(daemon)* Verify daemon version in HTTP headers ([#4431](https://github.com/atuinsh/atuin/issues/4431))


### Features

- *(ai-session)* Support omp threads and keep reply providers for resume ([#4441](https://github.com/atuinsh/atuin/issues/4441))
- *(config)* Insert new keys where they're documented ([#4432](https://github.com/atuinsh/atuin/issues/4432))


## 18.24.0

### Bug Fixes

- *(ai)* Saturate file-tracker mtimes and rebuild on new migrations ([#4250](https://github.com/atuinsh/atuin/issues/4250))
- *(ai)* Start the daemon before ai commands if autostart is enabled ([#4269](https://github.com/atuinsh/atuin/issues/4269))
- *(ai)* Add MCP list cache fields and a since filter for session list ([#4294](https://github.com/atuinsh/atuin/issues/4294))
- *(ai)* Only look up repos for this host's sessions in the resume picker ([#4400](https://github.com/atuinsh/atuin/issues/4400))
- *(ai)* Fit the resume picker's title to the version so a prerelease isn't cut off ([#4406](https://github.com/atuinsh/atuin/issues/4406))
- *(ai)* Correct large-file read guidance ([#4355](https://github.com/atuinsh/atuin/issues/4355))
- *(ai-session)* Read an unknown parent kind as None ([#4301](https://github.com/atuinsh/atuin/issues/4301))
- *(ai-session)* Count content-derived calls once per session lineage ([#4314](https://github.com/atuinsh/atuin/issues/4314))
- *(ai-session)* Keep compacted Claude and Pi sessions whole when restored from sync ([#4357](https://github.com/atuinsh/atuin/issues/4357))
- *(ai-session)* Link a Claude compaction that kept messages to the line before it ([#4370](https://github.com/atuinsh/atuin/issues/4370))
- *(ai-session)* Harden capture, sync and resume across agents ([#4387](https://github.com/atuinsh/atuin/issues/4387))
- *(ai-session)* Fix opencode 1.x resume capture, A→B→A catch-up, synced tail, and picker tty, keys and idle CPU ([#4398](https://github.com/atuinsh/atuin/issues/4398))
- *(ai-session)* Switch inside a merged run past a failed call without losing the run's earlier text ([#4402](https://github.com/atuinsh/atuin/issues/4402))
- *(build)* Drop atuin's implicit arboard feature so nix builds again ([#610](https://github.com/atuinsh/atuin/issues/610))
- *(config)* Don't let a default ~/.atuin/config.toml hide the legacy config, and warn when one does ([#4420](https://github.com/atuinsh/atuin/issues/4420))
- *(config)* Avoid shadowing data dir, fix gaps in avoidance logic ([#4421](https://github.com/atuinsh/atuin/issues/4421))
- *(daemon)* Recover ai sessions in the background at boot ([#4293](https://github.com/atuinsh/atuin/issues/4293))
- *(daemon)* Pick up ai.capture_sessions changes without a restart ([#4362](https://github.com/atuinsh/atuin/issues/4362))
- *(daemon)* Run the daemonized daemon from / ([#4358](https://github.com/atuinsh/atuin/issues/4358))
- *(daemon)* Write the record store before history.db when a command finishes ([#4361](https://github.com/atuinsh/atuin/issues/4361))
- *(daemon)* Time out shell hook calls to an unresponsive daemon ([#4360](https://github.com/atuinsh/atuin/issues/4360))
- *(daemon)* Only restart a daemon older than the client ([#4359](https://github.com/atuinsh/atuin/issues/4359))
- *(doctor)* Fix sqlite error in `atuin doctor` ([#4354](https://github.com/atuinsh/atuin/issues/4354))
- *(hook)* Write absolute executable path to agent configs ([#4044](https://github.com/atuinsh/atuin/issues/4044))
- *(pty-proxy)* Fix forwarding of output to parent terminal under load ([#4217](https://github.com/atuinsh/atuin/issues/4217))
- *(pty-proxy)* Fix PTY proxy initialization in fish ([#4224](https://github.com/atuinsh/atuin/issues/4224))
- *(pty-proxy)* Preserve login shell status in init script ([#4271](https://github.com/atuinsh/atuin/issues/4271))
- *(pty-proxy)* Periodically touch the socket to prevent automatic deletion ([#4366](https://github.com/atuinsh/atuin/issues/4366))
- *(scripts)* Correct shebang prefix handling ([#4416](https://github.com/atuinsh/atuin/issues/4416))
- *(sync)* Give sync errors their full cause and HTTP status, and flag a non-Atuin `sync_address` ([#4423](https://github.com/atuinsh/atuin/issues/4423))
- *(systemd)* Stop pulling in systemd-networkd-wait-online ([#4415](https://github.com/atuinsh/atuin/issues/4415))
- *(vendor)* Find the repository root from the script's location
- Timezone awareness during atuin search ([#3762](https://github.com/atuinsh/atuin/issues/3762))
- Handling of OSC 133 sequences in prompt ([#4221](https://github.com/atuinsh/atuin/issues/4221))
- Don't (re)start daemon on history end ([#4229](https://github.com/atuinsh/atuin/issues/4229))
- Fall back to saving history locally when the daemon can't be started ([#4234](https://github.com/atuinsh/atuin/issues/4234))
- Use github release proxy ([#4297](https://github.com/atuinsh/atuin/issues/4297))
- Improve "output capture disabled" message ([#4296](https://github.com/atuinsh/atuin/issues/4296))
- Literal out of range for usize ([#4295](https://github.com/atuinsh/atuin/issues/4295))
- Meaning of today in mcp since ([#4300](https://github.com/atuinsh/atuin/issues/4300))
- Atuin update --prerelease ([#4429](https://github.com/atuinsh/atuin/issues/4429))


### Documentation

- *(ai)* Describe continuing in another agent as carrying tool calls over ([#4403](https://github.com/atuinsh/atuin/issues/4403))
- *(zinit)* Fix bpick pattern, add wait/lucid ices ([#3492](https://github.com/atuinsh/atuin/issues/3492))
- Limit installation methods to those that install the latest version ([#4219](https://github.com/atuinsh/atuin/issues/4219))
- Remove information about dotfiles in support matrix ([#4298](https://github.com/atuinsh/atuin/issues/4298))


### Features

- *(ai)* List, read and richer search MCP tools for sessions ([#4280](https://github.com/atuinsh/atuin/issues/4280))
- *(ai)* Add `atuin ai resume`, a picker over agent sessions ([#4311](https://github.com/atuinsh/atuin/issues/4311))
- *(ai)* Resume sessions recorded on other machines ([#4315](https://github.com/atuinsh/atuin/issues/4315))
- *(ai)* Give every AI session a fixed UUIDv7 atuin id ([#4326](https://github.com/atuinsh/atuin/issues/4326))
- *(ai)* Show parent, root and children links as atuin ids ([#4337](https://github.com/atuinsh/atuin/issues/4337))
- *(ai)* Continue a session in another agent from `atuin ai resume` ([#4325](https://github.com/atuinsh/atuin/issues/4325))
- *(ai)* Fork a session from `atuin ai resume` ([#4340](https://github.com/atuinsh/atuin/issues/4340))
- *(ai)* Work out a session's heads on demand, with Codex rows linked to the row before ([#4341](https://github.com/atuinsh/atuin/issues/4341))
- *(ai)* Catch sessions up with sync on resume, and fork from another machine's branch ([#4345](https://github.com/atuinsh/atuin/issues/4345))
- *(ai)* Switch a diverged session's copy to another machine's branch on resume ([#4350](https://github.com/atuinsh/atuin/issues/4350))
- *(ai)* Capture tool calls as well as messages ([#4352](https://github.com/atuinsh/atuin/issues/4352))
- *(ai)* Capture and restore the diffs of agents' edits ([#4369](https://github.com/atuinsh/atuin/issues/4369))
- *(ai)* Filter session reads by query and role, rank substring history matches first ([#4367](https://github.com/atuinsh/atuin/issues/4367))
- *(ai)* Add `atuin resume` as short for `atuin ai resume` ([#4382](https://github.com/atuinsh/atuin/issues/4382))
- *(ai)* List forks as a tree under their root in the session picker, mark running forks, and name the provider in Codex rollouts ([#4399](https://github.com/atuinsh/atuin/issues/4399))
- *(ai)* Show the atuin id as ID and the harness's own as Harness ID in the resume picker's Inspect tab ([#4401](https://github.com/atuinsh/atuin/issues/4401))
- *(ai)* Session picker reader pane, two-line rows grouped by day, visible scopes, per-session actions and an in-list resume chooser ([#4383](https://github.com/atuinsh/atuin/issues/4383))
- *(ai)* Show atuin's MCP tool calls as 🐢 atuin <tool> in the session reader ([#4411](https://github.com/atuinsh/atuin/issues/4411))
- *(ai)* Rename AI sessions to threads: atuin threads, [threads] and threads.db ([#4418](https://github.com/atuinsh/atuin/issues/4418))
- *(ai-session)* Faster sidecar rebuilds, session grouping, and one search API ([#4302](https://github.com/atuinsh/atuin/issues/4302))
- *(ai-session)* Fast-forward a behind transcript to its synced head ([#4344](https://github.com/atuinsh/atuin/issues/4344))
- *(ai-session)* Search by message role and without subagents, and know a stateless MCP caller's own session ([#4385](https://github.com/atuinsh/atuin/issues/4385))
- *(ai-session)* Show short session ids, and select text with the mouse in the resume picker ([#4404](https://github.com/atuinsh/atuin/issues/4404))
- *(ai-session)* Capture sessions from when it's turned on, and atuin config enable ai-sessions ([#4389](https://github.com/atuinsh/atuin/issues/4389))
- *(api-client)* Add the atuin.api.v1 protos ([#4312](https://github.com/atuinsh/atuin/issues/4312))
- *(common)* Add BlockingPool, a cap on concurrent blocking work ([#4242](https://github.com/atuinsh/atuin/issues/4242))
- *(daemon)* Store daemon socket path in pidfile ([#4253](https://github.com/atuinsh/atuin/issues/4253))
- *(i18n)* Localize user-facing text with Fluent ([#4233](https://github.com/atuinsh/atuin/issues/4233))
- *(mcp)* Add `atuin mcp install <agent>` and per-agent setup docs ([#4417](https://github.com/atuinsh/atuin/issues/4417))
- *(output)* Add command_filter to drop output but keep history ([#4268](https://github.com/atuinsh/atuin/issues/4268))
- *(pty-proxy)* Switch from OSC 133 to Atuin-specific sequence ([#4291](https://github.com/atuinsh/atuin/issues/4291))
- *(search)* Add accept-cd and return-cd keymap actions ([#4319](https://github.com/atuinsh/atuin/issues/4319))
- *(secrets)* Add several new known secrets formats ([#4364](https://github.com/atuinsh/atuin/issues/4364))
- *(server)* Read the database password from db_password_file ([#4425](https://github.com/atuinsh/atuin/issues/4425))
- Read login password and key from env or stdin ([#3498](https://github.com/atuinsh/atuin/issues/3498))
- Enable workspaces by default ([#1838](https://github.com/atuinsh/atuin/issues/1838))
- Capture ai agent sessions into the store ([#4212](https://github.com/atuinsh/atuin/issues/4212))
- Automatically open login link ([#4351](https://github.com/atuinsh/atuin/issues/4351))
- Send atuin register's login link to the hub's signup page ([#4353](https://github.com/atuinsh/atuin/issues/4353))
- Config disable ([#4349](https://github.com/atuinsh/atuin/issues/4349))
- Unify all data in `~/.atuin` (customizable with `ATUIN_HOME`) ([#4380](https://github.com/atuinsh/atuin/issues/4380))


### Miscellaneous Tasks

- *(buildkite)* Fix the installer hang and address #4274 review ([#4275](https://github.com/atuinsh/atuin/issues/4275))
- *(buildkite)* Build tests once, split test jobs by timing ([#4278](https://github.com/atuinsh/atuin/issues/4278))
- *(nix)* Build with crane and cache to atuin.cachix.org ([#4348](https://github.com/atuinsh/atuin/issues/4348))
- *(nix)* Set USER so cachix runs in the CI container
- *(nix)* Use stdenv.hostPlatform.isDarwin in atuin.nix ([#4391](https://github.com/atuinsh/atuin/issues/4391))
- Sccache for codegen jobs, rust-cache for the rest ([#4214](https://github.com/atuinsh/atuin/issues/4214))
- Fix Clippy warning about `time::Duration` ([#4231](https://github.com/atuinsh/atuin/issues/4231))
- Rename `Backoff::Linear` to `Backoff::Constant` ([#4238](https://github.com/atuinsh/atuin/issues/4238))
- Reduce record store disk usage ([#4249](https://github.com/atuinsh/atuin/issues/4249))
- Run CI on Buildkite ([#4274](https://github.com/atuinsh/atuin/issues/4274))
- Remove the GitHub Actions workflows Buildkite replaced ([#4277](https://github.com/atuinsh/atuin/issues/4277))
- Use internal session ids ([#4279](https://github.com/atuinsh/atuin/issues/4279))
- Tell hub when main moves
- Tiny bit of CONTRIBUTING.md formatting ([#4317](https://github.com/atuinsh/atuin/issues/4317))
- Land pull requests with /merge
- One check per pipeline, and a merge status for /merge
- Skip CI on the update /merge makes, and keep other repos' links as text
- Keep lockfiles, vendored code and fixtures out of rg results
- Gate each deploy on its own checks and skip unchanged subtrees


### Performance

- *(ai)* Make AI session rebuilds fast ([#4343](https://github.com/atuinsh/atuin/issues/4343))
- *(ai-session)* Import existing sessions in batches, off the daemon's runtime ([#4408](https://github.com/atuinsh/atuin/issues/4408))
- *(daemon)* Load the search index with a linear history scan ([#4347](https://github.com/atuinsh/atuin/issues/4347))
- *(dotfiles)* Remove defunct bind feature detection for fish ([#2532](https://github.com/atuinsh/atuin/issues/2532))
- Build the bundled SQLite with SQLITE_DEFAULT_MEMSTATUS=0 ([#4342](https://github.com/atuinsh/atuin/issues/4342))
- Share Settings through Arc instead of deep-cloning it ([#4410](https://github.com/atuinsh/atuin/issues/4410))


### Refactor

- *(ai-session)* Squash sidecar migrations, intern repeated message text, drop session transcript ([#4371](https://github.com/atuinsh/atuin/issues/4371))
- *(ai-session)* Drop compatibility with records, checkpoints and daemons from earlier builds ([#4373](https://github.com/atuinsh/atuin/issues/4373))
- *(deps)* Bump vmactions/omnios-vm from 1.3.4 to 1.3.6 ([#4029](https://github.com/atuinsh/atuin/issues/4029))
- *(deps)* Bump debian from bookworm-20260713-slim to bookworm-20260918-slim ([#4025](https://github.com/atuinsh/atuin/issues/4025))
- *(deps)* Bump lukemathwalker/cargo-chef from `e406ad0` to `9a2089c` ([#4026](https://github.com/atuinsh/atuin/issues/4026))
- *(deps)* Bump urllib3 from 2.7.0 to 2.8.0 in /docs in the uv group across 1 directory ([#4313](https://github.com/atuinsh/atuin/issues/4313))
- *(deps)* Bump xxhash-rust from 0.8.15 to 0.8.16 in the cargo group across 1 directory ([#4322](https://github.com/atuinsh/atuin/issues/4322))
- *(deps)* Bump tokio-util from 0.7.18 to 0.7.19 ([#4289](https://github.com/atuinsh/atuin/issues/4289))
- *(deps)* Bump rustix from 1.1.4 to 1.1.5 ([#4288](https://github.com/atuinsh/atuin/issues/4288))
- *(deps)* Bump colored from 2.2.0 to 3.1.1 ([#4339](https://github.com/atuinsh/atuin/issues/4339))
- *(deps)* Bump async-trait from 0.1.89 to 0.1.92 ([#4338](https://github.com/atuinsh/atuin/issues/4338))
- *(deps)* Bump mozilla-actions/sccache-action from 0.0.9 to 0.0.11 ([#4287](https://github.com/atuinsh/atuin/issues/4287))
- *(deps)* Bump thiserror from 2.0.19 to 2.0.21 ([#4284](https://github.com/atuinsh/atuin/issues/4284))
- *(deps)* Bump libc from 0.2.186 to 0.2.190 ([#4397](https://github.com/atuinsh/atuin/issues/4397))
- *(deps)* Bump lukemathwalker/cargo-chef from `9a2089c` to `b4b459d` ([#4394](https://github.com/atuinsh/atuin/issues/4394))
- *(deps)* Bump debian from bookworm-20260918-slim to bookworm-20261005-slim ([#4393](https://github.com/atuinsh/atuin/issues/4393))
- Hold secrets in secrecy types ([#4237](https://github.com/atuinsh/atuin/issues/4237))
- Improve `Shell::default_shell`; fixes hanging test under Nextest ([#4267](https://github.com/atuinsh/atuin/issues/4267))
- Switch from `directories` to `dirs` ([#4306](https://github.com/atuinsh/atuin/issues/4306))
- Clean up atuin-common crate features ([#4323](https://github.com/atuinsh/atuin/issues/4323))
- Add `PathBufExt::joined` to avoid unnecessary cloning of `PathBuf`s ([#4409](https://github.com/atuinsh/atuin/issues/4409))


### Testing

- *(ai-session)* E2e tests for capture, sync and resume; scan new dirs in the tree watcher ([#4368](https://github.com/atuinsh/atuin/issues/4368))
- Deflake the e2e shell tests


## 18.23.0

### Bug Fixes

- *(common)* Sleep before each backoff attempt ([#4129](https://github.com/atuinsh/atuin/issues/4129))
- *(common)* Include the cause in the sqlite pool creation error ([#4185](https://github.com/atuinsh/atuin/issues/4185))
- *(docs)* Resolve atuin.sh self-hosting link 404 + tidy 404 page ([#4194](https://github.com/atuinsh/atuin/issues/4194))
- *(hook)* Accept a string tool_response from codex ([#4171](https://github.com/atuinsh/atuin/issues/4171))
- *(pty-proxy)* Resolve zsh --shell to an absolute path with :c ([#4097](https://github.com/atuinsh/atuin/issues/4097))
- *(wrapped)* Command Evolution ignoring common_prefix ([#4148](https://github.com/atuinsh/atuin/issues/4148))
- Clarify migration errors caused by conflicting Atuin versions ([#4173](https://github.com/atuinsh/atuin/issues/4173))
- Restart the daemon when enabling output capture ([#4215](https://github.com/atuinsh/atuin/issues/4215))


### Documentation

- Remove msrv chip ([#4112](https://github.com/atuinsh/atuin/issues/4112))
- Slightly more pleasant help UX ([#4111](https://github.com/atuinsh/atuin/issues/4111))
- Clarify atuin-client vs atuin-common crate placement ([#4192](https://github.com/atuinsh/atuin/issues/4192))


### Features

- *(atuin-common)* Cross-platform free-space probing for disk limits ([#4122](https://github.com/atuinsh/atuin/issues/4122))
- *(atuin-common)* Add HighlightedText type with proto conversion ([#4123](https://github.com/atuinsh/atuin/issues/4123))
- *(atuin-common)* Add generic SQLite FTS5 helper ([#4124](https://github.com/atuinsh/atuin/issues/4124))
- *(atuin-daemon)* Full-text search index over captured output ([#4145](https://github.com/atuinsh/atuin/issues/4145))
- *(common)* Add fs::tree_watcher directory watcher utility ([#4188](https://github.com/atuinsh/atuin/issues/4188))
- *(common)* Generic file-tail and jsonl-tail utilities ([#4186](https://github.com/atuinsh/atuin/issues/4186))
- *(common)* SqliteObserver for cross-process SQLite change observation ([#4195](https://github.com/atuinsh/atuin/issues/4195))
- *(config)* Accept unit-aware durations in config ([#4128](https://github.com/atuinsh/atuin/issues/4128))
- *(harnesstools)* Generic AI session-capture interface ([#4191](https://github.com/atuinsh/atuin/issues/4191))
- *(mcp)* Add atuin_output_search tool ([#4157](https://github.com/atuinsh/atuin/issues/4157))
- *(search)* Allow repeated exit-code filters ([#4132](https://github.com/atuinsh/atuin/issues/4132))
- Improve `atuin_common::ansi::to_plain_text` ([#4101](https://github.com/atuinsh/atuin/issues/4101))
- Full-text search over captured command output ([#4126](https://github.com/atuinsh/atuin/issues/4126))
- Json and ndjson output styles for `output search` ([#4158](https://github.com/atuinsh/atuin/issues/4158))
- AI Session Capture Daemon Interface ([#4184](https://github.com/atuinsh/atuin/issues/4184))
- Add easy config shortcuts ([#4213](https://github.com/atuinsh/atuin/issues/4213))


### Miscellaneous Tasks

- *(atuin-common)* Remove eyre in favor of thiserror ([#4103](https://github.com/atuinsh/atuin/issues/4103))
- *(output-capture)* Reconcile can no longer crash ([#4153](https://github.com/atuinsh/atuin/issues/4153))
- Replace daemonize with daemonix ([#4099](https://github.com/atuinsh/atuin/issues/4099))
- Bump sysinfo to 0.39.6 ([#4102](https://github.com/atuinsh/atuin/issues/4102))
- Lower MSRV to 1.95 ([#4100](https://github.com/atuinsh/atuin/issues/4100))
- Remove eyre from atuin-domain ([#4107](https://github.com/atuinsh/atuin/issues/4107))
- Ban eyre from atuin-history ([#4108](https://github.com/atuinsh/atuin/issues/4108))
- Remove eyre from atuin-pty-proxy ([#4110](https://github.com/atuinsh/atuin/issues/4110))
- Less strict versions ([#4143](https://github.com/atuinsh/atuin/issues/4143))
- Cut build-job time ([#4182](https://github.com/atuinsh/atuin/issues/4182))
- Give integration-test root-disk headroom + disk telemetry ([#4208](https://github.com/atuinsh/atuin/issues/4208))
- Sccache + Depot cache for integration-test ([#4211](https://github.com/atuinsh/atuin/issues/4211))


### Performance

- *(atuin)* Avoid clone on keystroke ([#4160](https://github.com/atuinsh/atuin/issues/4160))
- *(atuin)* Avoid per-char String allocation when drawing command cells ([#4164](https://github.com/atuinsh/atuin/issues/4164))
- *(atuin-daemon)* Key the output FTS index by rowid ([#4151](https://github.com/atuinsh/atuin/issues/4151))
- *(atuin-daemon)* Make the output FTS index contentless ([#4154](https://github.com/atuinsh/atuin/issues/4154))
- *(atuin-daemon)* Skip History clone in start_cmd when no tail subscriber ([#4165](https://github.com/atuinsh/atuin/issues/4165))
- *(pty-proxy)* Forward stdout via raw fd write instead of buffered LineWriter ([#4159](https://github.com/atuinsh/atuin/issues/4159))
- *(pty-proxy,common)* Use memchr for hot byte scans ([#4144](https://github.com/atuinsh/atuin/issues/4144))
- Make the daemon's large deletes and CI's integration tests fast ([#4189](https://github.com/atuinsh/atuin/issues/4189))


### Refactor

- *(atuin-common)* Modularize futures::stream with chunked/merge combinators ([#4120](https://github.com/atuinsh/atuin/issues/4120))
- *(atuin-daemon)* Move HistoryId proto message into common.proto ([#4121](https://github.com/atuinsh/atuin/issues/4121))
- *(atuin-daemon)* Restructure output_capture into persistence + engine ([#4125](https://github.com/atuinsh/atuin/issues/4125))
- *(client)* Rename SyncEngine to SyncSession ([#4130](https://github.com/atuinsh/atuin/issues/4130))
- *(daemon)* Replace sync event-bus with a standalone engine ([#4131](https://github.com/atuinsh/atuin/issues/4131))
- *(deps)* Bump DeterminateSystems/update-flake-lock from 28 to 29 ([#4138](https://github.com/atuinsh/atuin/issues/4138))
- *(deps)* Bump DeterminateSystems/nix-installer-action from 22 to 23 ([#4137](https://github.com/atuinsh/atuin/issues/4137))
- *(deps)* Bump eyre from 0.6.12 to 0.6.14 ([#4133](https://github.com/atuinsh/atuin/issues/4133))
- *(deps)* Bump serde_regex from 1.1.0 to 1.2.0 ([#4134](https://github.com/atuinsh/atuin/issues/4134))
- *(deps)* Bump uuid from 1.25.0 to 1.26.1 ([#4135](https://github.com/atuinsh/atuin/issues/4135))
- *(deps)* Bump soupsieve from 2.8.4 to 2.9 in /docs in the uv group across 1 directory ([#4172](https://github.com/atuinsh/atuin/issues/4172))
- *(deps)* Bump atuin-vt100 from 0.19.0 to 0.19.1 ([#4205](https://github.com/atuinsh/atuin/issues/4205))
- *(hooks)* Move agent hook install into atuin-common harnesstools ([#4183](https://github.com/atuinsh/atuin/issues/4183))


### Testing

- *(atuin-common)* Use #[rstest] in place of #[test] ([#4146](https://github.com/atuinsh/atuin/issues/4146))
- Fix flaky empty_history_search_can_be_cancelled e2e test ([#4197](https://github.com/atuinsh/atuin/issues/4197))


### Bug

- Fix transaction lock ([#4152](https://github.com/atuinsh/atuin/issues/4152))
- Deletion state race ([#4180](https://github.com/atuinsh/atuin/issues/4180))

## 18.22.0

### Bug Fixes

- *(daemon)* Periodically flush captured command output to disk ([#4070](https://github.com/atuinsh/atuin/issues/4070))
- *(daemon)* Stream large DeleteHistory requests ([#4076](https://github.com/atuinsh/atuin/issues/4076))
- *(daemon)* Delete captured output when history entries are deleted ([#4074](https://github.com/atuinsh/atuin/issues/4074))
- *(nix)* Export OpenSSL lib for LD_LIBRARY_PATH in nix devshell ([#4018](https://github.com/atuinsh/atuin/issues/4018))
- *(pty-proxy)* Make PTY proxy aware of other PTYs ([#4079](https://github.com/atuinsh/atuin/issues/4079))
- *(server)* Wrap multi-write DB operations in transactions ([#4088](https://github.com/atuinsh/atuin/issues/4088))
- *(server)* Emit HTTP access logs at INFO and compile in debug tracing ([#4087](https://github.com/atuinsh/atuin/issues/4087))
- *(sync)* Expand a packfile whose range is a hole below the store head ([#4085](https://github.com/atuinsh/atuin/issues/4085))
- Normalize output of `atuin --version` ([#4038](https://github.com/atuinsh/atuin/issues/4038))
- Make `atuin ai init` a no-op instead of erroring ([#4040](https://github.com/atuinsh/atuin/issues/4040))
- Do not try to decrypt plaintext records ([#4057](https://github.com/atuinsh/atuin/issues/4057))
- Behavior of PTY proxy on terminal resizes ([#4061](https://github.com/atuinsh/atuin/issues/4061))
- Build error ([#4094](https://github.com/atuinsh/atuin/issues/4094))

### Features

- *(daemon)* Daemon owns History Deletion ([#4045](https://github.com/atuinsh/atuin/issues/4045))
- *(mcp)* Make agents actually use the atuin MCP server ([#4050](https://github.com/atuinsh/atuin/issues/4050))
- *(pty-proxy)* Keep the start and end of command captures that exceed the max size ([#4092](https://github.com/atuinsh/atuin/issues/4092))
- *(pty-proxy)* Mirror the CWD of the PTY proxy child ([#4091](https://github.com/atuinsh/atuin/issues/4091))
- Implement command capture and remove semantic.rs ([#4048](https://github.com/atuinsh/atuin/issues/4048))
- Simplify semantic captures ([#4065](https://github.com/atuinsh/atuin/issues/4065))
- Store terminal size in command captures ([#4072](https://github.com/atuinsh/atuin/issues/4072))
- Version Stored Output Capture and Avoid PB on disk ([#4068](https://github.com/atuinsh/atuin/issues/4068))
- Redact secrets from captured command output ([#4071](https://github.com/atuinsh/atuin/issues/4071))
- Rework inspector and add output view ([#4090](https://github.com/atuinsh/atuin/issues/4090))
- Add [output_capture] settings ([#4069](https://github.com/atuinsh/atuin/issues/4069))

### Miscellaneous Tasks

- *(ci)* Limit concurrency of workflows on same branch ([#4073](https://github.com/atuinsh/atuin/issues/4073))
- Lift dependencies into top-level Cargo.toml ([#4042](https://github.com/atuinsh/atuin/issues/4042))
- Sort dependencies in `Cargo.toml`s ([#4046](https://github.com/atuinsh/atuin/issues/4046))
- Enable Clippy cast warnings ([#4049](https://github.com/atuinsh/atuin/issues/4049))
- Temporary workaround for flaky test ([#4083](https://github.com/atuinsh/atuin/issues/4083))
- Emit proptest regression artifacts so CI failures are reproducible ([#4084](https://github.com/atuinsh/atuin/issues/4084))
- Lockfile bumps ([#4089](https://github.com/atuinsh/atuin/issues/4089))
- Don't fail if we can't capture output ([#4086](https://github.com/atuinsh/atuin/issues/4086))
- Link to upstream rustix issue in atuin-pty-proxy ([#4093](https://github.com/atuinsh/atuin/issues/4093))

### Refactor

- *(daemon)* Manage sync inside of the daemon ([#4055](https://github.com/atuinsh/atuin/issues/4055))
- *(daemon)* Split output capture into fjall and nop backends ([#4082](https://github.com/atuinsh/atuin/issues/4082))
- *(deps)* Bump mkdocs-material from 9.7.0 to 9.7.7 in /docs in the uv group across 1 directory ([#4059](https://github.com/atuinsh/atuin/issues/4059))
- *(deps)* Bump vale-cli/vale-action from 2.1.2 to 3.0.0 ([#3887](https://github.com/atuinsh/atuin/issues/3887))
- *(deps)* Bump rpassword from 7.4.0 to 7.5.0 in the cargo group across 1 directory ([#3877](https://github.com/atuinsh/atuin/issues/3877))
- *(history)* Make HistoryId a Copy Uuid ([#4013](https://github.com/atuinsh/atuin/issues/4013))
- Clean up the history service and fix minor bugs

### Testing

- *(daemon)* Adversarial test suites with new daemon ([#4058](https://github.com/atuinsh/atuin/issues/4058))
- E2e pty test harness ([#4075](https://github.com/atuinsh/atuin/issues/4075))
- Filtered commands leave no captured output ([#4081](https://github.com/atuinsh/atuin/issues/4081))

## 18.21.0

### Bug Fixes

- *(daemon)* Check for socket in `/tmp` even when `$TMPDIR` is set ([#4036](https://github.com/atuinsh/atuin/issues/4036))
- *(daemon)* Reject invalid pidfile pids before signalling ([#4031](https://github.com/atuinsh/atuin/issues/4031))
- *(deps)* Update unsound/yanked dependencies ([#4005](https://github.com/atuinsh/atuin/issues/4005))
- *(docs)* Disambiguate sqlx intra-doc links to functions ([#4007](https://github.com/atuinsh/atuin/issues/4007))
- *(server)* Connect eagerly to MySQL so a bad db_uri fails fast ([#4032](https://github.com/atuinsh/atuin/issues/4032))
- *(sqlite)* Prevent stale prepared-statement panic across migrations ([#4006](https://github.com/atuinsh/atuin/issues/4006))

### Features

- MySQL for Atuin server ([#3541](https://github.com/atuinsh/atuin/pull/3541))
- Refactor/improve output capturing mechanism ([#4017](https://github.com/atuinsh/atuin/issues/4017))

### Miscellaneous Tasks

- Enable more clippy checks ([#3997](https://github.com/atuinsh/atuin/issues/3997), [#4008](https://github.com/atuinsh/atuin/issues/4008), [#4011](https://github.com/atuinsh/atuin/issues/4011))

### Refactor

- *(deps)* Bump shlex from v1 to v2 ([#4024](https://github.com/atuinsh/atuin/issues/4024))
- *(server)* Merge server database crates into atuin-server ([#4009](https://github.com/atuinsh/atuin/issues/4009))
- *(server)* Polymorphic database ([#4014](https://github.com/atuinsh/atuin/issues/4014))
- *(server)* Share SQLite + Postgres Database impls via a blanket impl ([#4015](https://github.com/atuinsh/atuin/issues/4015))

## 18.20.1

### Bug Fixes

- *(client)* Bound WAL growth with journal_size_limit + a periodic compactor ([#3994](https://github.com/atuinsh/atuin/issues/3994))
- *(docs)* Correct sync_frequency default ([#3984](https://github.com/atuinsh/atuin/issues/3984))
- *(nu)* Use unique keybinding names ([#3975](https://github.com/atuinsh/atuin/issues/3975))
- Correct documented local_timeout default ([#3983](https://github.com/atuinsh/atuin/issues/3983))
- Drop nonexistent session_path and correct path defaults ([#3985](https://github.com/atuinsh/atuin/issues/3985))
- Auto-generate encryption key if it doesn't exist ([#3998](https://github.com/atuinsh/atuin/issues/3998))


### Features

- Switch terminal emulation to `atuin-vt100` ([#3995](https://github.com/atuinsh/atuin/issues/3995))


### Miscellaneous Tasks

- *(release)* Include all crates in publish order


### Refactor

- *(deps)* Bump uuid from 1.23.2 to 1.25.0 ([#3886](https://github.com/atuinsh/atuin/issues/3886))
- Remove atuin-lab-share crate ([#3993](https://github.com/atuinsh/atuin/issues/3993))

## 18.20.0

### Bug Fixes

- *(ai)* Execute commands from enter in the bash integration ([#3892](https://github.com/atuinsh/atuin/issues/3892))
- *(ai)* Answer unrecognized tool calls with an error result ([#3893](https://github.com/atuinsh/atuin/issues/3893))
- *(bash)* Localize "READLINE_{LINE,POINT}" in Bash <= 3.2 ([#3926](https://github.com/atuinsh/atuin/issues/3926))
- *(common)* Survive wide characters on a one-column screen ([#3876](https://github.com/atuinsh/atuin/issues/3876))
- *(docs)* Don't say `enter_accept` defaults to true in example config.toml ([#3865](https://github.com/atuinsh/atuin/issues/3865))
- *(history)* Don't misclassify users named after an agent as agents ([#3951](https://github.com/atuinsh/atuin/issues/3951))
- *(install)* Atuin init for bash ([#3919](https://github.com/atuinsh/atuin/issues/3919))
- *(nix)* Add an RPATH for OpenSSL so the built binary runs ([#3852](https://github.com/atuinsh/atuin/issues/3852))
- *(search)* Prepare daemon search index in shell init scripts ([#3864](https://github.com/atuinsh/atuin/issues/3864))
- *(search)* Fall back when daemon-fuzzy fails ([#3895](https://github.com/atuinsh/atuin/issues/3895))
- *(search)* Don't overflow on a session id with an out-of-range uuid timestamp ([#3965](https://github.com/atuinsh/atuin/issues/3965))
- *(sync)* Fix off-by-one bugs in sync ([#3913](https://github.com/atuinsh/atuin/issues/3913))
- *(wrapped)* Panic when every command is in stats.ignored_commands ([#3925](https://github.com/atuinsh/atuin/issues/3925))
- *(zsh)* Don't clobber RPS1 when wrapping the prompt for OSC 133 ([#3861](https://github.com/atuinsh/atuin/issues/3861))
- 'atuin login' prints 401 failures until authorized ([#3916](https://github.com/atuinsh/atuin/issues/3916))
- Silence hub 401 log spam during installer login ([#3918](https://github.com/atuinsh/atuin/issues/3918))
- Fix panics from `vt100::Parser::new` ([#3933](https://github.com/atuinsh/atuin/issues/3933))
- Make pty-proxy socket path shorter ([#3991](https://github.com/atuinsh/atuin/issues/3991))


### Documentation

- Document rstest/proptest testing conventions in AGENTS.md ([#3942](https://github.com/atuinsh/atuin/issues/3942))


### Features

- *(common)* Add rmp::serde iterator-to-MessagePack helper ([#3897](https://github.com/atuinsh/atuin/issues/3897))
- *(daemon)* Change default daemon socket path ([#3910](https://github.com/atuinsh/atuin/issues/3910))
- *(domain)* Add RecordTag string enum ([#3899](https://github.com/atuinsh/atuin/issues/3899))
- *(sync)* Send the auth token on the capabilities fetch when logged in ([#3974](https://github.com/atuinsh/atuin/issues/3974))
- Add agent hooks for opencode ([#3844](https://github.com/atuinsh/atuin/issues/3844))
- Add devcontainers ([#3871](https://github.com/atuinsh/atuin/issues/3871))
- Setup claude in devcontainers ([#3878](https://github.com/atuinsh/atuin/issues/3878))
- Add windows/powershell highlighting ([#3883](https://github.com/atuinsh/atuin/issues/3883))
- Add turn time and tips to Atuin AI ([#3870](https://github.com/atuinsh/atuin/issues/3870))
- Enable syntax highlighting on illumos ([#3879](https://github.com/atuinsh/atuin/issues/3879))
- Offer account login during install setup ([#3849](https://github.com/atuinsh/atuin/issues/3849))
- Client-side history packfiles ([#3737](https://github.com/atuinsh/atuin/issues/3737))
- Parallel packfile upload/download ([#3944](https://github.com/atuinsh/atuin/issues/3944))
- Eager Key Query ([#3968](https://github.com/atuinsh/atuin/issues/3968))
- Capabilities-driven sync page size ([#3979](https://github.com/atuinsh/atuin/issues/3979))
- Improve powershell highlighting ([#3917](https://github.com/atuinsh/atuin/issues/3917))
- Enable gzip and zstd for reqwest ([#3980](https://github.com/atuinsh/atuin/issues/3980))


### Miscellaneous Tasks

- *(ai)* Remove obsolete `atuin ai init` command ([#3936](https://github.com/atuinsh/atuin/issues/3936))
- *(docker)* Install the toolchain pinned by rust-toolchain.toml ([#3963](https://github.com/atuinsh/atuin/issues/3963))
- *(lints)* Use workspace lints instead of overriding lints in GHA workflow ([#3949](https://github.com/atuinsh/atuin/issues/3949))
- *(rustfmt)* Update Rustfmt config ([#3945](https://github.com/atuinsh/atuin/issues/3945))
- *(tests)* Fix flaky pty-proxy test ([#3874](https://github.com/atuinsh/atuin/issues/3874))
- Add profiling to the app ([#3853](https://github.com/atuinsh/atuin/issues/3853))
- Temporarily drop tailscale and atuin ([#3873](https://github.com/atuinsh/atuin/issues/3873))
- Instruct agents to use `rstest` in AGENTS.md ([#3912](https://github.com/atuinsh/atuin/issues/3912))
- More xdg compliance ([#3932](https://github.com/atuinsh/atuin/issues/3932))
- Remove atuin-nucleo ([#3950](https://github.com/atuinsh/atuin/issues/3950))
- Enable more Clippy lints ([#3953](https://github.com/atuinsh/atuin/issues/3953))
- Update to rust 1.98 ([#3964](https://github.com/atuinsh/atuin/issues/3964))
- Revert changes to `atuin-pty-proxy` from `lab share` PR / feat: store pty-proxy sockets in `/tmp/atuin-$UID` ([#3988](https://github.com/atuinsh/atuin/issues/3988))


### Performance

- *(sql)* Chunked bulk inserts + shared sqlite wrapper ([#3981](https://github.com/atuinsh/atuin/issues/3981))
- *(sync)* Batch post-sync history indexing into bulk transactions ([#3947](https://github.com/atuinsh/atuin/issues/3947))
- *(sync)* Parallel record downloads ([#3955](https://github.com/atuinsh/atuin/issues/3955))
- *(tracing)* OTel export + instrumentation coverage ([#3952](https://github.com/atuinsh/atuin/issues/3952))


### Refactor

- *(ai/bash)* Use existing facility for accept-line ([#3928](https://github.com/atuinsh/atuin/issues/3928))
- *(bash)* Remove redundant check of existing preexec-backend ([#3927](https://github.com/atuinsh/atuin/issues/3927))
- *(caps)* CapClient owns its client and warms on construction ([#3898](https://github.com/atuinsh/atuin/issues/3898))
- *(client)* Own sync_addr via Arc<Url>, drop Client lifetime ([#3896](https://github.com/atuinsh/atuin/issues/3896))
- *(client)* Remove the Database trait in favor of Sqlite ([#3946](https://github.com/atuinsh/atuin/issues/3946))
- *(deps)* Bump pymdown-extensions from 11.0 to 11.0.1 in /docs in the uv group across 1 directory ([#3875](https://github.com/atuinsh/atuin/issues/3875))
- *(domain)* Make Record::with_data consume self, add with_data_clone ([#3900](https://github.com/atuinsh/atuin/issues/3900))
- *(domain)* Make Record.version a RecordVersion enum ([#3903](https://github.com/atuinsh/atuin/issues/3903))
- *(domain)* Drop the vestigial Host.name field ([#3941](https://github.com/atuinsh/atuin/issues/3941))
- *(encryption)* Introduce PasetoV4Key newtype for the encryption key ([#3860](https://github.com/atuinsh/atuin/issues/3860))
- *(encryption)* Move encryption into atuin-common. ([#3863](https://github.com/atuinsh/atuin/issues/3863))
- *(record)* Name the (host, tag) pair as RecordSeriesKey ([#3961](https://github.com/atuinsh/atuin/issues/3961))
- *(sqlx)* Use FromRow instead of manual row mapping ([#3958](https://github.com/atuinsh/atuin/issues/3958))
- *(sync)* Introduce SyncEngine to hold shared sync state ([#3962](https://github.com/atuinsh/atuin/issues/3962))
- Add a `CmdOrigin` Type ([#3943](https://github.com/atuinsh/atuin/issues/3943))


### Bug

- Avoid rare race condition in sync ([#3972](https://github.com/atuinsh/atuin/issues/3972))

## 18.19.0

### Bug Fixes

- *(client)* Avoid panic decoding an empty encryption key ([#3803](https://github.com/atuinsh/atuin/issues/3803))
- *(client)* Keep sqlx-postgres out of the client crate ([#2884](https://github.com/atuinsh/atuin/issues/2884)) ([#3823](https://github.com/atuinsh/atuin/issues/3823))
- *(config)* Preserve comments in `atuin config set` ([#3766](https://github.com/atuinsh/atuin/issues/3766))
- *(search)* Correct fuzzy result ranking ([#3603](https://github.com/atuinsh/atuin/issues/3603)) ([#3624](https://github.com/atuinsh/atuin/issues/3624))
- Fix atuin-search-bench/benches/search.rs ([#3788](https://github.com/atuinsh/atuin/issues/3788))
- Close OSC133 C when launching Atuin AI to prevent content erasure ([#3794](https://github.com/atuinsh/atuin/issues/3794))
- Authenticate beta release push as atuin-bot ([#3809](https://github.com/atuinsh/atuin/issues/3809))
- Copy vendored axoasset into docker builder stage ([#3816](https://github.com/atuinsh/atuin/issues/3816))


### Documentation

- Clarify update check network, provide build command ([#3767](https://github.com/atuinsh/atuin/issues/3767))
- Remove old i18n docs ([#3787](https://github.com/atuinsh/atuin/issues/3787))
- Use shell-agnostic install command in quickstart pages ([#3820](https://github.com/atuinsh/atuin/issues/3820))
- Document named stats periods (today/week/month/year) ([#3821](https://github.com/atuinsh/atuin/issues/3821))
- State minimum supported Rust version in install guide ([#3822](https://github.com/atuinsh/atuin/issues/3822))
- Document iTerm2 tmux popup incompatibility ([#3826](https://github.com/atuinsh/atuin/issues/3826))
- Clarify key binding snippets belong in shell startup file ([#3837](https://github.com/atuinsh/atuin/issues/3837))
- Mention RustRover in IDE integration guidance ([#3834](https://github.com/atuinsh/atuin/issues/3834))


### Features

- *(client)* Show intent in inspector ([#3804](https://github.com/atuinsh/atuin/issues/3804))
- *(client)* Enable pty-proxy via config ([#3828](https://github.com/atuinsh/atuin/issues/3828))
- *(config)* Validate new settings in `atuin config set` before writing them to disk ([#3769](https://github.com/atuinsh/atuin/issues/3769))
- *(lab)* Experimental `atuin lab share`
- *(search)* Remove the "skim" engine ([#3825](https://github.com/atuinsh/atuin/issues/3825))
- Remove word with ALT-Backspace ALT-D ([#2457](https://github.com/atuinsh/atuin/issues/2457))
- Add scheduled beta release workflow ([#3805](https://github.com/atuinsh/atuin/issues/3805))
- Migrate TLS backend from rustls to native-tls ([#3807](https://github.com/atuinsh/atuin/issues/3807))
- Make `update` a real subcommand ([#3813](https://github.com/atuinsh/atuin/issues/3813))
- Capability negotiation protocol (client + server) ([#3797](https://github.com/atuinsh/atuin/issues/3797))


### Miscellaneous Tasks

- *(ci)* Fix `package` step ([#3770](https://github.com/atuinsh/atuin/issues/3770))
- Remove Store trait ([#3779](https://github.com/atuinsh/atuin/issues/3779))
- Daemon search benchmark (divan + CodSpeed) ([#3763](https://github.com/atuinsh/atuin/issues/3763))
- Run CodSpeed benchmarks on macro runners in walltime mode ([#3786](https://github.com/atuinsh/atuin/issues/3786))
- Add `OrFilter` as a replacement for `Vec`s as filter lists ([#3768](https://github.com/atuinsh/atuin/issues/3768))
- Add `atuin-domain` crate for shared domain types ([#3790](https://github.com/atuinsh/atuin/issues/3790))
- Run CodSpeed walltime benchmarks on depot-macos-26 ([#3791](https://github.com/atuinsh/atuin/issues/3791))
- Fix deny.toml and get it to run in CI ([#3808](https://github.com/atuinsh/atuin/issues/3808))
- Remove codspeed workflow ([#3812](https://github.com/atuinsh/atuin/issues/3812))
- Richer logging for atuin-server ([#2564](https://github.com/atuinsh/atuin/issues/2564))
- Hide --active sharing ([#3846](https://github.com/atuinsh/atuin/issues/3846))


### Refactor

- *(deps)* Bump thiserror from 2.0.18 to 2.0.19 ([#3839](https://github.com/atuinsh/atuin/issues/3839))
- *(deps)* Bump strum_macros from 0.27.2 to 0.28.0 ([#3841](https://github.com/atuinsh/atuin/issues/3841))
- *(deps)* Bump tonic-types from 0.14.5 to 0.14.6 ([#3842](https://github.com/atuinsh/atuin/issues/3842))
- *(deps)* Bump pulldown-cmark from 0.13.3 to 0.13.4 ([#3840](https://github.com/atuinsh/atuin/issues/3840))
- *(deps)* Bump itertools from 0.14.0 to 0.15.0 ([#3838](https://github.com/atuinsh/atuin/issues/3838))
- Adopt enum_dispatch for enum trait delegation ([#3806](https://github.com/atuinsh/atuin/issues/3806))


### Testing

- Adopt rstest across the workspace test suite ([#3785](https://github.com/atuinsh/atuin/issues/3785))


### Daemon

- Replace nucleo with frizbee, rank by match quality with frecency tiebreak ([#3782](https://github.com/atuinsh/atuin/issues/3782))

## 18.18.1

### Bug Fixes

- *(crates.io)* Fix installation from crates.io ([#3764](https://github.com/atuinsh/atuin/issues/3764))


### Refactor

- *(daemon)* Drop fs4, use std::fs file locking ([#3753](https://github.com/atuinsh/atuin/issues/3753))

## 18.18.0

### Bug Fixes

- *(daemon)* Index synced history directly instead of malformed SQL ([#3627](https://github.com/atuinsh/atuin/issues/3627)) ([#3641](https://github.com/atuinsh/atuin/issues/3641))
- *(deps)* Update unsound/vulnerable dependencies in Cargo.lock ([#3632](https://github.com/atuinsh/atuin/issues/3632))
- *(docs)* Repair every stale link in the repo ([#3727](https://github.com/atuinsh/atuin/issues/3727))
- *(docs)* Make the incorrect-decrypt-key error actionable ([#3609](https://github.com/atuinsh/atuin/issues/3609))
- *(hook)* Drop agent commands containing NUL bytes via NonNulStr ([#3589](https://github.com/atuinsh/atuin/issues/3589)) ([#3660](https://github.com/atuinsh/atuin/issues/3660))
- *(import)* Survive corrupt entries instead of aborting the import ([#3721](https://github.com/atuinsh/atuin/issues/3721))
- *(init)* Fix include guard in Bash init script; chore(init): improve inclusion of shell init scripts in Rust ([#3645](https://github.com/atuinsh/atuin/issues/3645))
- *(install)* Make /dev/tty authoritative for interactivity detection ([#3691](https://github.com/atuinsh/atuin/issues/3691))
- *(search)* Add `DbSearchMode`; correctly fall back to "fuzzy" in non-interactive searches ([#3744](https://github.com/atuinsh/atuin/issues/3744))
- *(ui)* Calculate preview height based on command display width instead of byte count ([#3678](https://github.com/atuinsh/atuin/issues/3678))
- *(win32)* Cargo-binstall package metadata ([#3673](https://github.com/atuinsh/atuin/issues/3673))
- Search functionality to respect character offsets and non-ASCII ([#3659](https://github.com/atuinsh/atuin/issues/3659))
- Quote argument-hint YAML values so Copilot CLI ≥1.0.65 loads all skills ([#3613](https://github.com/atuinsh/atuin/issues/3613)) ([#3614](https://github.com/atuinsh/atuin/issues/3614))
- Correct grammar in 'history last' help text ([#3430](https://github.com/atuinsh/atuin/issues/3430))
- Work around rust nightly warning on eyre bail ([#3680](https://github.com/atuinsh/atuin/issues/3680))
- Improve non-interactive TTY detection in install.sh ([#3315](https://github.com/atuinsh/atuin/issues/3315))
- Add /model hint to status bar ([#3687](https://github.com/atuinsh/atuin/issues/3687))
- Set correct umask for pty-proxy ([#3700](https://github.com/atuinsh/atuin/issues/3700))
- Atuin AI not erasing the input box before closing ([#3715](https://github.com/atuinsh/atuin/issues/3715))
- Show server status next to AI progress indicator ([#3723](https://github.com/atuinsh/atuin/issues/3723))
- Show full command when using AtuinOutput tool ([#3725](https://github.com/atuinsh/atuin/issues/3725))

### Documentation

- *(ai)* Add self hosting + slash command docs ([#3623](https://github.com/atuinsh/atuin/issues/3623))
- *(config)* Standardize TOML examples for config options ([#3441](https://github.com/atuinsh/atuin/issues/3441))
- Advise users to pass `--locked` when installing from Cargo ([#3630](https://github.com/atuinsh/atuin/issues/3630))
- Add docs for store_failed and default for enter_accept ([#2696](https://github.com/atuinsh/atuin/issues/2696))
- Serve docs.atuin.sh from this repo; remove Desktop docs ([#3684](https://github.com/atuinsh/atuin/issues/3684))
- Version docs.atuin.sh with mike (per-release + main) ([#3688](https://github.com/atuinsh/atuin/issues/3688))
- Hotfix bad path ([#3690](https://github.com/atuinsh/atuin/issues/3690))
- Document built-in bash-preexec ([#3651](https://github.com/atuinsh/atuin/issues/3651))
- Retheme docs.atuin.sh to the Atuin brand ([#3701](https://github.com/atuinsh/atuin/issues/3701))
- Bundle of improvements ([#3716](https://github.com/atuinsh/atuin/issues/3716))
- Remove ugly cards on landing page ([#3724](https://github.com/atuinsh/atuin/issues/3724))
- Fix broken README links ([#3696](https://github.com/atuinsh/atuin/issues/3696))
- Lint prose with Vale and gate it in CI ([#3726](https://github.com/atuinsh/atuin/issues/3726))
- Slightly nicer default config.toml order ([#2485](https://github.com/atuinsh/atuin/issues/2485))
- Kubernetes self-hosting documentation ([#3238](https://github.com/atuinsh/atuin/issues/3238))
- Add canonical Supported platforms page ([#3736](https://github.com/atuinsh/atuin/issues/3736))
- Add friendly hover tips for new terms ([#3740](https://github.com/atuinsh/atuin/issues/3740))
- Clarify how to uninstall shell integration ([#3741](https://github.com/atuinsh/atuin/issues/3741))

### Features

- *(ai)* Up/down to scroll through previously sent messages ([#3720](https://github.com/atuinsh/atuin/issues/3720))
- *(bash)* Bundle bash-preexec with Atuin; automatically load if no other preexec backend is loaded ([#3650](https://github.com/atuinsh/atuin/issues/3650))
- *(search)* Add `--shell` option to `atuin search` to filter results by shell ([#3658](https://github.com/atuinsh/atuin/issues/3658))
- *(search)* Syntax highlight commands in interactive search ([#3704](https://github.com/atuinsh/atuin/issues/3704))
- *(search)* Filter by shell in interactive search ([#3692](https://github.com/atuinsh/atuin/issues/3692))
- *(string)* EllipsizeExt -- General-purpose utility for adding ellipses to strings ([#3639](https://github.com/atuinsh/atuin/issues/3639))
- Add 'yolo' setting to Atuin AI options ([#3637](https://github.com/atuinsh/atuin/issues/3637))
- Add `shell` field to history entries ([#3636](https://github.com/atuinsh/atuin/issues/3636))
- Add hickory-dns resolver for musl target to improve DNS resolution ([#3647](https://github.com/atuinsh/atuin/issues/3647))
- Add atuin stats --filter-mode ([#1737](https://github.com/atuinsh/atuin/issues/1737))
- More aggressive optimizations for dist release ([#3683](https://github.com/atuinsh/atuin/issues/3683))
- Capture zsh comments as history ([#3699](https://github.com/atuinsh/atuin/issues/3699))
- Allow injecting extra HTTP headers on sync server requests  ([#3718](https://github.com/atuinsh/atuin/issues/3718))

### Miscellaneous Tasks

- *(atuin-common)* Add ellipsize_or_pad for unicode pad ([#3663](https://github.com/atuinsh/atuin/issues/3663))
- *(ci)* Bump GitHub Actions to latest versions ([#3689](https://github.com/atuinsh/atuin/issues/3689))
- *(ci)* Lint tests & docs in CI ([#3746](https://github.com/atuinsh/atuin/issues/3746))
- *(clap)* Simplify clap field types and fix help message formatting ([#3640](https://github.com/atuinsh/atuin/issues/3640))
- *(logging)* Refactor logging ([#3622](https://github.com/atuinsh/atuin/issues/3622))
- *(release-skill)* Time label-gated PR merges around the release ([#3654](https://github.com/atuinsh/atuin/issues/3654))
- Remove fossier ([#3629](https://github.com/atuinsh/atuin/issues/3629))
- Trigger docs repo deploy ([#3631](https://github.com/atuinsh/atuin/issues/3631))
- Remove redundant test ([#3635](https://github.com/atuinsh/atuin/issues/3635))
- Add `.editorconfig` and `.nvim.lua` ([#3648](https://github.com/atuinsh/atuin/issues/3648))
- Clean up `WordJumper` in atuin/src/command/client/search/cursor.rs ([#3662](https://github.com/atuinsh/atuin/issues/3662))
- Don't panic if clipboard cannot be accessed ([#2648](https://github.com/atuinsh/atuin/issues/2648))
- Update some dependency versions ([#3666](https://github.com/atuinsh/atuin/issues/3666))
- Update sqlx to v9 ([#3668](https://github.com/atuinsh/atuin/issues/3668))
- Follow-up on #1737 ([#3649](https://github.com/atuinsh/atuin/issues/3649))
- Update Atuin AI to eye-declare v0.6.1 ([#3686](https://github.com/atuinsh/atuin/issues/3686))
- Remove docs-dispatch ([#3694](https://github.com/atuinsh/atuin/issues/3694))
- Docker healtcheck ([#2451](https://github.com/atuinsh/atuin/issues/2451))
- Run windows jobs on depot-windows-2025-16 ([#3711](https://github.com/atuinsh/atuin/issues/3711))
- Hotfix script ([#3714](https://github.com/atuinsh/atuin/issues/3714))
- Update flake.nix ([#3509](https://github.com/atuinsh/atuin/issues/3509))
- Add Timezone and restart policy for postgres backup docker ([#3083](https://github.com/atuinsh/atuin/issues/3083))
- Add riscv64 to release targets ([#3339](https://github.com/atuinsh/atuin/issues/3339))
- Build x86_64-apple-darwin on Depot M4 macs; move all macOS CI to Depot ([#3742](https://github.com/atuinsh/atuin/issues/3742))

### Performance

- Do not block counting history ([#3729](https://github.com/atuinsh/atuin/issues/3729))
- Actually delete history rows, and index active history ([#3730](https://github.com/atuinsh/atuin/issues/3730))
- Index filtered history search, record store tags, and cache inspector stats ([#3731](https://github.com/atuinsh/atuin/issues/3731))

### Refactor

- *(hook)* Typed protocol for agent hook events ([#3638](https://github.com/atuinsh/atuin/issues/3638))
- *(render)* Slightly nicer and more correct non-printable escaping ([#3633](https://github.com/atuinsh/atuin/issues/3633))
- *(sync)* Remove deprecated V1 sync protocol ([#3634](https://github.com/atuinsh/atuin/issues/3634))
- Use typed Url instead of hand-built string URLs ([#3644](https://github.com/atuinsh/atuin/issues/3644))
- Extract shared vt100 logic into atuin-common ([#3664](https://github.com/atuinsh/atuin/issues/3664))

### Styling

- Improve Atuin AI TUI styles ([#3710](https://github.com/atuinsh/atuin/issues/3710))

### Testing

- Parametrize tests with rstest across 8 crates ([#3653](https://github.com/atuinsh/atuin/issues/3653))

### Bug

- Fix enter_accept default ([#3717](https://github.com/atuinsh/atuin/issues/3717))
- Abort install.sh on cURL fails ([#2911](https://github.com/atuinsh/atuin/issues/2911))

## 18.17.1

### Bug Fixes

- *(ai)* Default to non-Hub mode for custom AI endpoints ([#3620](https://github.com/atuinsh/atuin/issues/3620))
- *(import)* Fix order of entries imported from zsh history ([#3597](https://github.com/atuinsh/atuin/issues/3597))
- *(import)* Fix import order of nushell history entries ([#3598](https://github.com/atuinsh/atuin/issues/3598))
- Various prefix mode bugs ([#3616](https://github.com/atuinsh/atuin/issues/3616))


### Documentation

- Document output capture and mcp ([#3595](https://github.com/atuinsh/atuin/issues/3595))


### Features

- *(tui)* Truncate long commands from middle to show start...end ([#3602](https://github.com/atuinsh/atuin/issues/3602))


### Miscellaneous Tasks

- *(logging)* Remove the `log` crate in favor of `tracing` ([#3608](https://github.com/atuinsh/atuin/issues/3608))
- Update to rust 1.97 ([#3617](https://github.com/atuinsh/atuin/issues/3617))

## 18.17.0

### Bug Fixes

- *(ai)* Dispatch skills registered in the slash command registry ([#3593](https://github.com/atuinsh/atuin/issues/3593))
- *(ci)* Fossier install in scan workflow ([#3485](https://github.com/atuinsh/atuin/issues/3485))
- *(i18n)* Fix typos in Russian localization ([#3575](https://github.com/atuinsh/atuin/issues/3575))
- *(nu)* Use `char -u 1b` for ESC in OSC 133 sequences ([#3530](https://github.com/atuinsh/atuin/issues/3530))
- *(nu)* Suppress error when `ATUIN_HISTORY_ID` is missing in `pre_prompt` hook ([#3587](https://github.com/atuinsh/atuin/issues/3587))
- *(pi)* Observe tool events instead of registering a bash tool ([#3557](https://github.com/atuinsh/atuin/issues/3557))
- *(pty-proxy)* Set `$SHELL` to the spawned shell ([#3548](https://github.com/atuinsh/atuin/issues/3548))
- *(search)* Fix terminal clearing with latest Ratatui ([#3578](https://github.com/atuinsh/atuin/issues/3578))
- *(sync)* Skip records that fail to decrypt or decode instead of failing the whole store ([#3569](https://github.com/atuinsh/atuin/issues/3569))
- Atuin hangs when attempting to spawn daemon from Ctrl+R invocation ([#3502](https://github.com/atuinsh/atuin/issues/3502))
- Capture session ID from stream headers rather than final event ([#3531](https://github.com/atuinsh/atuin/issues/3531))
- Doctor resiliency fo runknown platforms + openbsd warning ([#3551](https://github.com/atuinsh/atuin/issues/3551))
- Double input on arrow keys in AI setup prompt on Windows ([#3552](https://github.com/atuinsh/atuin/issues/3552))
- Exclude AI agent commands from zsh-autosuggestions ([#3567](https://github.com/atuinsh/atuin/issues/3567))
- Silence shellcheck SC2016 on literal `$all-user` author filter
- Respect `store_failed` when using daemon ([#3571](https://github.com/atuinsh/atuin/issues/3571))


### Documentation

- Highlight `Ctrl-r` keybinding on docs page ([#3489](https://github.com/atuinsh/atuin/issues/3489))
- Document store purge workflow ([#3544](https://github.com/atuinsh/atuin/issues/3544))
- Fix command example typo in documentation ([#3536](https://github.com/atuinsh/atuin/issues/3536))
- Make commented-out lines in `config.toml` match real defaults ([#3583](https://github.com/atuinsh/atuin/issues/3583))
- Add fish shell cleanup step to uninstall instructions ([#3582](https://github.com/atuinsh/atuin/issues/3582))


### Features

- *(doctor)* Add whether daemon is enabled to `doctor` output ([#3572](https://github.com/atuinsh/atuin/issues/3572))
- *(pty-proxy)* Add `--shell` flag to override the spawned shell ([#3327](https://github.com/atuinsh/atuin/issues/3327))
- Setup fossier to stop bot slop prs ([#3482](https://github.com/atuinsh/atuin/issues/3482))
- Capture command output + expose to new `atuin_output` tool ([#3510](https://github.com/atuinsh/atuin/issues/3510))
- Cache user contexts on load until `/reload` ([#3525](https://github.com/atuinsh/atuin/issues/3525))
- Create database integration tests for atuin-server ([#3514](https://github.com/atuinsh/atuin/issues/3514))
- Add `/model` slash command for changing models ([#3576](https://github.com/atuinsh/atuin/issues/3576))
- Add mcp server for history tools and expand search filters ([#3581](https://github.com/atuinsh/atuin/issues/3581))
- Add status bar with model and usage information ([#3591](https://github.com/atuinsh/atuin/issues/3591))


### Miscellaneous Tasks

- *(rustdoc)* Fix Rustdoc warnings ([#3585](https://github.com/atuinsh/atuin/issues/3585))
- *(warnings)* Fix compile warnings with latest dependencies ([#3586](https://github.com/atuinsh/atuin/issues/3586))
- Vouch for all existing contributors ([#3486](https://github.com/atuinsh/atuin/issues/3486))
- Update GitHub app token format
- Update to Rust 1.96.1 ([#3568](https://github.com/atuinsh/atuin/issues/3568))
- Adopt `derive_more` to reduce boilerplate across the codebase ([#3573](https://github.com/atuinsh/atuin/pull/3573))


### Performance

- *(search)* Scan history by recency until N unique ([#3553](https://github.com/atuinsh/atuin/issues/3553))
- Add `synchronous(Normal)` + `optimize_on_close` to record store SQLite ([#3577](https://github.com/atuinsh/atuin/issues/3577))
- Remove unnecessary clones in a hot path ([#3580](https://github.com/atuinsh/atuin/issues/3580))


### Refactor

- Implement `From<sqlx::Error>` and clean up `fix_error` ([#3484](https://github.com/atuinsh/atuin/issues/3484))
- Pull `fn into_utc` into `atuin-server-database` crate ([#3487](https://github.com/atuinsh/atuin/issues/3487))

## 18.16.1

### Bug Fixes

- *(shell/xonsh)* Use os.devnull instead of hard-coded /dev/null ([#3464](https://github.com/atuinsh/atuin/issues/3464))
- Atuin update on windows ([#3453](https://github.com/atuinsh/atuin/issues/3453))
- Ensure local key matches remote data before syncing ([#3474](https://github.com/atuinsh/atuin/issues/3474))


### Documentation

- Add related projects section to README


### Features

- *(ui)* Prominent banner for wrong-key errors at login/sync ([#3475](https://github.com/atuinsh/atuin/issues/3475))


### Miscellaneous Tasks

- Generate LLM-optimized docs ([#3468](https://github.com/atuinsh/atuin/issues/3468))
- Rename 'atuin hex' to 'atuin pty-proxy' ([#3473](https://github.com/atuinsh/atuin/issues/3473))

## 18.16.0

### Features

This release brings full agentic workflows to Atuin AI with file read+write tools, shell command execution, skills, and more. Check out [the docs for Atuin AI](https://docs.atuin.sh/cli/ai/introduction/) for more information.

- AI tool rendering overhaul + edit_file tool ([#3423](https://github.com/atuinsh/atuin/issues/3423))
- Implement write_file tool with overwrite safety ([#3432](https://github.com/atuinsh/atuin/issues/3432))
- Shell tool execution timeouts ([#3437](https://github.com/atuinsh/atuin/issues/3437))
- Send user-defined context with `TERMINAL.md` ([#3443](https://github.com/atuinsh/atuin/issues/3443))
- Add skill discovery, loading, and invocation ([#3444](https://github.com/atuinsh/atuin/issues/3444))


### Bug Fixes

- Shell tool preview stuck as Running after completion ([#3436](https://github.com/atuinsh/atuin/issues/3436))
- Require all subcommands covered for shell allow rules ([#3440](https://github.com/atuinsh/atuin/issues/3440))
- Minor issues with fish's vim mode(s) ([#3362](https://github.com/atuinsh/atuin/issues/3362))


### Documentation

- Document show_numeric_shortcuts ([#3433](https://github.com/atuinsh/atuin/issues/3433))
- Update for new server binary ([#3439](https://github.com/atuinsh/atuin/issues/3439))


### Miscellaneous Tasks

- Update to rust 1.95 ([#3426](https://github.com/atuinsh/atuin/issues/3426))
- Clarified note about regular expressions matching in path. ([#3427](https://github.com/atuinsh/atuin/issues/3427))
- Use cat -n format for read_file tool ([#3435](https://github.com/atuinsh/atuin/issues/3435))
- Update to eye_declare 0.5.1 ([#3449](https://github.com/atuinsh/atuin/issues/3449))


### Performance

- Reduce AI TUI rendering overhead for long conversations ([#3447](https://github.com/atuinsh/atuin/issues/3447))


### Refactor

- Replace ad-hoc dispatch with FSM + driver architecture ([#3434](https://github.com/atuinsh/atuin/issues/3434))

## 18.15.2

### Bug Fixes

- Tab doesn't insert suggested command ([#3420](https://github.com/atuinsh/atuin/issues/3420))

## 18.15.1

### Bug Fixes

- Enter runs suggested command when selecting permissions ([#3418](https://github.com/atuinsh/atuin/issues/3418))

## 18.15.0

### Bug Fixes

- Install script incorrectly tries to install opencode hooks ([#3410](https://github.com/atuinsh/atuin/issues/3410))
- Dependency fix ([#3414](https://github.com/atuinsh/atuin/issues/3414))
- Loss of loading spinners + tokio panic on exit ([#3415](https://github.com/atuinsh/atuin/issues/3415))


### Features

- Add OCI standard labels to Dockerfile ([#3412](https://github.com/atuinsh/atuin/issues/3412))
- Enable atuin hex for illumos ([#3413](https://github.com/atuinsh/atuin/issues/3413))
- Allow resuming previous AI sessions ([#3407](https://github.com/atuinsh/atuin/issues/3407))


### Miscellaneous Tasks

- Add release script ([#3411](https://github.com/atuinsh/atuin/issues/3411))

## 18.14.1

### Bug Fixes

- Ensure we can publish to crates ([#3403](https://github.com/atuinsh/atuin/issues/3403))
- Thread remote and content_length through system for server tool calls ([#3404](https://github.com/atuinsh/atuin/issues/3404))


### Documentation

- Add Tools & Permissions doc section ([#3402](https://github.com/atuinsh/atuin/issues/3402))


## 18.14.0

### Bug Fixes

- *(ui)* Make preview line breaking algorithm aware of CJK double-width characters ([#3360](https://github.com/atuinsh/atuin/issues/3360))
- *(ui)* When inverted, invert scroll events handling ([#3373](https://github.com/atuinsh/atuin/issues/3373))
- Replace `e>|` with `|` in nushell integration to restore history recording ([#3358](https://github.com/atuinsh/atuin/issues/3358))
- Resolve git worktrees to main repo in workspace filter ([#3366](https://github.com/atuinsh/atuin/issues/3366))
- Ensure daemon is running ([#3384](https://github.com/atuinsh/atuin/issues/3384))


### Documentation

- Remove docker-compose duplication ([#3376](https://github.com/atuinsh/atuin/issues/3376))
- Cover prefix mode properly ([#3383](https://github.com/atuinsh/atuin/issues/3383))
- Minor readability improvement to README ([#3381](https://github.com/atuinsh/atuin/issues/3381))


### Features

- Opt-in to sharing last command with ai ([#3367](https://github.com/atuinsh/atuin/issues/3367))
- Add 'atuin config' subcommand for reading and setting config values ([#3368](https://github.com/atuinsh/atuin/issues/3368))
- Option to disable mouse support ([#3372](https://github.com/atuinsh/atuin/issues/3372))
- Add support for deleting all matching commands via keybindings ([#3375](https://github.com/atuinsh/atuin/issues/3375))
- Add strip_trailing_whitespace, on by default ([#3390](https://github.com/atuinsh/atuin/issues/3390))
- Client-tool execution + permission system ([#3370](https://github.com/atuinsh/atuin/issues/3370))
- Add history tail for live monitoring view ([#3389](https://github.com/atuinsh/atuin/issues/3389))
- Track coding agent shell usage ([#3388](https://github.com/atuinsh/atuin/issues/3388))
- Remove agent search from tui ([#3397](https://github.com/atuinsh/atuin/issues/3397))
- Add pi hook installer ([#3398](https://github.com/atuinsh/atuin/issues/3398))
- Autoinstall ai shell history hooks ([#3399](https://github.com/atuinsh/atuin/issues/3399))


### Miscellaneous Tasks

- Update to eye-declare 0.3.0 ([#3365](https://github.com/atuinsh/atuin/issues/3365))
- Prepare 18.14.0-beta.1 release ([#3393](https://github.com/atuinsh/atuin/issues/3393))


### Refactor

- Rename examples -> contrib ([#3400](https://github.com/atuinsh/atuin/issues/3400))


## 18.13.6

### Bug Fixes

- *(powershell)* Handle non-FileSystem drives ([#3353](https://github.com/atuinsh/atuin/issues/3353))
- Remove unnecessary arboard/image-data default feature ([#3345](https://github.com/atuinsh/atuin/issues/3345))
- Use printf to append fish shell init block ([#3346](https://github.com/atuinsh/atuin/issues/3346))
- Set WorkingDirectory in PowerShell Invoke-AtuinSearch ([#3351](https://github.com/atuinsh/atuin/issues/3351))


### Features

- Use eye-declare for more performant and flexible AI TUI ([#3343](https://github.com/atuinsh/atuin/issues/3343))


### Miscellaneous Tasks

- *(ci)* Switch most workflows to depot ci ([#3352](https://github.com/atuinsh/atuin/issues/3352))
- Prepare 18.13.6 release ([#3356](https://github.com/atuinsh/atuin/issues/3356))


## 18.13.5

### Bug Fixes

- Atuin Hex fails to init on bash and zsh ([#3341](https://github.com/atuinsh/atuin/issues/3341))


### Documentation

- Fix duplicated word in Kubernetes guide ([#3338](https://github.com/atuinsh/atuin/issues/3338))


### Miscellaneous Tasks

- Prepare 18.13.5 ([#3342](https://github.com/atuinsh/atuin/issues/3342))


## 18.13.4

### Bug Fixes

- *(ai)* Restore url-quote-magic for ? in zsh ([#3304](https://github.com/atuinsh/atuin/issues/3304))
- Redirect tty0 when running setup
- Redirect tty0 when running setup ([#3302](https://github.com/atuinsh/atuin/issues/3302))
- Call ensure_hub_session even if primary sync endpoint is self-hosted
- Call ensure_hub_session even if primary sync endpoint is self-hosted ([#3301](https://github.com/atuinsh/atuin/issues/3301))
- Remove per-event mouse capture toggling that leaked ANSI to stdout ([#3299](https://github.com/atuinsh/atuin/issues/3299))
- Clarify what data is sent when using Atuin AI during setup (only OS and shell) ([#3290](https://github.com/atuinsh/atuin/issues/3290))
- Better tty check ([#3313](https://github.com/atuinsh/atuin/issues/3313))
- Disable features in init when that feature is explicitly disabled ([#3328](https://github.com/atuinsh/atuin/issues/3328))
- Don't run 'atuin init' in 'atuin hex init' — each must be initialized separately ([#3334](https://github.com/atuinsh/atuin/issues/3334))


### Documentation

- Fix typo in FAQ alternatives section ([#3292](https://github.com/atuinsh/atuin/issues/3292))
- Remove 'experimental' status from Atuin Daemon
- Remove 'experimental' status from Atuin Daemon ([#3295](https://github.com/atuinsh/atuin/issues/3295))
- Add inline_height_shell_up_key_binding ([#3270](https://github.com/atuinsh/atuin/issues/3270))


### Features

- Report distro name with OS for distro-specific commands ([#3289](https://github.com/atuinsh/atuin/issues/3289))
- Allow setting kv values from stdin
- Error if value not provided and no stdin
- Add a small atuin label to the ai box ([#3309](https://github.com/atuinsh/atuin/issues/3309))
- Allow running `atuin search -i` as subcommand on Windows ([#3250](https://github.com/atuinsh/atuin/issues/3250))
- Hex init nu ([#3330](https://github.com/atuinsh/atuin/issues/3330))


### Miscellaneous Tasks

- *(ci)* Tag docker images with semantic versions on tag creation ([#3316](https://github.com/atuinsh/atuin/issues/3316))
- Replace atuin-ai rendering with component-oriented system ([#3288](https://github.com/atuinsh/atuin/issues/3288))
- Refactor CLI auth flows and token storage ([#3317](https://github.com/atuinsh/atuin/issues/3317))


## 18.13.3

### Bug Fixes

- Nushell 0.111; future Nushell 0.112 support ([#3266](https://github.com/atuinsh/atuin/issues/3266))


### Features

- Call atuin setup from install script ([#3265](https://github.com/atuinsh/atuin/issues/3265))
- Allow headless account ops against Hub server ([#3280](https://github.com/atuinsh/atuin/issues/3280))
- Add custom filtering and scoring mechanisms


### Miscellaneous Tasks

- *(ci)* Migrate to depot runners ([#3279](https://github.com/atuinsh/atuin/issues/3279))
- *(ci)* Use depot to build docker images too ([#3281](https://github.com/atuinsh/atuin/issues/3281))
- *(ci)* Use github for macos
- Update changelog
- Update permissions in Docker workflow ([#3283](https://github.com/atuinsh/atuin/issues/3283))
- Change CHANGELOG format to be easier to parse
- Symlink changelog so dist can pick it up
- Vendor nucleo-ext + fork, so we can depend on our changes properly ([#3284](https://github.com/atuinsh/atuin/issues/3284))
- Update changelog


## 18.13.2

### Miscellaneous Tasks

- *(release)* Building windows aarch64 was overly optimistic
- Update changelog


## 18.13.1

### Miscellaneous Tasks

- *(release)* Update dist, remove custom runners
- Update changelog


## 18.13.0

### Bug Fixes

- *(deps)* Add use-dev-tty to crossterm in atuin-ai ([#3185](https://github.com/atuinsh/atuin/issues/3185))
- *(docs)* Update Postgres volume path in Docker as required by pg18 ([#3174](https://github.com/atuinsh/atuin/issues/3174))
- Systemd Exec for separate server binary ([#3176](https://github.com/atuinsh/atuin/issues/3176))
- Multiline commands with fish ([#3179](https://github.com/atuinsh/atuin/issues/3179))
- Silent DB failures e.g. when disk is full ([#3183](https://github.com/atuinsh/atuin/issues/3183))
- Forward $PATH to tmux popup in zsh ([#3198](https://github.com/atuinsh/atuin/issues/3198))
- Dramatically decrease daemon memory usage ([#3211](https://github.com/atuinsh/atuin/issues/3211))
- Regen cargo dist
- Clear script database before rebuild to prevent unique constraint violation ([#3232](https://github.com/atuinsh/atuin/issues/3232))
- Support Nushell 0.111 ([#3249](https://github.com/atuinsh/atuin/issues/3249))
- Ctrl-c not exiting ai ([#3256](https://github.com/atuinsh/atuin/issues/3256))


### Documentation

- Update config.md to remove NuShell support note ([#3190](https://github.com/atuinsh/atuin/issues/3190))
- Document `search.filters` ([#3195](https://github.com/atuinsh/atuin/issues/3195))
- Clean up doc references for sqlite-based self-hosting ([#3216](https://github.com/atuinsh/atuin/issues/3216))
- Document daemon-fuzzy search mode ([#3254](https://github.com/atuinsh/atuin/issues/3254))


### Features

- *(docs)* Add Shell Integration and Interoperability docs ([#3163](https://github.com/atuinsh/atuin/issues/3163))
- `switch-context` ([#3149](https://github.com/atuinsh/atuin/issues/3149))
- Add Hub authentication for future sync + extra features ([#3010](https://github.com/atuinsh/atuin/issues/3010))
- Add Atuin AI inline CLI MVP ([#3178](https://github.com/atuinsh/atuin/issues/3178))
- Add autostart and pid management to daemon ([#3180](https://github.com/atuinsh/atuin/issues/3180))
- Generate commands or ask questions with `atuin ai` ([#3199](https://github.com/atuinsh/atuin/issues/3199))
- Add history author/intent metadata and v1 record version ([#3205](https://github.com/atuinsh/atuin/issues/3205))
- In-memory search index with atuin daemon ([#3201](https://github.com/atuinsh/atuin/issues/3201))
- Update script for smoother setup ([#3230](https://github.com/atuinsh/atuin/issues/3230))
- Initial draft of atuin-shell ([#3206](https://github.com/atuinsh/atuin/issues/3206))
- Allow setting multipliers for frequency, recency, and frecency scores ([#3235](https://github.com/atuinsh/atuin/issues/3235))
- Allow running `atuin search -i` as subcommand ([#3208](https://github.com/atuinsh/atuin/issues/3208))
- Use pty proxy for rendering tui popups without clearing the terminal ([#3234](https://github.com/atuinsh/atuin/issues/3234))
- Allow authenticating with Atuin Hub ([#3237](https://github.com/atuinsh/atuin/issues/3237))
- Initialize Atuin AI by default with `atuin init` ([#3255](https://github.com/atuinsh/atuin/issues/3255))
- Add `atuin setup` ([#3257](https://github.com/atuinsh/atuin/issues/3257))


### Miscellaneous Tasks

- Update changelog
- Update changelog
- Update changelog
- Use workspace versions ([#3210](https://github.com/atuinsh/atuin/issues/3210))
- Move atuin ai subcommand into core binary ([#3212](https://github.com/atuinsh/atuin/issues/3212))
- Update changelog
- Update to Rust 1.94 ([#3247](https://github.com/atuinsh/atuin/issues/3247))
- Strip symbols in dist profile to reduce binary size
- Upgrade thiserror 1.x to 2.x to deduplicate dependency
- Upgrade axum 0.7 to 0.8 to deduplicate with tonic's axum
- Update changelog
- Update changelog
- Update changelog
- Update changelog


## 18.12.1

### Bug Fixes

- *(shell)* Fix ATUIN_SESSION errors in tmux popup ([#3170](https://github.com/atuinsh/atuin/issues/3170))
- *(tui)* Enter in vim normal mode, shift-tab keybind ([#3158](https://github.com/atuinsh/atuin/issues/3158))
- Server start commands for Docker. ([#3160](https://github.com/atuinsh/atuin/issues/3160))


### Features

- Expand keybinding system with vim motions, media keys, and inspector improvements ([#3161](https://github.com/atuinsh/atuin/issues/3161))
- Add original-input-empty keybind condition ([#3171](https://github.com/atuinsh/atuin/issues/3171))


### Miscellaneous Tasks

- Update changelog


## 18.12.0

### Bug Fixes

- *(powershell)* Preserve `$LASTEXITCODE` ([#3120](https://github.com/atuinsh/atuin/issues/3120))
- *(powershell)* Display search stderr ([#3146](https://github.com/atuinsh/atuin/issues/3146))
- *(search)* Allow hyphen-prefixed query args like `---` ([#3129](https://github.com/atuinsh/atuin/issues/3129))
- *(tui)* Space and F1-F24 keys not handled properly by new keybind system ([#3138](https://github.com/atuinsh/atuin/issues/3138))
- *(ui)* Don't draw a leading space for command
- *(ui)* Time column can take up to 9 cells
- *(ui)* Align cursor with the expand column (usually the command)
- *(ui)* Align cursor when expand column is in the middle ([#3103](https://github.com/atuinsh/atuin/issues/3103))
- Zsh import multiline issue ([#2799](https://github.com/atuinsh/atuin/issues/2799))
- Do not hit sync v1 endpoints for status
- Do not hit sync v1 endpoints for status ([#3102](https://github.com/atuinsh/atuin/issues/3102))
- Do not set ATUIN_SESSION if it is already set ([#3107](https://github.com/atuinsh/atuin/issues/3107))
- Custom data dir test on windows ([#3109](https://github.com/atuinsh/atuin/issues/3109))
- New session on shlvl change ([#3111](https://github.com/atuinsh/atuin/issues/3111))
- Larger exit column width on Windows ([#3119](https://github.com/atuinsh/atuin/issues/3119))
- Halt sync loop if server returns an empty page ([#3122](https://github.com/atuinsh/atuin/issues/3122))
- Use directories crate for home dir resolution ([#3125](https://github.com/atuinsh/atuin/issues/3125))
- Tab behaving like enter, eprintln ([#3135](https://github.com/atuinsh/atuin/issues/3135))
- Issue with shift and modifier keys ([#3143](https://github.com/atuinsh/atuin/issues/3143))
- Remove invalid IF EXISTS from sqlite drop column migration ([#3145](https://github.com/atuinsh/atuin/issues/3145))


### Documentation

- *(CONTRIBUTING)* Update links ([#3117](https://github.com/atuinsh/atuin/issues/3117))
- *(README)* Update links ([#3116](https://github.com/atuinsh/atuin/issues/3116))
- *(config)* Clarify scope of directory filter_mode ([#3082](https://github.com/atuinsh/atuin/issues/3082))
- *(configuration)* Describe new utility "atuin-bind" for Bash ([#3064](https://github.com/atuinsh/atuin/issues/3064))
- *(installation)* Add mise alternative installation method ([#3066](https://github.com/atuinsh/atuin/issues/3066))
- Various improvements to the `atuin import` docs ([#3062](https://github.com/atuinsh/atuin/issues/3062))
- Disambiguate 'setup' (noun) vs. 'set up' (verb) ([#3061](https://github.com/atuinsh/atuin/issues/3061))
- Fix punctuation and grammar in basic usage guide ([#3063](https://github.com/atuinsh/atuin/issues/3063))
- Expand and clarify usage of the history prune command ([#3084](https://github.com/atuinsh/atuin/issues/3084))
- Small edit to themes website file ([#3069](https://github.com/atuinsh/atuin/issues/3069))
- Config/ with initial uid:gid
- Add PowerShell install instructions
- Add PowerShell and Windows install instructions ([#3096](https://github.com/atuinsh/atuin/issues/3096))
- Update the `[keys]` docs ([#3114](https://github.com/atuinsh/atuin/issues/3114))
- Add history deletion guide ([#3130](https://github.com/atuinsh/atuin/issues/3130))
- Update how to use Docker to self-host ([#3148](https://github.com/atuinsh/atuin/issues/3148))
- Add IRC contact information to README


### Features

- *(dotfiles)* Add sort and filter options to alias/var list ([#3131](https://github.com/atuinsh/atuin/issues/3131))
- *(theme)* Note new default theme name and syntax ([#3080](https://github.com/atuinsh/atuin/issues/3080))
- *(tui)* Add clear-to-start/end actions ([#3141](https://github.com/atuinsh/atuin/issues/3141))
- *(ui)* Highlight fulltext search as fulltext search instead of fuzzy search
- *(ui)* Highlight fulltext search as fulltext search instead of fuzzy search ([#3098](https://github.com/atuinsh/atuin/issues/3098))
- *(ultracompact)* Adds setting for ultracompact mode ([#3079](https://github.com/atuinsh/atuin/issues/3079))
- Add custom column support ([#3089](https://github.com/atuinsh/atuin/issues/3089))
- Left arrow/backspace on empty to start edit ([#3090](https://github.com/atuinsh/atuin/issues/3090))
- Add more vim movement bindings for navigation ([#3041](https://github.com/atuinsh/atuin/issues/3041))
- Support setting a custom data dir in config ([#3105](https://github.com/atuinsh/atuin/issues/3105))
- Remove user verification functionality ([#3108](https://github.com/atuinsh/atuin/issues/3108))
- Add option to use tmux display-popup ([#3058](https://github.com/atuinsh/atuin/issues/3058))
- Move atuin-server to its own binary ([#3112](https://github.com/atuinsh/atuin/issues/3112))
- Add a parameter to the sync to specify the download/upload page ([#2408](https://github.com/atuinsh/atuin/issues/2408))
- Replace several files with a sqlite db ([#3128](https://github.com/atuinsh/atuin/issues/3128))
- Add new custom keybinding system for search TUI ([#3127](https://github.com/atuinsh/atuin/issues/3127))


### Miscellaneous Tasks

- Remove total_history from api index response ([#3094](https://github.com/atuinsh/atuin/issues/3094))
  - **BREAKING**: remove total_history from api index response ([#3094](https://github.com/atuinsh/atuin/issues/3094))
- Update to rust 1.93
- Update to rust 1.93 ([#3101](https://github.com/atuinsh/atuin/issues/3101))
- Update changelog
- Update agents.md ([#3126](https://github.com/atuinsh/atuin/issues/3126))
- Update changelog
- Update changelog
- Update changelog


### Theming

- Explain how to set ANSI codes directly ([#3065](https://github.com/atuinsh/atuin/issues/3065))


### Faq

- Add alternative projects ([#3076](https://github.com/atuinsh/atuin/issues/3076))


## 18.11.0

### Bug Fixes

- *(bash)* Fix issues with intermediate key sequences in the vi editing mode ([#2977](https://github.com/atuinsh/atuin/issues/2977))
- *(bash)* Work around a keybinding bug of Bash 5.1 ([#2975](https://github.com/atuinsh/atuin/issues/2975))
- *(bash/blesh)* Suppress error message for auto-complete source ([#2976](https://github.com/atuinsh/atuin/issues/2976))
- *(powershell)* Run `atuin history end` in the background ([#3034](https://github.com/atuinsh/atuin/issues/3034))
- *(powershell)* Add error safety and cleanup ([#3040](https://github.com/atuinsh/atuin/issues/3040))
- Highlight the correct place when multibyte characters are involved ([#2965](https://github.com/atuinsh/atuin/issues/2965))
- Prevent interactive search crash when update check fails ([#3016](https://github.com/atuinsh/atuin/issues/3016))
- Move thorough search through search.filters w/ workspaces ([#2703](https://github.com/atuinsh/atuin/issues/2703))


### Documentation

- Migrate docs from separate repo to `docs` subfolder ([#3018](https://github.com/atuinsh/atuin/issues/3018))


### Features

- Support additional history filenames in replxx importer ([#3005](https://github.com/atuinsh/atuin/issues/3005))
- Add colors to --help/-h ([#3000](https://github.com/atuinsh/atuin/issues/3000))
- Add support for read replicas to postgres ([#3029](https://github.com/atuinsh/atuin/issues/3029))
- Allow disabling sync v1 ([#3030](https://github.com/atuinsh/atuin/issues/3030))
- Consider atuin dotfile aliases when calculating atuin wrapped ([#3048](https://github.com/atuinsh/atuin/issues/3048))
- Add session and uuid column support to history list ([#3049](https://github.com/atuinsh/atuin/issues/3049))


### Miscellaneous Tasks

- *(nix)* Prevent deprecation warning on evaluation ([#3006](https://github.com/atuinsh/atuin/issues/3006))
- Update changelog
- Adjust update wording ([#2974](https://github.com/atuinsh/atuin/issues/2974))
- Add Windows builds, second try ([#2966](https://github.com/atuinsh/atuin/issues/2966))
- Update to rust 1.91 ([#2981](https://github.com/atuinsh/atuin/issues/2981))
- Add Atuin Desktop information to install script
- Remove trailing whitespace ([#2985](https://github.com/atuinsh/atuin/issues/2985))
- Fix typo ([#2994](https://github.com/atuinsh/atuin/issues/2994))
- Clarify docstring of the enter_accept config key ([#3003](https://github.com/atuinsh/atuin/issues/3003))
- Fix github action syntax for variables ([#2998](https://github.com/atuinsh/atuin/issues/2998))
- Add AGENTS.md
- Update changelog
- Remove x86_64 mac from build targets ([#3052](https://github.com/atuinsh/atuin/issues/3052))


### Build

- *(nix)* Update rust toolchain hash ([#2990](https://github.com/atuinsh/atuin/issues/2990))


## 18.10.0

### Bug Fixes

- Stats ngram window size cli parsing ([#2946](https://github.com/atuinsh/atuin/issues/2946))


### Features

- *(bash)* Use Readline's accept-line for enter_accept ([#2953](https://github.com/atuinsh/atuin/issues/2953))
- Add commit to displayed version info ([#2922](https://github.com/atuinsh/atuin/issues/2922))
- Add import from PowerShell history ([#2864](https://github.com/atuinsh/atuin/issues/2864))
- Interactive Inspector ([#2319](https://github.com/atuinsh/atuin/issues/2319))
- Nu ≥ 0.106.0 support commandline accept ([#2957](https://github.com/atuinsh/atuin/issues/2957))


### Miscellaneous Tasks

- Update rusty_paseto and rusty_paserk ([#2942](https://github.com/atuinsh/atuin/issues/2942))
- Update changelog


## 18.9.0

### Bug Fixes

- *(dotfiles)* Properly escape spaces/quotes in vars
- Clippy issues on Windows ([#2856](https://github.com/atuinsh/atuin/issues/2856))
- Honor timezone in inspector stats ([#2853](https://github.com/atuinsh/atuin/issues/2853))
- Make status exit 1 if not logged in ([#2843](https://github.com/atuinsh/atuin/issues/2843))
- Match logic of theme directory with settings directory, so ATUIN_CONFIG_DIR is respected ([#2707](https://github.com/atuinsh/atuin/issues/2707))
- Expand path for daemon.socket_path ([#2870](https://github.com/atuinsh/atuin/issues/2870))
- Use fullscreen if `inline_height` is too large ([#2888](https://github.com/atuinsh/atuin/issues/2888))
- Clean up new rustc and clippy warnings on Rust 1.89
- `cargo update` and changes needed to accomodate it
- Run `cargo fmt`
- Clippy warnings I don't have on my version of clippy
- Add forgotten `rust-toolchain.toml` to match changes (oops)
- Update version in Cargo.toml + github workflows
- Clippy warnings
- Dissociate command_chaining from enter_accept
- Remove __atuin_chain_command__ prefix
- Docker compose link ([#2914](https://github.com/atuinsh/atuin/issues/2914))
- Fish up binding ([#2902](https://github.com/atuinsh/atuin/issues/2902))


### Features

- *(stats)* Add dotnet to default common subcommands
- *(tui)* Select entries using number in vim-normal mode. closes #2368 ([#2893](https://github.com/atuinsh/atuin/issues/2893))
- *(tui)* Add show_numeric_shortcuts config to hide 1-9 shortcuts ([#2766](https://github.com/atuinsh/atuin/issues/2766))
- Highlight matches in interactive search ([#2653](https://github.com/atuinsh/atuin/issues/2653))
- Add session-preload filter mode to include global history from before session start
- Add various acceptance keys ([#2928](https://github.com/atuinsh/atuin/issues/2928))
- More accurately filter secret tokens ([#2932](https://github.com/atuinsh/atuin/issues/2932))
- Add shell pipelines to command chaining ([#2938](https://github.com/atuinsh/atuin/issues/2938))


### Miscellaneous Tasks

- Update changelog
- Remove legacy Apple SDK frameworks ([#2885](https://github.com/atuinsh/atuin/issues/2885))
- Update dist workflows
- Update to Rust 1.90 ([#2916](https://github.com/atuinsh/atuin/issues/2916))


### Refactor

- Shell environment variables


### Build

- Update flake.nix with new sha256


## 18.8.0

### Bug Fixes

- *(build)* Enable sqlite feature for sqlite server ([#2848](https://github.com/atuinsh/atuin/issues/2848))
- Make login exit 1 if already logged in ([#2832](https://github.com/atuinsh/atuin/issues/2832))
- Use transaction for idx consistency checking ([#2840](https://github.com/atuinsh/atuin/issues/2840))
- Ensure the idx cache is cleaned on deletion, only insert if records are inserted ([#2841](https://github.com/atuinsh/atuin/issues/2841))


### Features

- Command chaining ([#2834](https://github.com/atuinsh/atuin/issues/2834))
- Add info for 'official' plugins ([#2835](https://github.com/atuinsh/atuin/issues/2835))
- Support multi part commands ([#2836](https://github.com/atuinsh/atuin/issues/2836)) ([#2837](https://github.com/atuinsh/atuin/issues/2837))
- Add inline_height_shell_up_key_binding option ([#2817](https://github.com/atuinsh/atuin/issues/2817))
- Add IDX_CACHE_ROLLOUT ([#2850](https://github.com/atuinsh/atuin/issues/2850))


### Miscellaneous Tasks

- Update to rust 1.88 ([#2815](https://github.com/atuinsh/atuin/issues/2815))


### Nushell

- Fix `get -i` deprecation ([#2829](https://github.com/atuinsh/atuin/issues/2829))


## 18.7.1

### Bug Fixes

- Add check for postgresql prefix ([#2825](https://github.com/atuinsh/atuin/issues/2825))


### Miscellaneous Tasks

- Update changelog


## 18.7.0

### Bug Fixes

- *(api)* Allow trailing slashes in sync_address ([#2760](https://github.com/atuinsh/atuin/issues/2760))
- *(doctor)* Mention the required ble.sh version ([#2774](https://github.com/atuinsh/atuin/issues/2774))
- *(search)* Prevent panic on malformed format strings ([#2776](https://github.com/atuinsh/atuin/issues/2776)) ([#2777](https://github.com/atuinsh/atuin/issues/2777))
- Clarify that HISTFILE, if used, must be exported ([#2758](https://github.com/atuinsh/atuin/issues/2758))
- Don't print errors in `zsh_autosuggest` helper ([#2780](https://github.com/atuinsh/atuin/issues/2780))
- `atuin.nu` enchancements ([#2778](https://github.com/atuinsh/atuin/issues/2778))
- Refuse "--dupkeep 0" ([#2807](https://github.com/atuinsh/atuin/issues/2807))


### Features

- Add sqlite server support for self-hosting ([#2770](https://github.com/atuinsh/atuin/issues/2770))


### Miscellaneous Tasks

- *(ci)* Install toolchain that matches rust-toolchain.toml ([#2759](https://github.com/atuinsh/atuin/issues/2759))
- Allow setting script DB path ([#2750](https://github.com/atuinsh/atuin/issues/2750))


## 18.6.1

### Bug Fixes

- Selection vs render issue ([#2706](https://github.com/atuinsh/atuin/issues/2706))


### Features

- *(stats)* Add jj to default common subcommands ([#2708](https://github.com/atuinsh/atuin/issues/2708))
- Delete duplicate history ([#2697](https://github.com/atuinsh/atuin/issues/2697))
- Sort `atuin store status` output ([#2719](https://github.com/atuinsh/atuin/issues/2719))
- Implement KV as a write-through cache ([#2732](https://github.com/atuinsh/atuin/issues/2732))


### Miscellaneous Tasks

- Use native github arm64 runner ([#2690](https://github.com/atuinsh/atuin/issues/2690))
- Fix typos ([#2668](https://github.com/atuinsh/atuin/issues/2668))


## 18.5.0

### Bug Fixes

- *(1289)* Clear terminal area if inline ([#2600](https://github.com/atuinsh/atuin/issues/2600))
- *(bash)* Fix preexec of child Bash session started by enter_accept ([#2558](https://github.com/atuinsh/atuin/issues/2558))
- *(build)* Change atuin-daemon build script .proto paths ([#2638](https://github.com/atuinsh/atuin/issues/2638))
- *(kv)* Filter deleted keys from `kv list` ([#2665](https://github.com/atuinsh/atuin/issues/2665))
- *(stats)* Ignore leading environment variables when calculating stats ([#2659](https://github.com/atuinsh/atuin/issues/2659))
- *(wrapped)* Fix crash when history is empty ([#2508](https://github.com/atuinsh/atuin/issues/2508))
- *(zsh)* Fix an error introduced earilier with support for bracketed paste mode ([#2651](https://github.com/atuinsh/atuin/issues/2651))
- *(zsh)* Avoid calling user-defined widgets when searching for history position ([#2670](https://github.com/atuinsh/atuin/issues/2670))
- Add .histfile as file to look for when doing atuin import zsh ([#2588](https://github.com/atuinsh/atuin/issues/2588))
- Panic when invoking delete on empty tui ([#2584](https://github.com/atuinsh/atuin/issues/2584))
- Sql files checksums ([#2601](https://github.com/atuinsh/atuin/issues/2601))
- Up binding with fish 4.0 ([#2613](https://github.com/atuinsh/atuin/issues/2613)) ([#2616](https://github.com/atuinsh/atuin/issues/2616))
- Don't save empty commands ([#2605](https://github.com/atuinsh/atuin/issues/2605))
- Improve broken symlink error handling ([#2589](https://github.com/atuinsh/atuin/issues/2589))
- Multiline command does not honour max_preview_height ([#2624](https://github.com/atuinsh/atuin/issues/2624))
- Typeerror in client sync code ([#2647](https://github.com/atuinsh/atuin/issues/2647))
- Add redundant clones to clippy and cleanup instances of it ([#2654](https://github.com/atuinsh/atuin/issues/2654))
- Allow -ve values for timezone ([#2609](https://github.com/atuinsh/atuin/issues/2609))
- Fish up binding bug ([#2677](https://github.com/atuinsh/atuin/issues/2677))
- Switch to astral cargo-dist ([#2687](https://github.com/atuinsh/atuin/issues/2687))


### Documentation

- Update logo and badges in README for zh-CN ([#2392](https://github.com/atuinsh/atuin/issues/2392))


### Features

- *(client)* Update AWS secrets env var handling checks ([#2501](https://github.com/atuinsh/atuin/issues/2501))
- *(health)* Add health check endpoint at `/healthz` ([#2549](https://github.com/atuinsh/atuin/issues/2549))
- *(kv)* Add support for 'atuin kv delete' ([#2660](https://github.com/atuinsh/atuin/issues/2660))
- *(wrapped)* Add more pkg managers ([#2503](https://github.com/atuinsh/atuin/issues/2503))
- *(zsh)* Try to go to the position in zsh's history ([#1469](https://github.com/atuinsh/atuin/issues/1469))
- *(zsh)* Re-enable bracketed paste ([#2646](https://github.com/atuinsh/atuin/issues/2646))
- Add the --print0 option to search ([#2562](https://github.com/atuinsh/atuin/issues/2562))
- Make new arrow key behavior configurable ([#2606](https://github.com/atuinsh/atuin/issues/2606))
- Use readline binding for ctrl-a when it is not the prefix ([#2626](https://github.com/atuinsh/atuin/issues/2626))
- Option to include duplicate commands when printing history commands ([#2407](https://github.com/atuinsh/atuin/issues/2407))
- Binaries as subcommands ([#2661](https://github.com/atuinsh/atuin/issues/2661))
- Support storing, syncing and executing scripts ([#2644](https://github.com/atuinsh/atuin/issues/2644))
- Add 'atuin scripts rm' and 'atuin scripts ls' aliases; allow reading from stdin ([#2680](https://github.com/atuinsh/atuin/issues/2680))


### Miscellaneous Tasks

- Remove unneeded dependencies ([#2523](https://github.com/atuinsh/atuin/issues/2523))
- Update rust toolchain to 1.85 ([#2618](https://github.com/atuinsh/atuin/issues/2618))
- Align daemon and client sync freq ([#2628](https://github.com/atuinsh/atuin/issues/2628))
- Migrate to rust 2024 ([#2635](https://github.com/atuinsh/atuin/issues/2635))
- Show host and user in inspector ([#2634](https://github.com/atuinsh/atuin/issues/2634))
- Update to rust 1.85.1 ([#2642](https://github.com/atuinsh/atuin/issues/2642))
- Update to rust 1.86 ([#2666](https://github.com/atuinsh/atuin/issues/2666))


### Performance

- Cache `SECRET_PATTERNS`'s `RegexSet` ([#2570](https://github.com/atuinsh/atuin/issues/2570))


### Styling

- Avoid calling `unwrap()` when we don't have to ([#2519](https://github.com/atuinsh/atuin/issues/2519))


### Build

- *(nix)* Bump `flake.lock` ([#2637](https://github.com/atuinsh/atuin/issues/2637))


### Flake.lock

- Update ([#2463](https://github.com/atuinsh/atuin/issues/2463))


## 18.4.0

### Bug Fixes

- *(crate)* Add missing description ([#2106](https://github.com/atuinsh/atuin/issues/2106))
- *(crate)* Add description to daemon crate ([#2107](https://github.com/atuinsh/atuin/issues/2107))
- *(daemon)* Add context to error when unable to connect ([#2394](https://github.com/atuinsh/atuin/issues/2394))
- *(deps)* Pin tiny_bip to 1.0.0 until breaking change resolved ([#2412](https://github.com/atuinsh/atuin/issues/2412))
- *(docker)* Update Dockerfile ([#2369](https://github.com/atuinsh/atuin/issues/2369))
- *(gui)* Update deps ([#2116](https://github.com/atuinsh/atuin/issues/2116))
- *(gui)* Add support for checking if the cli is installed on windows ([#2162](https://github.com/atuinsh/atuin/issues/2162))
- *(gui)* WeekInfo call on Edge ([#2252](https://github.com/atuinsh/atuin/issues/2252))
- *(gui)* Add \r for windows (shouldn't effect unix bc they should ignore it) ([#2253](https://github.com/atuinsh/atuin/issues/2253))
- *(gui)* Terminal resize overflow ([#2285](https://github.com/atuinsh/atuin/issues/2285))
- *(gui)* Kill child on block stop ([#2288](https://github.com/atuinsh/atuin/issues/2288))
- *(gui)* Do not hardcode db path ([#2309](https://github.com/atuinsh/atuin/issues/2309))
- *(gui)* Double return on mac/linux ([#2311](https://github.com/atuinsh/atuin/issues/2311))
- *(gui)* Cursor positioning on new doc creation ([#2310](https://github.com/atuinsh/atuin/issues/2310))
- *(gui)* Random ts errors ([#2316](https://github.com/atuinsh/atuin/issues/2316))
- *(history)* Logic for store_failed=false ([#2284](https://github.com/atuinsh/atuin/issues/2284))
- *(mail)* Incorrect alias and error logs ([#2346](https://github.com/atuinsh/atuin/issues/2346))
- *(mail)* Enable correct tls features for postmark client ([#2347](https://github.com/atuinsh/atuin/issues/2347))
- *(theme)* Restore original colours ([#2339](https://github.com/atuinsh/atuin/issues/2339))
- *(themes)* Restore default theme, refactor ([#2294](https://github.com/atuinsh/atuin/issues/2294))
- *(tui)* Press ctrl-a twice should jump to beginning of line ([#2246](https://github.com/atuinsh/atuin/issues/2246))
- *(tui)* Don't panic when search result is empty and up is pressed ([#2395](https://github.com/atuinsh/atuin/issues/2395))
- Cargo binstall config ([#2112](https://github.com/atuinsh/atuin/issues/2112))
- Unitless sync_frequence = 0 not parsed by humantime ([#2154](https://github.com/atuinsh/atuin/issues/2154))
- Some --help comments didn't show properly ([#2176](https://github.com/atuinsh/atuin/issues/2176))
- Ensure we cleanup all tables when deleting ([#2191](https://github.com/atuinsh/atuin/issues/2191))
- Add idx cache unique index ([#2226](https://github.com/atuinsh/atuin/issues/2226))
- Idx cache inconsistency ([#2231](https://github.com/atuinsh/atuin/issues/2231))
- Ambiguous column name ([#2232](https://github.com/atuinsh/atuin/issues/2232))
- Atuin-daemon optional dependency ([#2306](https://github.com/atuinsh/atuin/issues/2306))
- Windows build error ([#2321](https://github.com/atuinsh/atuin/issues/2321))
- Codespell config still references the ui ([#2330](https://github.com/atuinsh/atuin/issues/2330))
- Remove dbg! macro ([#2355](https://github.com/atuinsh/atuin/issues/2355))
- Disable mail by default, resolve #2404 ([#2405](https://github.com/atuinsh/atuin/issues/2405))
- Time offset display in `atuin status` ([#2433](https://github.com/atuinsh/atuin/issues/2433))
- Disable the actuated mirror on the x86 docker builder ([#2443](https://github.com/atuinsh/atuin/issues/2443))


### Documentation

- *(README)* Fix broken link ([#2206](https://github.com/atuinsh/atuin/issues/2206))
- *(gui)* Update README ([#2283](https://github.com/atuinsh/atuin/issues/2283))
- Streamline readme ([#2203](https://github.com/atuinsh/atuin/issues/2203))
- Update quickstart install command ([#2205](https://github.com/atuinsh/atuin/issues/2205))


### Features

- *(bash/blesh)* Hook into BLE_ONLOAD to resolve loading order issue ([#2234](https://github.com/atuinsh/atuin/issues/2234))
- *(client)* Add filter mode enablement and ordering configuration ([#2430](https://github.com/atuinsh/atuin/issues/2430))
- *(daemon)* Follow XDG_RUNTIME_DIR if set ([#2171](https://github.com/atuinsh/atuin/issues/2171))
- *(gui)* Automatically install and setup the cli/shell ([#2139](https://github.com/atuinsh/atuin/issues/2139))
- *(gui)* Add activity calendar to the homepage ([#2160](https://github.com/atuinsh/atuin/issues/2160))
- *(gui)* Cache zustand store in localstorage ([#2168](https://github.com/atuinsh/atuin/issues/2168))
- *(gui)* Toast with prompt for cli install, rather than auto ([#2173](https://github.com/atuinsh/atuin/issues/2173))
- *(gui)* Runbooks that run ([#2233](https://github.com/atuinsh/atuin/issues/2233))
- *(gui)* Use fancy new side nav ([#2243](https://github.com/atuinsh/atuin/issues/2243))
- *(gui)* Add runbook list, ability to create and delete, sql storage ([#2282](https://github.com/atuinsh/atuin/issues/2282))
- *(gui)* Background terminals and more ([#2303](https://github.com/atuinsh/atuin/issues/2303))
- *(gui)* Clean up home page, fix a few bugs ([#2304](https://github.com/atuinsh/atuin/issues/2304))
- *(gui)* Allow interacting with the embedded terminal ([#2312](https://github.com/atuinsh/atuin/issues/2312))
- *(gui)* Directory block, re-org of some code ([#2314](https://github.com/atuinsh/atuin/issues/2314))
- *(gui)* Folder select dialogue for directory block ([#2315](https://github.com/atuinsh/atuin/issues/2315))
- *(history)* Filter out various environment variables containing potential secrets ([#2174](https://github.com/atuinsh/atuin/issues/2174))
- *(tui)* Configurable prefix character ([#2157](https://github.com/atuinsh/atuin/issues/2157))
- *(tui)* Customizable Themes ([#2236](https://github.com/atuinsh/atuin/issues/2236))
- *(tui)* Fixed preview height option ([#2286](https://github.com/atuinsh/atuin/issues/2286))
- Use cargo-dist installer from our install script ([#2108](https://github.com/atuinsh/atuin/issues/2108))
- Add user account verification ([#2190](https://github.com/atuinsh/atuin/issues/2190))
- Add GitLab PAT to secret patterns ([#2196](https://github.com/atuinsh/atuin/issues/2196))
- Add several other GitHub access token patterns ([#2200](https://github.com/atuinsh/atuin/issues/2200))
- Add npm, Netlify and Pulumi tokens to secret patterns ([#2210](https://github.com/atuinsh/atuin/issues/2210))
- Allow advertising a fake version to clients ([#2228](https://github.com/atuinsh/atuin/issues/2228))
- Monitor idx cache consistency before switching ([#2229](https://github.com/atuinsh/atuin/issues/2229))
- Ultracompact Mode (search-only) ([#2357](https://github.com/atuinsh/atuin/issues/2357))
- Right Arrow to modify selected command ([#2453](https://github.com/atuinsh/atuin/issues/2453))
- Provide additional clarity around key management ([#2467](https://github.com/atuinsh/atuin/issues/2467))
- Add `atuin wrapped` ([#2493](https://github.com/atuinsh/atuin/issues/2493))


### Miscellaneous Tasks

- *(build)* Compile protobufs with protox ([#2122](https://github.com/atuinsh/atuin/issues/2122))
- *(ci)* Do not run current ci for ui ([#2189](https://github.com/atuinsh/atuin/issues/2189))
- *(ci)* Codespell again ([#2332](https://github.com/atuinsh/atuin/issues/2332))
- *(deps-dev)* Bump @tauri-apps/cli in /ui ([#2135](https://github.com/atuinsh/atuin/issues/2135))
- *(deps-dev)* Bump vite from 5.2.13 to 5.3.1 in /ui ([#2150](https://github.com/atuinsh/atuin/issues/2150))
- *(deps-dev)* Bump @tauri-apps/cli in /ui ([#2277](https://github.com/atuinsh/atuin/issues/2277))
- *(deps-dev)* Bump tailwindcss from 3.4.4 to 3.4.6 in /ui ([#2301](https://github.com/atuinsh/atuin/issues/2301))
- *(install)* Use posix sh, not bash ([#2204](https://github.com/atuinsh/atuin/issues/2204))
- *(nix)* De-couple atuin nix build from nixpkgs rustc version ([#2123](https://github.com/atuinsh/atuin/issues/2123))
- Add installer e2e tests ([#2110](https://github.com/atuinsh/atuin/issues/2110))
- Remove unnecessary proto import ([#2120](https://github.com/atuinsh/atuin/issues/2120))
- Update to rust 1.78
- Add audit config, ignore RUSTSEC-2023-0071 ([#2126](https://github.com/atuinsh/atuin/issues/2126))
- Setup dependabot for the ui ([#2128](https://github.com/atuinsh/atuin/issues/2128))
- Cargo and pnpm update ([#2127](https://github.com/atuinsh/atuin/issues/2127))
- Update to rust 1.79 ([#2138](https://github.com/atuinsh/atuin/issues/2138))
- Update to cargo-dist 0.16, enable attestations ([#2156](https://github.com/atuinsh/atuin/issues/2156))
- Do not use package managers in installer ([#2201](https://github.com/atuinsh/atuin/issues/2201))
- Enable record sync by default ([#2255](https://github.com/atuinsh/atuin/issues/2255))
- Remove ui directory ([#2329](https://github.com/atuinsh/atuin/issues/2329))
- Update to rust 1.80 ([#2344](https://github.com/atuinsh/atuin/issues/2344))
- Update rust to `1.80.1` ([#2362](https://github.com/atuinsh/atuin/issues/2362))
- Enable inline height and compact by default ([#2249](https://github.com/atuinsh/atuin/issues/2249))
- Update to rust 1.82 ([#2432](https://github.com/atuinsh/atuin/issues/2432))
- Update cargo-dist ([#2471](https://github.com/atuinsh/atuin/issues/2471))


### Performance

- *(search)* Benchmark smart sort ([#2202](https://github.com/atuinsh/atuin/issues/2202))
- Create idx cache table ([#2140](https://github.com/atuinsh/atuin/issues/2140))
- Write to the idx cache ([#2225](https://github.com/atuinsh/atuin/issues/2225))


### Testing

- Add env ATUIN_TEST_LOCAL_TIMEOUT to control test timeout of SQLite ([#2337](https://github.com/atuinsh/atuin/issues/2337))


### Flake.lock

- Update ([#2213](https://github.com/atuinsh/atuin/issues/2213))
- Update ([#2378](https://github.com/atuinsh/atuin/issues/2378))
- Update ([#2402](https://github.com/atuinsh/atuin/issues/2402))


## 18.3.0

### Bug Fixes

- *(bash)* Fix a workaround for bash-5.2 keybindings ([#2060](https://github.com/atuinsh/atuin/issues/2060))
- *(ci)* Release workflow ([#1978](https://github.com/atuinsh/atuin/issues/1978))
- *(client)* Better error reporting on login/registration ([#2076](https://github.com/atuinsh/atuin/issues/2076))
- *(config)* Add quotes for strategy value in comment ([#1993](https://github.com/atuinsh/atuin/issues/1993))
- *(daemon)* Do not try to sync if logged out ([#2037](https://github.com/atuinsh/atuin/issues/2037))
- *(deps)* Replace parse_duration with humantime ([#2074](https://github.com/atuinsh/atuin/issues/2074))
- *(dotfiles)* Alias import with init output ([#1970](https://github.com/atuinsh/atuin/issues/1970))
- *(dotfiles)* Fish alias import ([#1972](https://github.com/atuinsh/atuin/issues/1972))
- *(dotfiles)* More fish alias import ([#1974](https://github.com/atuinsh/atuin/issues/1974))
- *(dotfiles)* Unquote aliases before quoting ([#1976](https://github.com/atuinsh/atuin/issues/1976))
- *(dotfiles)* Allow clearing aliases, disable import ([#1995](https://github.com/atuinsh/atuin/issues/1995))
- *(stats)* Generation for commands starting with a pipe ([#2058](https://github.com/atuinsh/atuin/issues/2058))
- *(ui)* Handle being logged out gracefully ([#2052](https://github.com/atuinsh/atuin/issues/2052))
- *(ui)* Fix mistake in last pr ([#2053](https://github.com/atuinsh/atuin/issues/2053))
- Support not-mac for default shell ([#1960](https://github.com/atuinsh/atuin/issues/1960))
- Adapt help to `enter_accept` config ([#2001](https://github.com/atuinsh/atuin/issues/2001))
- Add protobuf compiler to docker image ([#2009](https://github.com/atuinsh/atuin/issues/2009))
- Add incremental rebuild to daemon loop ([#2010](https://github.com/atuinsh/atuin/issues/2010))
- Alias enable/enabled in settings ([#2021](https://github.com/atuinsh/atuin/issues/2021))
- Bogus error message wording ([#1283](https://github.com/atuinsh/atuin/issues/1283))
- Save sync time in daemon ([#2029](https://github.com/atuinsh/atuin/issues/2029))
- Redact password in database URI when logging ([#2032](https://github.com/atuinsh/atuin/issues/2032))
- Save sync time in daemon ([#2051](https://github.com/atuinsh/atuin/issues/2051))
- Replace serde_yaml::to_string with serde_json::to_string_yaml ([#2087](https://github.com/atuinsh/atuin/issues/2087))


### Documentation

- Fix "From source" `cd` command ([#1973](https://github.com/atuinsh/atuin/issues/1973))
- Add docs for store subcommand ([#2097](https://github.com/atuinsh/atuin/issues/2097))


### Features

- *(daemon)* Add support for daemon on windows ([#2014](https://github.com/atuinsh/atuin/issues/2014))
- *(doctor)* Detect active preexec framework ([#1955](https://github.com/atuinsh/atuin/issues/1955))
- *(doctor)* Report sqlite version ([#2075](https://github.com/atuinsh/atuin/issues/2075))
- *(dotfiles)* Support syncing shell/env vars ([#1977](https://github.com/atuinsh/atuin/issues/1977))
- *(gui)* Work on home page, sort state ([#1956](https://github.com/atuinsh/atuin/issues/1956))
- *(history)* Create atuin-history, add stats to it ([#1990](https://github.com/atuinsh/atuin/issues/1990))
- *(install)* Add Tuxedo OS ([#2018](https://github.com/atuinsh/atuin/issues/2018))
- *(server)* Add me endpoint ([#1954](https://github.com/atuinsh/atuin/issues/1954))
- *(ui)* Scroll history infinitely ([#1999](https://github.com/atuinsh/atuin/issues/1999))
- *(ui)* Add history explore ([#2022](https://github.com/atuinsh/atuin/issues/2022))
- *(ui)* Use correct username on welcome screen ([#2050](https://github.com/atuinsh/atuin/issues/2050))
- *(ui)* Add login/register dialog ([#2056](https://github.com/atuinsh/atuin/issues/2056))
- *(ui)* Setup single-instance ([#2093](https://github.com/atuinsh/atuin/issues/2093))
- *(ui/dotfiles)* Add vars ([#1989](https://github.com/atuinsh/atuin/issues/1989))
- Allow ignoring failed commands ([#1957](https://github.com/atuinsh/atuin/issues/1957))
- Show preview auto ([#1804](https://github.com/atuinsh/atuin/issues/1804))
- Add background daemon ([#2006](https://github.com/atuinsh/atuin/issues/2006))
- Support importing from replxx history files ([#2024](https://github.com/atuinsh/atuin/issues/2024))
- Support systemd socket activation for daemon ([#2039](https://github.com/atuinsh/atuin/issues/2039))


### Miscellaneous Tasks

- *(ci)* Don't run "Update Nix Deps" CI on forks ([#2070](https://github.com/atuinsh/atuin/issues/2070))
- *(codespell)* Ignore CODE_OF_CONDUCT ([#2044](https://github.com/atuinsh/atuin/issues/2044))
- *(install)* Log cargo and rustc version ([#2068](https://github.com/atuinsh/atuin/issues/2068))
- *(release)* V18.3.0-prerelease.1 ([#2090](https://github.com/atuinsh/atuin/issues/2090))
- Move crates into crates/ dir ([#1958](https://github.com/atuinsh/atuin/issues/1958))
- Fix atuin crate readme ([#1959](https://github.com/atuinsh/atuin/issues/1959))
- Add some more logging to handlers ([#1971](https://github.com/atuinsh/atuin/issues/1971))
- Add some more debug logs ([#1979](https://github.com/atuinsh/atuin/issues/1979))
- Clarify default config file ([#2026](https://github.com/atuinsh/atuin/issues/2026))
- Handle rate limited responses ([#2057](https://github.com/atuinsh/atuin/issues/2057))
- Add Systemd config for self-hosted server ([#1879](https://github.com/atuinsh/atuin/issues/1879))
- Switch to cargo dist for releases ([#2085](https://github.com/atuinsh/atuin/issues/2085))
- Update email, gitignore, tweak ui ([#2094](https://github.com/atuinsh/atuin/issues/2094))
- Show scope in changelog ([#2102](https://github.com/atuinsh/atuin/issues/2102))


### Performance

- *(nushell)* Use version.(major|minor|patch) if available ([#1963](https://github.com/atuinsh/atuin/issues/1963))
- Only open the database for commands if strictly required ([#2043](https://github.com/atuinsh/atuin/issues/2043))


### Refactor

- Preview_auto to use enum and different option ([#1991](https://github.com/atuinsh/atuin/issues/1991))


## 18.2.0

### Bug Fixes

- *(bash)* Do not use "return" to cancel initialization ([#1928](https://github.com/atuinsh/atuin/issues/1928))
- *(crate)* Add missing description ([#1861](https://github.com/atuinsh/atuin/issues/1861))
- *(doctor)* Detect preexec plugin using env ATUIN_PREEXEC_BACKEND  ([#1856](https://github.com/atuinsh/atuin/issues/1856))
- *(install)* Install script echo ([#1899](https://github.com/atuinsh/atuin/issues/1899))
- *(nu)* Update atuin.nu to resolve 0.92 deprecation ([#1913](https://github.com/atuinsh/atuin/issues/1913))
- *(search)* Allow empty search ([#1866](https://github.com/atuinsh/atuin/issues/1866))
- *(search)* Case insensitive hostname filtering ([#1883](https://github.com/atuinsh/atuin/issues/1883))
- Pass search query in via env ([#1865](https://github.com/atuinsh/atuin/issues/1865))
- Pass search query in via env for *Nushell* ([#1874](https://github.com/atuinsh/atuin/issues/1874))
- Report non-decodable errors correctly ([#1915](https://github.com/atuinsh/atuin/issues/1915))
- Use spawn_blocking for file access during async context ([#1936](https://github.com/atuinsh/atuin/issues/1936))


### Documentation

- *(bash-preexec)* Describe the limitation of missing commands ([#1937](https://github.com/atuinsh/atuin/issues/1937))
- Add security contact ([#1867](https://github.com/atuinsh/atuin/issues/1867))
- Add install instructions for cave/exherbo linux in README.md ([#1927](https://github.com/atuinsh/atuin/issues/1927))
- Add missing cli help text ([#1945](https://github.com/atuinsh/atuin/issues/1945))


### Features

- *(bash/blesh)* Use _ble_exec_time_ata for duration even in bash < 5 ([#1940](https://github.com/atuinsh/atuin/issues/1940))
- *(dotfiles)* Add alias import ([#1938](https://github.com/atuinsh/atuin/issues/1938))
- *(gui)* Add base structure ([#1935](https://github.com/atuinsh/atuin/issues/1935))
- *(install)* Update install.sh to support KDE Neon ([#1908](https://github.com/atuinsh/atuin/issues/1908))
- *(search)* Process [C-h] and [C-?] as representations of backspace ([#1857](https://github.com/atuinsh/atuin/issues/1857))
- *(search)* Allow specifying search query as an env var ([#1863](https://github.com/atuinsh/atuin/issues/1863))
- *(search)* Add better search scoring ([#1885](https://github.com/atuinsh/atuin/issues/1885))
- *(server)* Check PG version before running migrations ([#1868](https://github.com/atuinsh/atuin/issues/1868))
- Add atuin prefix binding ([#1875](https://github.com/atuinsh/atuin/issues/1875))
- Sync v2 default for new installs ([#1914](https://github.com/atuinsh/atuin/issues/1914))
- Add 'ctrl-a a' to jump to beginning of line ([#1917](https://github.com/atuinsh/atuin/issues/1917))
- Prevents stderr from going to the screen ([#1933](https://github.com/atuinsh/atuin/issues/1933))


### Miscellaneous Tasks

- *(ci)* Add codespell support (config, workflow) and make it fix some typos ([#1916](https://github.com/atuinsh/atuin/issues/1916))
- *(gui)* Cargo update ([#1943](https://github.com/atuinsh/atuin/issues/1943))
- Add issue form ([#1871](https://github.com/atuinsh/atuin/issues/1871))
- Require atuin doctor in issue form ([#1872](https://github.com/atuinsh/atuin/issues/1872))
- Add section to issue form ([#1873](https://github.com/atuinsh/atuin/issues/1873))


### Performance

- *(dotfiles)* Cache aliases and read straight from file ([#1918](https://github.com/atuinsh/atuin/issues/1918))


## 18.1.0

### Bug Fixes

- *(bash)* Rework #1509 to recover from the preexec failure ([#1729](https://github.com/atuinsh/atuin/issues/1729))
- *(build)* Make atuin compile on non-win/mac/linux platforms ([#1825](https://github.com/atuinsh/atuin/issues/1825))
- *(client)* No panic on empty inspector ([#1768](https://github.com/atuinsh/atuin/issues/1768))
- *(doctor)* Use a different method to detect env vars ([#1819](https://github.com/atuinsh/atuin/issues/1819))
- *(dotfiles)* Use latest client ([#1859](https://github.com/atuinsh/atuin/issues/1859))
- *(import/zsh-histdb)* Missing or wrong fields ([#1740](https://github.com/atuinsh/atuin/issues/1740))
- *(nix)* Set meta.mainProgram in the package ([#1823](https://github.com/atuinsh/atuin/issues/1823))
- *(nushell)* Readd up-arrow keybinding, now with menu handling ([#1770](https://github.com/atuinsh/atuin/issues/1770))
- *(regex)* Disable regex error logs ([#1806](https://github.com/atuinsh/atuin/issues/1806))
- *(stats)* Enable multiple command stats to be shown using unicode_segmentation ([#1739](https://github.com/atuinsh/atuin/issues/1739))
- *(store-init)* Re-sync after running auto store init ([#1834](https://github.com/atuinsh/atuin/issues/1834))
- *(sync)* Check store length after sync, not before ([#1805](https://github.com/atuinsh/atuin/issues/1805))
- *(sync)* Record size limiter ([#1827](https://github.com/atuinsh/atuin/issues/1827))
- *(tz)* Attempt to fix timezone reading ([#1810](https://github.com/atuinsh/atuin/issues/1810))
- *(ui)* Don't preserve for empty space ([#1712](https://github.com/atuinsh/atuin/issues/1712))
- *(xonsh)* Add xonsh to auto import, respect $HISTFILE in xonsh import, and fix issue with up-arrow keybinding in xonsh ([#1711](https://github.com/atuinsh/atuin/issues/1711))
- Fish init ([#1725](https://github.com/atuinsh/atuin/issues/1725))
- Typo ([#1741](https://github.com/atuinsh/atuin/issues/1741))
- Check session file exists for status command ([#1756](https://github.com/atuinsh/atuin/issues/1756))
- Ensure sync time is saved for sync v2 ([#1758](https://github.com/atuinsh/atuin/issues/1758))
- Missing characters in preview ([#1803](https://github.com/atuinsh/atuin/issues/1803))
- Doctor shell wording ([#1858](https://github.com/atuinsh/atuin/issues/1858))


### Documentation

- Minor formatting updates to the default config.toml ([#1689](https://github.com/atuinsh/atuin/issues/1689))
- Update docker compose ([#1818](https://github.com/atuinsh/atuin/issues/1818))
- Use db name env variable also in uri ([#1840](https://github.com/atuinsh/atuin/issues/1840))


### Features

- *(client)* Add config option keys.scroll_exits ([#1744](https://github.com/atuinsh/atuin/issues/1744))
- *(dotfiles)* Add enable setting to dotfiles, disable by default ([#1829](https://github.com/atuinsh/atuin/issues/1829))
- *(nix)* Add update action ([#1779](https://github.com/atuinsh/atuin/issues/1779))
- *(nu)* Return early if history is disabled ([#1807](https://github.com/atuinsh/atuin/issues/1807))
- *(nushell)* Add nushell completion generation ([#1791](https://github.com/atuinsh/atuin/issues/1791))
- *(search)* Process Ctrl+m for kitty keyboard protocol ([#1720](https://github.com/atuinsh/atuin/issues/1720))
- *(stats)* Normalize formatting of default config, suggest nix ([#1764](https://github.com/atuinsh/atuin/issues/1764))
- *(stats)* Add linux sysadmin commands to common_subcommands ([#1784](https://github.com/atuinsh/atuin/issues/1784))
- *(ui)* Add config setting for showing tabs ([#1755](https://github.com/atuinsh/atuin/issues/1755))
- Use ATUIN_TEST_SQLITE_STORE_TIMEOUT to specify test timeout of SQLite store ([#1703](https://github.com/atuinsh/atuin/issues/1703))
- Add 'a', 'A', 'h', and 'l' bindings to vim-normal mode ([#1697](https://github.com/atuinsh/atuin/issues/1697))
- Add xonsh history import ([#1678](https://github.com/atuinsh/atuin/issues/1678))
- Add 'ignored_commands' option to stats ([#1722](https://github.com/atuinsh/atuin/issues/1722))
- Support syncing aliases ([#1721](https://github.com/atuinsh/atuin/issues/1721))
- Change fulltext to do multi substring match ([#1660](https://github.com/atuinsh/atuin/issues/1660))
- Add history prune subcommand ([#1743](https://github.com/atuinsh/atuin/issues/1743))
- Add alias feedback and list command ([#1747](https://github.com/atuinsh/atuin/issues/1747))
- Add PHP package manager "composer" to list of default common subcommands ([#1757](https://github.com/atuinsh/atuin/issues/1757))
- Add '/', '?', and 'I' bindings to vim-normal mode ([#1760](https://github.com/atuinsh/atuin/issues/1760))
- Add `CTRL+[` binding as `<Esc>` alias ([#1787](https://github.com/atuinsh/atuin/issues/1787))
- Add atuin doctor ([#1796](https://github.com/atuinsh/atuin/issues/1796))
- Add checks for common setup issues ([#1799](https://github.com/atuinsh/atuin/issues/1799))
- Support regex with r/.../ syntax ([#1745](https://github.com/atuinsh/atuin/issues/1745))
- Guard against ancient versions of bash where this does not work. ([#1794](https://github.com/atuinsh/atuin/issues/1794))
- Add automatic history store init ([#1831](https://github.com/atuinsh/atuin/issues/1831))
- Adds info command to show env vars and config files ([#1841](https://github.com/atuinsh/atuin/issues/1841))


### Miscellaneous Tasks

- *(ci)* Add cross-compile job for illumos ([#1830](https://github.com/atuinsh/atuin/issues/1830))
- *(ci)* Setup nextest ([#1848](https://github.com/atuinsh/atuin/issues/1848))
- Do not show history table stats when using records ([#1835](https://github.com/atuinsh/atuin/issues/1835))


### Performance

- Optimize history init-store ([#1691](https://github.com/atuinsh/atuin/issues/1691))


### Refactor

- *(alias)* Clarify operation result for working with aliases ([#1748](https://github.com/atuinsh/atuin/issues/1748))
- *(nushell)* Update `commandline` syntax, closes #1733 ([#1735](https://github.com/atuinsh/atuin/issues/1735))
- Rename atuin-config to atuin-dotfiles ([#1817](https://github.com/atuinsh/atuin/issues/1817))


## 18.0.1

### Bug Fixes

- Reorder the exit of enhanced keyboard mode ([#1694](https://github.com/atuinsh/atuin/issues/1694))


## 18.0.0

### Bug Fixes

- *(bash)* Avoid unexpected `atuin history start` for keybindings ([#1509](https://github.com/atuinsh/atuin/issues/1509))
- *(bash)* Prevent input to be interpreted as options for blesh auto-complete ([#1511](https://github.com/atuinsh/atuin/issues/1511))
- *(bash)* Work around custom IFS ([#1514](https://github.com/atuinsh/atuin/issues/1514))
- *(bash)* Fix and improve the keybinding to `up` ([#1515](https://github.com/atuinsh/atuin/issues/1515))
- *(bash)* Work around bash < 4 and introduce initialization guards ([#1533](https://github.com/atuinsh/atuin/issues/1533))
- *(bash)* Strip control chars generated by `\[\]` in PS1 with bash-preexec ([#1620](https://github.com/atuinsh/atuin/issues/1620))
- *(bash/preexec)* Erase the prompt last line before Bash renders it
- *(bash/preexec)* Erase the previous prompt before overwriting
- *(bash/preexec)* Support termcap names for tput ([#1670](https://github.com/atuinsh/atuin/issues/1670))
- *(docs)* Update repo url in CONTRIBUTING.md ([#1594](https://github.com/atuinsh/atuin/issues/1594))
- *(fish)* Integration on older fishes ([#1563](https://github.com/atuinsh/atuin/issues/1563))
- *(perm)* Set umask 077 ([#1554](https://github.com/atuinsh/atuin/issues/1554))
- *(search)* Fix invisible tab title ([#1560](https://github.com/atuinsh/atuin/issues/1560))
- *(shell)* Fix incorrect timing of child shells ([#1510](https://github.com/atuinsh/atuin/issues/1510))
- *(sync)* Save sync time when it starts, not ends ([#1573](https://github.com/atuinsh/atuin/issues/1573))
- *(tests)* Add Settings::utc() for utc settings ([#1677](https://github.com/atuinsh/atuin/issues/1677))
- *(tui)* Dedupe was removing history ([#1610](https://github.com/atuinsh/atuin/issues/1610))
- *(windows)* Disables unix specific stuff for windows ([#1557](https://github.com/atuinsh/atuin/issues/1557))
- Prevent input to be interpreted as options for zsh autosuggestions ([#1506](https://github.com/atuinsh/atuin/issues/1506))
- Disable musl deb building ([#1525](https://github.com/atuinsh/atuin/issues/1525))
- Shorten text, use ctrl-o for inspector ([#1561](https://github.com/atuinsh/atuin/issues/1561))
- Print literal control characters to non terminals ([#1586](https://github.com/atuinsh/atuin/issues/1586))
- Escape control characters in command preview ([#1588](https://github.com/atuinsh/atuin/issues/1588))
- Use existing db querying for history list ([#1589](https://github.com/atuinsh/atuin/issues/1589))
- Add acquire timeout to sqlite database connection ([#1590](https://github.com/atuinsh/atuin/issues/1590))
- Only escape control characters when writing to terminal ([#1593](https://github.com/atuinsh/atuin/issues/1593))
- Check for format errors when printing history ([#1623](https://github.com/atuinsh/atuin/issues/1623))
- Skip padding time if it will overflow the allowed prefix length ([#1630](https://github.com/atuinsh/atuin/issues/1630))
- Never overwrite the key ([#1657](https://github.com/atuinsh/atuin/issues/1657))
- Set durability for sqlite to recommended settings ([#1667](https://github.com/atuinsh/atuin/issues/1667))
- Correct download list for incremental builds ([#1672](https://github.com/atuinsh/atuin/issues/1672))


### Documentation

- *(README)* Clarify prerequisites for Bash ([#1686](https://github.com/atuinsh/atuin/issues/1686))
- *(readme)* Add repology badge ([#1494](https://github.com/atuinsh/atuin/issues/1494))
- Add forum link to contributing ([#1498](https://github.com/atuinsh/atuin/issues/1498))
- Refer to image with multi-arch support ([#1513](https://github.com/atuinsh/atuin/issues/1513))
- Remove activity graph
- Fix `Destination file already exists` in Nushell ([#1530](https://github.com/atuinsh/atuin/issues/1530))
- Clarify enter/tab usage ([#1538](https://github.com/atuinsh/atuin/issues/1538))
- Improve style ([#1537](https://github.com/atuinsh/atuin/issues/1537))
- Remove old docusaurus ([#1581](https://github.com/atuinsh/atuin/issues/1581))
- Mention environment variables for custom paths ([#1614](https://github.com/atuinsh/atuin/issues/1614))
- Create pull_request_template.md ([#1632](https://github.com/atuinsh/atuin/issues/1632))
- Update CONTRIBUTING.md ([#1633](https://github.com/atuinsh/atuin/issues/1633))


### Features

- *(bash)* Support high-resolution timing even without ble.sh ([#1534](https://github.com/atuinsh/atuin/issues/1534))
- *(search)* Introduce keymap-dependent vim-mode ([#1570](https://github.com/atuinsh/atuin/issues/1570))
- *(search)* Make cursor style configurable ([#1595](https://github.com/atuinsh/atuin/issues/1595))
- *(shell)* Bind the Atuin search to "/" in vi-normal mode ([#1629](https://github.com/atuinsh/atuin/issues/1629))
  - **BREAKING**: bind the Atuin search to "/" in vi-normal mode ([#1629](https://github.com/atuinsh/atuin/issues/1629))
- *(ui)* Add redraw ([#1519](https://github.com/atuinsh/atuin/issues/1519))
- *(ui)* Vim mode ([#1553](https://github.com/atuinsh/atuin/issues/1553))
- *(ui)* When in vim-normal mode apply an alternative highlighting to the selected line ([#1574](https://github.com/atuinsh/atuin/issues/1574))
- *(zsh)* Update widget names ([#1631](https://github.com/atuinsh/atuin/issues/1631))
- Enable enhanced keyboard mode ([#1505](https://github.com/atuinsh/atuin/issues/1505))
- Rework record sync for improved reliability ([#1478](https://github.com/atuinsh/atuin/issues/1478))
- Include atuin login in secret patterns ([#1518](https://github.com/atuinsh/atuin/issues/1518))
- Make it clear what you are registering for ([#1523](https://github.com/atuinsh/atuin/issues/1523))
- Add extended help ([#1540](https://github.com/atuinsh/atuin/issues/1540))
- Add interactive command inspector ([#1296](https://github.com/atuinsh/atuin/issues/1296))
- Add better error handling for sync ([#1572](https://github.com/atuinsh/atuin/issues/1572))
- Add history rebuild ([#1575](https://github.com/atuinsh/atuin/issues/1575))
- Make deleting from the UI work with record store sync ([#1580](https://github.com/atuinsh/atuin/issues/1580))
- Add metrics counter for records downloaded ([#1584](https://github.com/atuinsh/atuin/issues/1584))
- Make store init idempotent ([#1609](https://github.com/atuinsh/atuin/issues/1609))
- Don't stop with invalid key ([#1612](https://github.com/atuinsh/atuin/issues/1612))
- Add registered and deleted metrics ([#1622](https://github.com/atuinsh/atuin/issues/1622))
- Make history list format configurable ([#1638](https://github.com/atuinsh/atuin/issues/1638))
- Add change-password command & support on server ([#1615](https://github.com/atuinsh/atuin/issues/1615))
- Automatically init history store when record sync is enabled ([#1634](https://github.com/atuinsh/atuin/issues/1634))
- Add store push ([#1649](https://github.com/atuinsh/atuin/issues/1649))
- Reencrypt/rekey local store ([#1662](https://github.com/atuinsh/atuin/issues/1662))
- Add prefers_reduced_motion flag ([#1645](https://github.com/atuinsh/atuin/issues/1645))
- Add verify command to local store
- Add store purge command
- Failure to decrypt history = failure to sync
- Add `store push --force`
- Add `store pull`
- Disable auto record store init ([#1671](https://github.com/atuinsh/atuin/issues/1671))
- Add progress bars to sync and store init ([#1684](https://github.com/atuinsh/atuin/issues/1684))


### Miscellaneous Tasks

- *(ci)* Use github m1 for release builds ([#1658](https://github.com/atuinsh/atuin/issues/1658))
- *(ci)* Re-enable test cache, add separate check step ([#1663](https://github.com/atuinsh/atuin/issues/1663))
- *(ci)* Run rust build/test/check on 3 platforms ([#1675](https://github.com/atuinsh/atuin/issues/1675))
- Remove the teapot response ([#1496](https://github.com/atuinsh/atuin/issues/1496))
- Schema cleanup ([#1522](https://github.com/atuinsh/atuin/issues/1522))
- Update funding ([#1543](https://github.com/atuinsh/atuin/issues/1543))
- Make clipboard dep optional as a feature ([#1558](https://github.com/atuinsh/atuin/issues/1558))
- Add feature to allow always disable check update ([#1628](https://github.com/atuinsh/atuin/issues/1628))
- Use resolver 2, update editions + cargo ([#1635](https://github.com/atuinsh/atuin/issues/1635))
- Disable nix tests ([#1646](https://github.com/atuinsh/atuin/issues/1646))
- Set ATUIN_ variables for development in devshell ([#1653](https://github.com/atuinsh/atuin/issues/1653))


### Refactor

- *(search)* Refactor vim mode ([#1559](https://github.com/atuinsh/atuin/issues/1559))
- *(search)* Refactor handling of key inputs ([#1606](https://github.com/atuinsh/atuin/issues/1606))
- *(shell)* Refactor and localize `HISTORY => __atuin_output` ([#1535](https://github.com/atuinsh/atuin/issues/1535))
- Use enum instead of magic numbers ([#1499](https://github.com/atuinsh/atuin/issues/1499))
- String -> HistoryId ([#1512](https://github.com/atuinsh/atuin/issues/1512))


### Styling

- *(bash)* Use consistent coding style ([#1528](https://github.com/atuinsh/atuin/issues/1528))


### Testing

- Add multi-user integration tests ([#1648](https://github.com/atuinsh/atuin/issues/1648))


### Stats

- Misc improvements ([#1613](https://github.com/atuinsh/atuin/issues/1613))


## 17.2.1

### Bug Fixes

- *(server)* Typo with default config ([#1493](https://github.com/atuinsh/atuin/issues/1493))


## 17.2.0

### Bug Fixes

- *(bash)* Fix loss of the last output line with enter_accept ([#1463](https://github.com/atuinsh/atuin/issues/1463))
- *(bash)* Improve the support for `enter_accept` with `ble.sh` ([#1465](https://github.com/atuinsh/atuin/issues/1465))
- *(bash)* Fix small issues of `enter_accept` for the plain Bash ([#1467](https://github.com/atuinsh/atuin/issues/1467))
- *(bash)* Fix error by the use of ${PS1@P} in bash < 4.4 ([#1488](https://github.com/atuinsh/atuin/issues/1488))
- *(bash,zsh)* Fix quirks on search cancel ([#1483](https://github.com/atuinsh/atuin/issues/1483))
- *(clippy)* Ignore struct_field_names ([#1466](https://github.com/atuinsh/atuin/issues/1466))
- *(docs)* Fix typo ([#1439](https://github.com/atuinsh/atuin/issues/1439))
- *(docs)* Discord link expired
- *(history)* Disallow deletion if the '--limit' flag is present ([#1436](https://github.com/atuinsh/atuin/issues/1436))
- *(import/zsh)* Zsh use a special format to escape some characters ([#1490](https://github.com/atuinsh/atuin/issues/1490))
- *(install)* Discord broken link
- *(shell)* Respect ZSH's $ZDOTDIR environment variable ([#1441](https://github.com/atuinsh/atuin/issues/1441))
- *(stats)* Don't require all fields under [stats] ([#1437](https://github.com/atuinsh/atuin/issues/1437))
- *(stats)* Time now_local not working
- *(zsh)* Zsh_autosuggest_strategy for no-unset environment ([#1486](https://github.com/atuinsh/atuin/issues/1486))


### Documentation

- *(readme)* Add actuated linkback
- *(readme)* Fix light/dark mode logo
- *(readme)* Use picture element for logo
- Add link to forum
- Align setup links in docs and readme ([#1446](https://github.com/atuinsh/atuin/issues/1446))
- Add Void Linux install instruction ([#1445](https://github.com/atuinsh/atuin/issues/1445))
- Add fish install script ([#1447](https://github.com/atuinsh/atuin/issues/1447))
- Correct link
- Add docs for zsh-autosuggestion integration ([#1480](https://github.com/atuinsh/atuin/issues/1480))
- Remove stray character from README
- Update logo ([#1481](https://github.com/atuinsh/atuin/issues/1481))


### Features

- *(bash)* Provide auto-complete source for ble.sh ([#1487](https://github.com/atuinsh/atuin/issues/1487))
- *(shell)* Support high-resolution duration if available ([#1484](https://github.com/atuinsh/atuin/issues/1484))
- Add semver checking to client requests ([#1456](https://github.com/atuinsh/atuin/issues/1456))
- Add TLS to atuin-server ([#1457](https://github.com/atuinsh/atuin/issues/1457))
- Integrate with zsh-autosuggestions ([#1479](https://github.com/atuinsh/atuin/issues/1479))


### Miscellaneous Tasks

- *(repo)* Remove issue config ([#1433](https://github.com/atuinsh/atuin/issues/1433))
- Remove issue template ([#1444](https://github.com/atuinsh/atuin/issues/1444))


### Refactor

- *(bash)* Factorize `__atuin_accept_line` ([#1476](https://github.com/atuinsh/atuin/issues/1476))
- *(bash)* Refactor and optimize `__atuin_accept_line` ([#1482](https://github.com/atuinsh/atuin/issues/1482))


## 17.1.0

### Bug Fixes

- *(fish)* Clean up the fish script options ([#1370](https://github.com/atuinsh/atuin/issues/1370))
- *(fish)* Use fish builtins for `enter_accept` ([#1373](https://github.com/atuinsh/atuin/issues/1373))
- *(fish)* Accept multiline commands ([#1418](https://github.com/atuinsh/atuin/issues/1418))
- *(nix)* Add Appkit to the package build ([#1358](https://github.com/atuinsh/atuin/issues/1358))
- *(zsh)* Bind in the most popular modes ([#1360](https://github.com/atuinsh/atuin/issues/1360))
- *(zsh)* Only trigger up-arrow on first line ([#1359](https://github.com/atuinsh/atuin/issues/1359))
- Initial list of history in workspace mode ([#1356](https://github.com/atuinsh/atuin/issues/1356))
- Make `atuin account delete` void session + key ([#1393](https://github.com/atuinsh/atuin/issues/1393))
- New clippy lints ([#1395](https://github.com/atuinsh/atuin/issues/1395))
- Reenable enter_accept for bash ([#1408](https://github.com/atuinsh/atuin/issues/1408))
- Respect ZSH's $ZDOTDIR environment variable ([#942](https://github.com/atuinsh/atuin/issues/942))


### Documentation

- Update sync.md ([#1409](https://github.com/atuinsh/atuin/issues/1409))
- Update Arch Linux package URL in advanced-install.md ([#1407](https://github.com/atuinsh/atuin/issues/1407))
- New stats config ([#1412](https://github.com/atuinsh/atuin/issues/1412))


### Features

- *(nix)* Add a nixpkgs overlay ([#1357](https://github.com/atuinsh/atuin/issues/1357))
- Add metrics server and http metrics ([#1394](https://github.com/atuinsh/atuin/issues/1394))
- Add some metrics related to Atuin as an app ([#1399](https://github.com/atuinsh/atuin/issues/1399))
- Allow configuring stats prefix ([#1411](https://github.com/atuinsh/atuin/issues/1411))
- Allow spaces in stats prefixes ([#1414](https://github.com/atuinsh/atuin/issues/1414))


### Miscellaneous Tasks

- *(readme)* Add contributor image to README ([#1430](https://github.com/atuinsh/atuin/issues/1430))
- Update to sqlx 0.7.3 ([#1416](https://github.com/atuinsh/atuin/issues/1416))
- `cargo update` ([#1419](https://github.com/atuinsh/atuin/issues/1419))
- Update rusty_paseto and rusty_paserk ([#1420](https://github.com/atuinsh/atuin/issues/1420))
- Run dependabot weekly, not daily ([#1423](https://github.com/atuinsh/atuin/issues/1423))
- Don't group deps ([#1424](https://github.com/atuinsh/atuin/issues/1424))
- Setup git cliff ([#1431](https://github.com/atuinsh/atuin/issues/1431))


## 17.0.1

### Bug Fixes

- *(bash)* Improve output of `enter_accept` ([#1342](https://github.com/atuinsh/atuin/issues/1342))
- *(enter_accept)* Clear old cmd snippet ([#1350](https://github.com/atuinsh/atuin/issues/1350))
- *(fish)* Improve output for `enter_accept` ([#1341](https://github.com/atuinsh/atuin/issues/1341))


## 17.0.0

### Bug Fixes

- *(1220)* Workspace Filtermode not handled in skim engine ([#1273](https://github.com/atuinsh/atuin/issues/1273))
- *(nu)* Disable the up-arrow keybinding for Nushell ([#1329](https://github.com/atuinsh/atuin/issues/1329))
- *(nushell)* Ignore stderr messages ([#1320](https://github.com/atuinsh/atuin/issues/1320))
- *(ubuntu/arm*)* Detect non amd64 ubuntu and handle ([#1131](https://github.com/atuinsh/atuin/issues/1131))


### Documentation

- Update `workspace` config key to `workspaces` ([#1174](https://github.com/atuinsh/atuin/issues/1174))
- Document the available format options of History list command ([#1234](https://github.com/atuinsh/atuin/issues/1234))


### Features

- *(installer)* Try installing via paru for the AUR ([#1262](https://github.com/atuinsh/atuin/issues/1262))
- *(keyup)* Configure SearchMode for KeyUp invocation #1216 ([#1224](https://github.com/atuinsh/atuin/issues/1224))
- Mouse selection support ([#1209](https://github.com/atuinsh/atuin/issues/1209))
- Copy to clipboard ([#1249](https://github.com/atuinsh/atuin/issues/1249))


### Refactor

- Duplications reduced in order to align implementations of reading history files ([#1247](https://github.com/atuinsh/atuin/issues/1247))


### Config.md

- Invert mode detailed options ([#1225](https://github.com/atuinsh/atuin/issues/1225))


## 16.0.0

### Bug Fixes

- *(docs)* List all presently documented commands ([#1140](https://github.com/atuinsh/atuin/issues/1140))
- *(docs)* Correct command overview paths ([#1145](https://github.com/atuinsh/atuin/issues/1145))
- *(server)* Teapot is a cup of coffee ([#1137](https://github.com/atuinsh/atuin/issues/1137))
- Adjust broken link to supported shells ([#1013](https://github.com/atuinsh/atuin/issues/1013))
- Fixes unix specific impl of shutdown_signal ([#1061](https://github.com/atuinsh/atuin/issues/1061))
- Nushell empty hooks ([#1138](https://github.com/atuinsh/atuin/issues/1138))


### Features

- Do not allow empty passwords durring account creation ([#1029](https://github.com/atuinsh/atuin/issues/1029))


### Skim

- Fix filtering aggregates ([#1114](https://github.com/atuinsh/atuin/issues/1114))


## 15.0.0

### Documentation

- Fix broken links in README.md ([#920](https://github.com/atuinsh/atuin/issues/920))
- Fix "From source" `cd` command ([#937](https://github.com/atuinsh/atuin/issues/937))


### Features

- Add delete account option (attempt 2) ([#980](https://github.com/atuinsh/atuin/issues/980))


### Miscellaneous Tasks

- Uuhhhhhh crypto lol ([#805](https://github.com/atuinsh/atuin/issues/805))
- Fix participle "be ran" -> "be run" ([#939](https://github.com/atuinsh/atuin/issues/939))


### Cwd_filter

- Much like history_filter, only it applies to cwd ([#904](https://github.com/atuinsh/atuin/issues/904))


## 14.0.0

### Bug Fixes

- *(client)* Always read session_path from settings ([#757](https://github.com/atuinsh/atuin/issues/757))
- *(installer)* Use case-insensitive comparison ([#776](https://github.com/atuinsh/atuin/issues/776))
- Many wins were broken :memo: ([#789](https://github.com/atuinsh/atuin/issues/789))
- Paste into terminal after switching modes ([#793](https://github.com/atuinsh/atuin/issues/793))
- Record negative exit codes ([#821](https://github.com/atuinsh/atuin/issues/821))
- Allow nix package to fetch dependencies from git ([#832](https://github.com/atuinsh/atuin/issues/832))


### Documentation

- *(README)* Fix activity graph link ([#753](https://github.com/atuinsh/atuin/issues/753))


### Features

- Add common default keybindings ([#719](https://github.com/atuinsh/atuin/issues/719))
- Add an inline view mode ([#648](https://github.com/atuinsh/atuin/issues/648))
- Add *Nushell* support ([#788](https://github.com/atuinsh/atuin/issues/788))
- Add github action to test the nix builds ([#833](https://github.com/atuinsh/atuin/issues/833))


### Miscellaneous Tasks

- Remove tui vendoring ([#804](https://github.com/atuinsh/atuin/issues/804))
- Use fork of skim ([#803](https://github.com/atuinsh/atuin/issues/803))


### Nix

- Add flake-compat ([#743](https://github.com/atuinsh/atuin/issues/743))


## 13.0.0

### Documentation

- *(README)* Add static activity graph example ([#680](https://github.com/atuinsh/atuin/issues/680))
- Remove human short flag from docs, duplicate of help -h ([#663](https://github.com/atuinsh/atuin/issues/663))
- Fix typo in zh-CN/README.md ([#666](https://github.com/atuinsh/atuin/issues/666))


### Features

- *(history)* Add new flag to allow custom output format ([#662](https://github.com/atuinsh/atuin/issues/662))


### Fish

- Fix `atuin init` for the fish shell ([#699](https://github.com/atuinsh/atuin/issues/699))


### Install.sh

- Fallback to using cargo ([#639](https://github.com/atuinsh/atuin/issues/639))


## 12.0.0

### Documentation

- Add more details about date parsing in the stats command ([#579](https://github.com/atuinsh/atuin/issues/579))


## 0.10.0

### Miscellaneous Tasks

- Allow specifiying the limited of returned entries ([#364](https://github.com/atuinsh/atuin/issues/364))


## 0.9.0

### README

- Add MacPorts installation instructions ([#302](https://github.com/atuinsh/atuin/issues/302))


## 0.8.1

### Bug Fixes

- Get install.sh working on UbuntuWSL ([#260](https://github.com/atuinsh/atuin/issues/260))


## 0.8.0

### Bug Fixes

- Resolve some issues with install.sh ([#188](https://github.com/atuinsh/atuin/issues/188))


### Features

- Login/register no longer blocking ([#216](https://github.com/atuinsh/atuin/issues/216))


## 0.7.2

### Bug Fixes

- Dockerfile with correct glibc ([#198](https://github.com/atuinsh/atuin/issues/198))


### Features

- Allow input of credentials from stdin ([#185](https://github.com/atuinsh/atuin/issues/185))


### Miscellaneous Tasks

- Some new linting ([#201](https://github.com/atuinsh/atuin/issues/201))
- Supply pre-build docker image ([#199](https://github.com/atuinsh/atuin/issues/199))
- Add more eyre contexts ([#200](https://github.com/atuinsh/atuin/issues/200))
- Improve build times ([#213](https://github.com/atuinsh/atuin/issues/213))


## 0.7.1

### Features

- Build individual crates ([#109](https://github.com/atuinsh/atuin/issues/109))


## 0.6.3

### Bug Fixes

- Help text


### Features

- Use directories project data dir


### Miscellaneous Tasks

- Use structopt wrapper instead of building clap by hand


<!-- generated by git-cliff -->
