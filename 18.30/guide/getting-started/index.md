# Get started with shell history

Atuin replaces your shell's history search. Press `Ctrl`+`R` to find a command by typing any part of it.

## 1. Install

On macOS or Linux, run:

```
curl --proto '=https' --tlsv1.2 -LsSf https://setup.atuin.sh | sh
```

The installer runs `atuin setup`. Enable shell integration and import your existing history when prompted. You can skip sync and Threads.

If you [installed Atuin another way](https://docs.atuin.sh/latest/guide/installation/index.md), run `atuin setup` yourself.

For Nushell, xonsh or a zsh plugin manager, follow the [shell plugin instructions](https://docs.atuin.sh/latest/guide/installation/#installing-the-shell-plugin).

Restart your shell. If you skipped the import, run a command first. Press `Ctrl`+`R` and type part of a command you've run before. Press `Tab` to put it on the command line for editing. By default, `Enter` runs it immediately.

## 2. Import your existing history

If you skipped the import during setup, you can still import commands from your shell's history file. Atuin leaves the file untouched.

```
atuin import auto
```

See [Import existing history](https://docs.atuin.sh/latest/guide/import/index.md) for importing from a specific shell or a non-default file.

## 3. Set up sync (optional)

Sync backs your history up and shares it between machines, end-to-end encrypted. You can use our server or [host your own](https://docs.atuin.sh/latest/self-hosting/server-setup/index.md).

If you skipped sync during setup, you can sign in to Atuin Cloud later:

```
atuin setup --sync cloud
```

Atuin encrypts your history with a key that it keeps on this machine. Run `atuin key` to show the key. **Save the key somewhere safe** — you'll need it to sign in on any other machine, and it can't be recovered. See [Setting up sync](https://docs.atuin.sh/latest/guide/sync/index.md) for the details, including signing in elsewhere.

## 4. Make it yours

- [Basic usage](https://docs.atuin.sh/latest/guide/basic-usage/index.md) — what Atuin records and how to search it
- [Filter and search modes](https://docs.atuin.sh/latest/guide/advanced-usage/index.md) — narrow searches to this directory, this machine, or this session
- [Key bindings](https://docs.atuin.sh/latest/configuration/key-binding/index.md) — including how to [disable the up arrow binding](https://docs.atuin.sh/latest/configuration/key-binding/#disable-up-arrow) with `atuin setup --only --no-up-arrow` if it isn't for you
- [Config](https://docs.atuin.sh/latest/configuration/config/index.md) — every setting, including an [inline window](https://docs.atuin.sh/latest/configuration/config/#inline_height) instead of full screen

## Getting help

Open a topic on the [forum](https://forum.atuin.sh), join our [Discord](https://discord.gg/Fq8bJSKPHh), or file an [issue](https://github.com/atuinsh/atuin/issues). Running [`atuin doctor`](https://docs.atuin.sh/latest/reference/doctor/index.md) collects the information we'll ask for.
