# account

## `atuin account`

Manage your sync account. This page is the command reference. For a walkthrough of registering and logging in, see [Setting up Sync](https://docs.atuin.sh/latest/guide/sync/index.md).

To sign this machine in to Atuin Cloud, run `atuin setup --sync cloud`. Setup opens your browser to sign in, and asks for your encryption key only when your account has data that this machine's key can't read. Use the commands on this page to sign in to a server of your own, and for unattended logins.

`atuin register`, `atuin login`, and `atuin logout` are shorthand for the corresponding `atuin account` subcommands.

## Subcommands

### `atuin account register`

Create an account on the configured sync server.

```
atuin account register -u <USERNAME> -e <EMAIL> -p <PASSWORD>
```

| Flag              | Description                                                                                                           |
| ----------------- | --------------------------------------------------------------------------------------------------------------------- |
| `--username`/`-u` | Your desired username. Must be unique, alphanumerics and hyphens only                                                 |
| `--email`/`-e`    | Used only for important notifications, such as security issues                                                        |
| `--password`/`-p` | Omit this and Atuin asks for it twice instead, keeping it out of your shell history. Pass `-` to read it from `stdin` |

Registering logs you in and generates your encryption key. Save the key — see [`atuin key`](https://docs.atuin.sh/latest/reference/sync/#key).

### `atuin account login`

Log in on another machine.

```
atuin account login -u <USERNAME>
```

| Flag               | Description                                                                                                                                          |
| ------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--username`/`-u`  | Your username                                                                                                                                        |
| `--password`/`-p`  | Omit and Atuin asks for it. Pass `-` to read it from `stdin`                                                                                         |
| `--key`/`-k`       | Your encryption key. Omit and Atuin asks for it                                                                                                      |
| `--totp-code`/`-t` | Your two-factor authentication code, if your account has 2FA                                                                                         |
| `--token`          | An Atuin Hub API token to log in with instead of a username and password. Pass `-` to read it from `stdin`. Falls back to `ATUIN_API_TOKEN`          |
| `--reset-store`    | Delete all of your synced data and start over with a new key. Use this only if you've completely lost your key and can't recover it from any machine |

Omitting `--password` and `--key` is recommended: Atuin asks for both, so neither ends up in your shell history.

For unattended logins, set `ATUIN_PASSWORD` and `ATUIN_ENCRYPTION_KEY`, or pipe the password in with `--password -`. Unlike flag values, neither shows up in the process list:

```
ATUIN_ENCRYPTION_KEY="$KEY" atuin login -u <USERNAME> --password - < password.txt
```

`atuin register` also reads `ATUIN_PASSWORD`.

If you are using Atuin Hub, you can also authenticate via an API token. Create it in your [Hub settings](https://hub.atuin.sh/settings/access-tokens), and set `ATUIN_API_TOKEN` or pipe the token in with `--token -`:

```
ATUIN_API_TOKEN="$TOKEN" ATUIN_ENCRYPTION_KEY="$KEY" atuin login
```

Danger

An API token gives full access to your account and doesn't expire. Revoke it in your Hub settings when you no longer need it. `atuin logout` only removes the token from the machine.

### `atuin account logout`

```
atuin account logout
```

Ends the local session. Your history and encryption key stay on the machine.

### `atuin account change-password`

```
atuin account change-password
```

| Flag                      | Description                                                  |
| ------------------------- | ------------------------------------------------------------ |
| `--current-password`/`-c` | Omit and Atuin asks for it                                   |
| `--new-password`/`-n`     | Omit and Atuin asks for it twice                             |
| `--totp-code`/`-t`        | Your two-factor authentication code, if your account has 2FA |

This changes your account password only. Your encryption key is unaffected, and other machines stay logged in.

### `atuin account delete`

```
atuin account delete
```

Deletes your account and all synchronized history from the server.

| Flag               | Description                                                  |
| ------------------ | ------------------------------------------------------------ |
| `--password`/`-p`  | Your password. Omit and Atuin asks for it                    |
| `--totp-code`/`-t` | Your two-factor authentication code, if your account has 2FA |

Warning

This doesn't prompt for confirmation, and it can't be undone. Your local history isn't affected — only the server copy.
