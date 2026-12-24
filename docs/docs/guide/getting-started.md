# Get started with shell history

Atuin replaces your shell's history search. Press ++ctrl+r++ to find a command
by typing any part of it.

## 1. Install

On macOS or Linux, run:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://setup.atuin.sh | sh
```

The installer runs `atuin setup`. Enable shell integration and import your
existing history when prompted. You can skip sync and Threads.

If you [installed Atuin another way](installation.md), run `atuin setup` yourself.

For Nushell, xonsh or a zsh plugin manager, follow the
[shell plugin instructions](installation.md#installing-the-shell-plugin).

Restart your shell. If you skipped the import, run a command first. Press
++ctrl+r++ and type part of a command you've run before. Press ++tab++ to
put it on the command line for editing. By default, ++enter++ runs it immediately.

## 2. Import your existing history

If you skipped the import during setup, you can still import commands from
your shell's history file. Atuin leaves the file untouched.

```shell
atuin import auto
```

See [Import existing history](import.md) for importing from a specific shell or a
non-default file.

## 3. Set up sync (optional)

Sync backs your history up and shares it between machines, end-to-end encrypted.
You can use our server or [host your own](../self-hosting/server-setup.md).

If you skipped sync during setup, you can sign in to Atuin Cloud later:

```shell
atuin setup --sync cloud
```

Atuin encrypts your history with a key that it keeps on this machine. Run
`atuin key` to show the key. **Save the key somewhere safe** — you'll need it to
sign in on any other machine, and it can't be recovered. See
[Setting up sync](sync.md) for the details, including signing in elsewhere.

## 4. Make it yours

- [Basic usage](basic-usage.md) — what Atuin records and how to search it
- [Filter and search modes](advanced-usage.md) — narrow searches to this
  directory, this machine, or this session
- [Key bindings](../configuration/key-binding.md) — including how to
  [disable the up arrow binding](../configuration/key-binding.md#disable-up-arrow)
  with `atuin setup --only --no-up-arrow` if it isn't for you
- [Config](../configuration/config.md) — every setting, including an
  [inline window](../configuration/config.md#inline_height) instead of full screen

## Getting help

Open a topic on the [forum](https://forum.atuin.sh), join our
[Discord](https://discord.gg/Fq8bJSKPHh), or file an
[issue](https://github.com/atuinsh/atuin/issues). Running
[`atuin doctor`](../reference/doctor.md) collects the information we'll ask for.
