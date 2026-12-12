# Key Binding

Note

The snippets on this page must go in your shell's startup file (`~/.bashrc`, `~/.zshrc`, `~/.config/fish/config.fish`, etc.) — the same file where you run `atuin init`. Custom bindings that set `ATUIN_NOBIND` and bind keys afterwards only take effect if they run at shell startup. Running them once in an interactive session, or placing them in a file your shell does not source, has no lasting effect.

`atuin setup` adds the `atuin init` line to the startup file of zsh, bash, fish and PowerShell. If your startup file already has that line, use it in place of the snippet's own `atuin init` line. Set `ATUIN_NOBIND` before that line, and put your bindings after it.

## Custom up arrow filter mode

It can be useful to use a different filter or search mode on the up arrow. For example, you could use ctrl-r for searching globally, but the up arrow for searching history from the current directory only.

Set your config like this:

```
filter_mode_shell_up_key_binding = "directory" # or global, host, directory, etc
```

## Disable up arrow

Our default up-arrow binding can be a bit contentious. Some people love it, some people hate it. Many people who found it a bit jarring at first have since come to love it, so give it a try!

It becomes much more powerful if you consider binding a different filter mode to the up arrow. For example, on "up" Atuin can default to searching all history for the current directory only, while Ctrl-r searches history globally. See the [config](https://docs.atuin.sh/latest/configuration/config/#filter_mode_shell_up_key_binding) for more.

Otherwise, if you don't like it, you can disable it. `atuin setup` turns off the up-arrow or `Ctrl`+`R` binding individually:

```
# Bind ctrl-r but not up arrow
atuin setup --only --no-up-arrow

# Bind up-arrow but not ctrl-r
atuin setup --only --no-ctrl-r
```

Setup writes `bind_up_arrow = false` or `bind_ctrl_r = false` to your [config](https://docs.atuin.sh/latest/configuration/config/#bind_ctrl_r-and-bind_up_arrow), and new shells pick it up. `--up-arrow` and `--ctrl-r` bind the keys again.

You can also manually set `bind_up_arrow = false` or `bind_ctrl_r = false` in your config.

If you don't want either key to be bound, run `atuin setup --only --no-ctrl-r --no-up-arrow`. You can also set the environment variable `ATUIN_NOBIND` to completely disable all keybindings:

```
## Do not bind any keys
export ATUIN_NOBIND="true"
eval "$(atuin init zsh)"
```

You can then choose to bind Atuin if needed, do this after the call to init.

Deprecated `init` flags

In older versions of Atuin, keybindings were configured via flags passed to `atuin init`, like `--disable-ctrl-r`, `--disable-up-arrow`, and `--bind-ai-resume`. These flags are still respected, but are deprecated in favor of [`bind_ctrl_r`](https://docs.atuin.sh/latest/configuration/config/#bind_ctrl_r-and-bind_up_arrow), [`bind_up_arrow`](https://docs.atuin.sh/latest/configuration/config/#bind_ctrl_r-and-bind_up_arrow), and [`bind_ai_resume`](https://docs.atuin.sh/latest/configuration/config/#bind_ai_resume) in `config.toml`. `atuin setup` will migrate these flags to their corresponding config options when it runs.

## Thread resume key

By default, when [`threads.enabled`](https://docs.atuin.sh/latest/ai/threads/index.md) is true, `atuin init` binds `Ctrl`+`T` to Atuin's [thread picker](https://docs.atuin.sh/latest/ai/threads/#resuming), the same one opened by `atuin resume`. The key is bound in Bash, Zsh, and fish, in the `emacs`, `vi-insert`, and `vi-command` keymaps. Note that it may shadow your shell's built-in `transpose-chars` action.

You can disable this binding by running `atuin setup --only --no-ai-resume` or by setting `bind_ai_resume = false` in your [config](https://docs.atuin.sh/latest/configuration/config/#bind_ai_resume).

To bind a key of your choice instead, set `bind_ai_resume = false` and add the key after the `atuin init` line:

```
eval "$(atuin init zsh)"
bindkey -M emacs '^x^r' atuin-ai-resume
bindkey -M viins '^x^r' atuin-ai-resume-viins
bindkey -M vicmd '^x^r' atuin-ai-resume-vicmd
```

```
eval "$(atuin init bash)"
atuin-bind -m emacs      '\C-x\C-r' atuin-ai-resume-emacs
atuin-bind -m vi-insert  '\C-x\C-r' atuin-ai-resume-viins
atuin-bind -m vi-command '\C-x\C-r' atuin-ai-resume-vicmd
```

`atuin-bind` is the helper that `atuin init bash` defines; see [Bash](#bash). It also works under ble.sh.

```
atuin init fish | source
bind ctrl-x,ctrl-r _atuin_ai_resume
bind -M insert ctrl-x,ctrl-r _atuin_ai_resume
```

(Fish 3.x spells the key `\cx\cr`.)

## Enter key behavior

By default, the `enter` key will directly execute the selected command instead of letting you edit it like the `tab` key. If you want to change this behavior, set `enter_accept = false` in your config. For more details: [`enter_accept`](https://docs.atuin.sh/latest/configuration/config/#enter_accept).

## Ctrl-n key shortcuts

macOS doesn't have an `Alt` key, although terminal emulators can often be configured to map the `Option` key to be used as `Alt`. *However*, remapping `Option` this way may prevent typing some characters, such as using `Option`+`3` to type `#` on the British English layout. For such a scenario, set the `ctrl_n_shortcuts` option to `true` in your config file to replace `Alt`+`0` to `Alt`+`9` shortcuts with `Ctrl`+`0` to `Ctrl`+`9` instead:

```
# Use Ctrl-0 .. Ctrl-9 instead of Alt-0 .. Alt-9 UI shortcuts
ctrl_n_shortcuts = true
```

Ghostty on Linux maps `Alt`+`1` .. `Alt`+`9` for switching between tabs by number. To disable this behavior either add the following to `~/.config/ghostty/config`:

```
keybind=alt+one=unbind
keybind=alt+two=unbind
keybind=alt+three=unbind
keybind=alt+four=unbind
keybind=alt+five=unbind
keybind=alt+six=unbind
keybind=alt+seven=unbind
keybind=alt+eight=unbind
keybind=alt+nine=unbind
```

(this will disable tab switching by `Alt`+`N`) or use the `ctrl_n_shortcuts` as outlined above.

## zsh

If you'd like to customize your bindings further, it's possible to do so with custom shell config:

Atuin defines the ZLE widgets `atuin-search` and `atuin-up-search`. The latter can be used for the keybindings to the `Up` key and similar keys.

Note: instead use the widget names `_atuin_search_widget` and `_atuin_up_search_widget`, respectively, in `atuin < 18.0`

```
export ATUIN_NOBIND="true"
eval "$(atuin init zsh)"

bindkey '^r' atuin-search

# bind to the up key, which depends on terminal mode
bindkey '^[[A' atuin-up-search
bindkey '^[OA' atuin-up-search
```

For the keybindings in vi mode, `atuin-search-viins`, `atuin-search-vicmd`, `atuin-up-search-viins`, and `atuin-up-search-vicmd` (`atuin >= 18.0`) can be used in combination with the config [`keymap_mode`](https://docs.atuin.sh/latest/configuration/config/#keymap_mode) (`atuin >= 18.0`) to start the Atuin search in respective keymap modes.

## bash

Atuin (`>= 18.10.0`) provides a shell function `atuin-bind` to set up keybindings:

```
atuin-bind [-m KEYMAP] KEYSEQ COMMAND
```

`KEYMAP` is one of `emacs`, `vi-insert`, and `vi-command` and specifies the target keymap where the keybinding is defined. `KEYSEQ` specifies a key sequence in the format used in `bind '"KEYSEQ": ...'`. `COMMAND` specifies a shell command to run with the keybindings. You can use the following special commands and any arbitrary shell command:

| Command                 | Description                                                                |
| ----------------------- | -------------------------------------------------------------------------- |
| `atuin-search`          | Standard search                                                            |
| `atuin-search-emacs`    | Standard search with the `emacs` keymap mode                               |
| `atuin-search-viins`    | Standard search with the `vim-insert` keymap mode                          |
| `atuin-search-vicmd`    | Standard search with the `vim-normal` keymap mode                          |
| `atuin-up-search`       | Search command for `up` or similar keys                                    |
| `atuin-up-search-emacs` | Search command for `up` or similar keys, with the `emacs` keymap mode      |
| `atuin-up-search-viins` | Search command for `up` or similar keys, with the `vim-insert` keymap mode |
| `atuin-up-search-vicmd` | Search command for `up` or similar keys, with the `vim-normal` keymap mode |
| (other strings)         | The strings are executed as shell commands                                 |

The keymap mode controls the initial keymap in the Atuin search and is determined in combination with the config [`keymap_mode`](https://docs.atuin.sh/latest/configuration/config/#keymap_mode) (`atuin >= 18.0`).

```
export ATUIN_NOBIND="true"
eval "$(atuin init bash)"

# bind to ctrl-r, add any other bindings you want here too
atuin-bind '\C-r' atuin-search
# example of CTRL-upkey
# atuin-bind '\e[1;5A' atuin-search

# bind to the up key, which depends on terminal mode
atuin-bind '\e[A' atuin-up-search
atuin-bind '\eOA' atuin-up-search
```

With older versions of Atuin, the user needs to bind a bindable shell function "`__atuin_history`" directly using Bash's `bind`. The flag `--shell-up-key-binding` can be optionally specified to the first argument for keybindings to the `up` key or similar keys. For the keybindings in the `vi` editing mode, the options `--keymap-mode=vim-insert` and the keymap mode `--keymap-mode=vim-normal` (`atuin >= 18.0`) can be additionally specified to the shell function `__atuin_history`.

Inside `COMMAND`, `__atuin_accept_line "string"` can be used to execute the string as a command. Similarly, `__atuin_insert_line "string"` can be used to insert the string into the buffer of the line editor. They're designed to work also in Bash 3.2, where `READLINE_LINE` isn't supported.

## fish

Edit key bindings in FISH shell by adding the following to ~/.config/fish/config.fish

```
set -gx ATUIN_NOBIND "true"
atuin init fish | source

# bind to ctrl-r in normal and insert mode, add any other bindings you want here too
bind \cr _atuin_search
bind -M insert \cr _atuin_search
```

For the `Up` keybinding, `_atuin_bind_up` can be used instead of `_atuin_search`.

Adding the useful alternative key binding of `Ctrl`+`Up` is tricky and determined by the terminal's adherence to terminfo(5).

Conveniently, fish provides a command to capture keystrokes and tell you the exact command to add for your specific terminal. In your terminal, run `fish_key_reader` then press the desired keystrokes.

For example, in Gnome Terminal the output to `Ctrl`+`Up` is `bind \e\[1\;5A 'do something'`

Adding this to the above sample, `bind \e\[1\;5A _atuin_search` will provide the additional search keybinding.

## nu

```
$env.ATUIN_NOBIND = true
atuin init nu | save -f ~/.atuin/init.nu  # make sure you created the directory beforehand with `mkdir ~/.atuin`
source ~/.atuin/init.nu

#bind to ctrl-r in emacs, vi_normal and vi_insert modes, add any other bindings you want here too
$env.config = (
    $env.config | upsert keybindings (
        $env.config.keybindings
        | append {
            name: atuin
            modifier: control
            keycode: char_r
            mode: [emacs, vi_normal, vi_insert]
            event: { send: executehostcommand cmd: (_atuin_search_cmd) }
        }
    )
)
```

## Atuin UI shortcuts

| Shortcut                             | Action                                                                                                                |
| ------------------------------------ | --------------------------------------------------------------------------------------------------------------------- |
| Enter                                | Execute selected item                                                                                                 |
| Tab                                  | Select item and edit                                                                                                  |
| Ctrl + r                             | Cycle through filter modes                                                                                            |
| Ctrl + s                             | Cycle through search modes                                                                                            |
| Alt + 1 to Alt + 9                   | Select item by the number located near it                                                                             |
| Ctrl + c / Ctrl + d / Ctrl + g / Esc | Return original                                                                                                       |
| Ctrl + y                             | Copy selected item to clipboard                                                                                       |
| Ctrl + ← / Alt + b                   | Move the cursor to the previous word                                                                                  |
| Ctrl + → / Alt + f                   | Move the cursor to the next word                                                                                      |
| Ctrl + b / ←                         | Move the cursor to the left                                                                                           |
| Ctrl + f / →                         | Move the cursor to the right                                                                                          |
| Ctrl + a / Home                      | Move the cursor to the start of the line                                                                              |
| Ctrl + e / End                       | Move the cursor to the end of the line                                                                                |
| Ctrl + Backspace / Alt + Backspace   | Remove the previous word / remove the word just before the cursor                                                     |
| Ctrl + Delete / Alt + d              | Remove the next word or the word just after the cursor                                                                |
| Ctrl + w                             | Remove the word before the cursor even if it spans across the word boundaries                                         |
| Ctrl + u                             | Clear the current line                                                                                                |
| Ctrl + n / Ctrl + j / ↓              | Select the next item on the list                                                                                      |
| Ctrl + p / Ctrl + k / ↑              | Select the previous item on the list                                                                                  |
| Ctrl + o                             | Open the [inspector](#inspector)                                                                                      |
| Page Down                            | Scroll search results one page down                                                                                   |
| Page Up                              | Scroll search results one page up                                                                                     |
| ↓ (on the first entry)               | Return original or return query depending on [settings](https://docs.atuin.sh/latest/configuration/config/#exit_mode) |
| Ctrl + a, d                          | Delete the selected history entry                                                                                     |
| Ctrl + a, D                          | Delete **all** history entries matching the selected command                                                          |
| Ctrl + a, a                          | Move cursor to the start of the line                                                                                  |
| Ctrl + a, c                          | Switch to the context of the currently selected command / return to default                                           |
| Ctrl + a, g                          | Change to the directory the selected command ran in                                                                   |
| Ctrl + a, G                          | Put a `cd` to the selected command's directory on the command line                                                    |

### Prefix mode

The shortcuts above that start with `Ctrl`+`A` use **prefix mode** — a two-step key combination. Pressing the prefix key (`Ctrl`+`A` by default) enters prefix mode, then the next key you press triggers the action. Prefix mode exits automatically after the action runs.

This is useful for less-frequent actions that don't need a dedicated shortcut. The prefix key can be changed with the [`prefix`](https://docs.atuin.sh/latest/configuration/config/#prefix) setting, and the bindings themselves can be customized with [`[keymap.prefix]`](https://docs.atuin.sh/latest/configuration/advanced-key-binding/#custom-prefix-bindings).

### Vim mode

If vim is enabled in the config (see [`keymap_mode`](https://docs.atuin.sh/latest/configuration/config/#keymap_mode)), the following keybindings are enabled:

| Shortcut | Mode   | Action                                          |
| -------- | ------ | ----------------------------------------------- |
| k        | Normal | Selects the previous item on the list           |
| j        | Normal | Selects the next item on the list               |
| h        | Normal | Move cursor left                                |
| l        | Normal | Move cursor right                               |
| 0        | Normal | Move cursor to start of line                    |
| $        | Normal | Move cursor to end of line                      |
| w        | Normal | Move cursor to next word                        |
| b        | Normal | Move cursor to previous word                    |
| e        | Normal | Move cursor to end of current/next word         |
| x        | Normal | Delete character under cursor                   |
| dd       | Normal | Clear the entire line                           |
| D        | Normal | Delete to end of line                           |
| C        | Normal | Delete to end of line and enter insert          |
| i        | Normal | Enters insert mode                              |
| I        | Normal | Move to start of line and enter insert          |
| a        | Normal | Move right and enter insert mode                |
| A        | Normal | Move to end of line and enter insert            |
| Ctrl+u   | Normal | Half-page up (toward visual top)                |
| Ctrl+d   | Normal | Half-page down (toward visual bottom)           |
| Ctrl+b   | Normal | Full-page up (toward visual top)                |
| Ctrl+f   | Normal | Full-page down (toward visual bottom)           |
| G        | Normal | Jump to visual bottom of history                |
| `gg`     | Normal | Jump to visual top of history                   |
| H        | Normal | Jump to top of visible screen                   |
| M        | Normal | Jump to middle of visible screen                |
| L        | Normal | Jump to bottom of visible screen                |
| ? or /   | Normal | Clear input and enter insert mode               |
| 1-9      | Normal | Select item by number                           |
| Enter    | Normal | Execute selected item (respects `enter_accept`) |
| Esc      | Insert | Enters normal mode                              |

### Inspector

Open with **Ctrl + o**. **Runs** lists executions of the selected command; **Session** lists commands in that run's session. Both are newest first. **Stats** shows aggregate statistics.

Captured output requires the local daemon and preserves colours and formatting. By default, **Enter** opens output instead of executing the command, regardless of `enter_accept`. **Esc** returns to the same selection.

| Default shortcut     | Action                                                       |
| -------------------- | ------------------------------------------------------------ |
| r / s / t            | Switch to Runs / Session / Stats                             |
| Enter / o            | Open captured output                                         |
| ↑ / ↓ or mouse wheel | Select a row or scroll output                                |
| j / k                | Navigate in vim mode                                         |
| Page Up / Page Down  | Scroll output a page (one row in lists)                      |
| Home / End           | Jump to the start / end of output                            |
| Esc                  | Back to the inspector or search                              |
| Ctrl + o             | Back to search                                               |
| Ctrl + d             | Delete the selected run                                      |
| Tab                  | Edit the selected command in the shell, without executing it |
| Ctrl + c             | Close Atuin                                                  |
