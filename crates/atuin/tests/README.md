# End-to-end tests

Tests run the Cargo-built binary in temporary homes with private daemon sockets.

```sh
ATUIN_E2E_REQUIRE_SHELLS=1 cargo nextest run -p atuin --test 'e2e_*'
```

Install Bash, Zsh, Fish, ble.sh, and tmux first. Missing dependencies fail with
`ATUIN_E2E_REQUIRE_SHELLS=1`; otherwise their cases skip. CI runs on Linux and
macOS, with Homebrew Bash on macOS.

- `e2e_fresh_install`: CLI startup, keys, shell init, doctor, and a read-only home.
- `e2e_pty`: shell hooks, search, selection, quoting, resize, and filters.
- `e2e_daemon`: startup, concurrent writers, persistence, and restart.
- `e2e_sync`: `atuin sync` with a running daemon, between two machines on an
  in-process sync server: what it downloads is in the daemon's search at once.
- `e2e_login_token`: `ATUIN_API_TOKEN` for `atuin login`.
- `e2e_reset_store`: `atuin login --reset-store` on an in-process sync server: a
  machine whose key can't read the synced data deletes that data and starts the
  account over with its own key.
- `e2e_scripts`: `atuin scripts new` with a name that is already in use.
- `e2e_workspace`: history and search filters for Jujutsu workspaces and Git worktrees.
- `e2e_ai_sessions`: AI agent sessions captured from each agent's transcripts,
  synced between two machines through an in-process sync server, and resumed:
  restored, caught up, forked, switched, or continued in another agent.
- `e2e_ai_resume_picker`: `atuin threads resume`'s picker and chooser on a PTY, and
  through each shell's widget.
- `e2e_clipboard`: on Linux, the server that keeps copied text on the clipboard after
  `atuin` exits. It needs Xvfb and xclip. Without them, its cases skip, unless
  `ATUIN_E2E_REQUIRE_SHELLS=1` is set.

The AI session tests write transcripts the way Claude Code, Codex, opencode and
Pi do (`common/agents.rs`), and put stand-ins for those agents in `PATH` that
print how they were run. Set `ATUIN_E2E_LOG` (an `ATUIN_LOG` filter) to have
their daemons log more for a failure to show.

The live Jujutsu workspace cases need `jj` 0.46.0 or later and Git 2.42.0 or later.
They check colocation defaults, flags, configuration, and changes after creation.
Run them with the filesystem-based cases:

```sh
cargo nextest run -p atuin --test e2e_workspace --run-ignored all
```

Atuin itself detects workspace roots from the filesystem. It doesn't run `jj`.

## Add a shell setup

Copy a file in [shells/](shells/). `rstest` runs every PTY test against each
`shells/*.toml` file.

- `shell`: executable in PATH; override with `ATUIN_E2E_<SHELL>`.
- `args`: optional shell arguments.
- `rc`: path relative to the temporary home.
- `script`: `rc` contents. Set the prompt to `E2E_PROMPT> ` with no right prompt.
- `multiline_accept`: key to execute multiline input. Default: `"\r"`; ble.sh: `"\n"`.
- `required_files`: environment variables and default file paths. Caller values
  override defaults; `$HOME` expands to the caller's home. Resolved paths are
  passed to the shell. See [bash-blesh.toml](shells/bash-blesh.toml).
