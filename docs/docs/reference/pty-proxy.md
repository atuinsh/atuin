# pty-proxy

Atuin pty-proxy is an experimental lightweight PTY proxy, providing new features without needing to replace your existing terminal or shell. It currently supports bash, zsh, fish, and nu. See
[Supported platforms](../support.md) for support tiers.

!!! Note "Previously `atuin hex`"

    `atuin pty-proxy` is a replacement for the old `atuin hex` command. `atuin hex` still works for backward compatibility reasons, but will eventually be removed.

## TUI Rendering

The search TUI exposes a tradeoff: the UI is either in fullscreen alt-screen mode that takes over your terminal, or inline mode that clears your previous output. Neither is great.

With pty-proxy, the Atuin popup renders over the top of your previous output, but when it's closed, pty-proxy restores the output successfully.

!!! tip "Already using tmux?"

    tmux can solve the same problem without pty-proxy: set
    [`[tmux] enabled = true`](../configuration/config.md#tmux) and the search UI
    opens in a popup above your pane, leaving the pane untouched.

## Capturing command output

Because pty-proxy sits between your terminal and your shell, it can also record
what each command printed. It reads special escape sequences[^1] emitted by
Atuin's shell integration to tell where one command's output ends and the next
begins. It then hands each captured block to the [daemon](daemon.md), which
holds it on disk, keyed by the command's Atuin history ID.

[^1]: Atuin uses custom [OSC] escape sequences that begin with `OSC 18188735`.
18188735 is `atuin` interpreted as a base-36 number; it was chosen to minimize
conflicts with other programs and terminals.

[OSC]: https://en.wikipedia.org/wiki/ANSI_escape_code#Operating_System_Command_sequences

That capture is what lets AI tools see what actually happened, rather than
guessing from the command alone:

- Agents such as Claude Code and Cursor can answer "why did that fail?" by
  reading the real error through Atuin's [MCP server](../ai/mcp.md)

Output capture needs **both** pty-proxy and the daemon running. Nothing is
captured by default. See [Capturing Command Output](../guide/output-capture.md)
for setup, retention limits, and privacy.

## Initialization

The simplest way to enable pty-proxy is via your Atuin config (`~/.atuin/config.toml`) — no extra shell config needed:

```toml
[pty_proxy]
enabled = true
```

With this set, your existing `atuin init` line starts the proxy automatically.

!!! tip "Startup performance"

    When enabled this way, the proxy starts wherever your `atuin init` line
    sits, and everything sourced *before* that line runs a second time inside
    the proxy. This is harmless, but for the fastest startup keep your
    `atuin init` line as high in your shell config as possible.

!!! note "Linux virtual consoles"

    A PTY proxy will not be automatically spawned directly inside a Linux
    virtual console (`/dev/tty1`, `/dev/tty2`, etc.) because this would
    interfere with programs that need direct console access, like `chvt`,
    `setfont`, and `startx`. However, you can still run `atuin pty-proxy` to
    start a proxy manually.

Alternatively, you can initialize pty-proxy explicitly in your shell config. Place the init line shown below as high in the document as possible, _before_ your normal `atuin init` call. Both methods can coexist safely — the proxy only starts once.

=== "zsh"

    ```shell
    eval "$(atuin pty-proxy init zsh)"
    ```

=== "bash"

    ```shell
    eval "$(atuin pty-proxy init bash)"
    ```

=== "fish"

    Add

    ```shell
    atuin pty-proxy init fish | source
    ```

    to your `is-interactive` block in your `~/.config/fish/config.fish` file

=== "Nushell"

    Run in *Nushell*:

    ```shell
    mkdir ~/.atuin/
    atuin pty-proxy init nu | save -f ~/.atuin/pty-proxy-init.nu
    ```

    Add to `config.nu`, **before** the regular `atuin init`:

    ```shell
    source ~/.atuin/pty-proxy-init.nu
    ```
    Nushell's `source` command requires a static file path, so you must
    pre-generate the file.

---

If the `atuin` binary isn't in your `PATH` by default, you should initialize pty-proxy as soon as it's set. For example, for a bash user with Atuin installed in `~/.atuin/bin/atuin`, a config file might look like this:

```bash
export PATH=$HOME/.atuin/bin:$PATH
eval "$(atuin pty-proxy init bash)"

# ... other shell configuration ...

eval "$(atuin init bash)"
```

## Terminal shell integration

Some terminals load their shell integration by changing how they start your
shell: Ghostty and kitty point zsh at a `ZDOTDIR` of their own, and start bash
with `--posix` and an `ENV` script. The shell that the proxy starts in place of
yours misses those, so features such as opening new tabs in the current
directory stop working. To have the proxy start your shell with the arguments
and environment your terminal first gave it, set:

```toml
[pty_proxy]
enabled = true
relaunch = "original"
```

This works for bash, zsh and fish. Your shell config then runs inside the proxy
just as it would without one, so what it adds to `PATH` before the
`atuin init` line is added once rather than twice.

The proxy starts your shell the default way instead, and prints why, when it
can't read how your shell was started, or when your shell was started with a
startup file or directory that no longer exists.

!!! note "macOS"

    macOS doesn't let other programs read the environment of its own shells,
    `/bin/zsh` and `/bin/bash`, so with those, `relaunch = "original"` has no
    effect. Shells installed another way, such as with Homebrew, work.
