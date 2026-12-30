# Deleting History

Atuin provides several ways to delete history, whether you want to remove a single entry, bulk delete by query, clean up duplicates, or wipe everything.

All deletion methods are local-first. If you have sync enabled, Atuin propagates deletions to other machines automatically.

## Deleting a single entry

The quickest way to delete a single entry is via the interactive TUI.

### Using the inspector

1. Open the TUI with `Ctrl`+`R` or the up arrow
1. Search for the entry you want to delete
1. Press `Ctrl`+`O` to open the inspector on the selected entry
1. Verify this is the correct entry
1. Press `Ctrl`+`D` to delete it

### Using the prefix shortcut

1. Open the TUI with `Ctrl`+`R` or the up arrow
1. Navigate to the entry you want to delete
1. Press `Ctrl`+`A` then `D` to delete the selected entry

Both methods remove the entry immediately with no further confirmation.

## Deleting entries matching a query

Use `atuin search --delete` to delete all entries matching a search query. This uses the same query syntax as regular search, so you can preview what `--delete` would remove before running it.

### Preview first, then delete

Always run your query without `--delete` first to verify the results:

```
# Step 1: preview - see what matches
atuin search "^curl https://internal"

# Step 2: delete - once you're satisfied the results are correct
atuin search --delete "^curl https://internal"
```

### Combining filters

You can combine `--delete` with any search filter:

```
# Delete the failed make commands that ran in a specific directory
atuin search --delete --exit 1 --cwd /home/user/experiments make

# Delete commands matching a pattern that ran before a certain date
atuin search --delete --before "2024-01-01" "^tmp-script"

# Delete successful cargo commands run after yesterday at 3pm
atuin search --delete --exit 0 --after "yesterday 3pm" cargo
```

Warning

`--delete` requires a query, or `--limit` to delete only the newest entries. Filters such as `--exit` don't replace the query. This is intentional to prevent accidental bulk deletion.

### Deleting the most recent entries

Pass `--limit` to delete only the newest matches. Pass `--offset` to keep the newest matches and delete the ones before them. These windows count every history entry, so they require `--include-duplicates`. A search with `--include-duplicates` then lists the same entries that `--delete` removes.

```
# Step 1: preview - list the 3 most recent entries
atuin search --limit 3 --include-duplicates

# Step 2: delete them
atuin search --delete --limit 3 --include-duplicates
```

With `--limit`, `--delete` doesn't need a query. The window leaves out the `atuin search --delete` command itself. Commands that you run between the preview and the delete take places in the window, and the preview command can be one of them.

## Deleting all history

If you want to wipe your entire local history:

```
atuin search --delete-it-all
```

Danger

This deletes every entry in your local history database. It can't be combined with a query, `--limit` or `--offset`. This action is irreversible.

### Starting fresh with sync

If you use sync and want to start completely fresh, `--delete-it-all` alone isn't enough. Atuin sync works by recording every action (including deletions) as encrypted records. Deleting 100,000 entries locally creates 100,000 delete records that still need to sync. When your other machines pull those records, they process every single one, and your database still contains the overhead of all that history.

The cleaner approach is to delete your sync account and start over:

```
# Delete your sync account and all server-side data
atuin account delete

# Sign in to Atuin Cloud with a new account
atuin setup --sync cloud
```

Setup opens your browser, where you can create the new account. If Atuin has no history on this machine, setup also imports your shell history fresh. On a self-hosted server, run `atuin register` to create the new account instead.

This leaves no leftover records on the server. Your other machines can then sign in to the new account with `atuin setup --sync cloud` and start fresh too.

Tip

If you only want to delete specific entries and keep the rest, `atuin search --delete` is the right tool. The account reset approach is only better when you want to wipe everything and start over.

## Pruning filtered commands

If you've updated your [`history_filter`](https://docs.atuin.sh/latest/configuration/config/#history_filter) config and want to retroactively remove entries that match the new filters:

```
# Preview what will be removed
atuin history prune --dry-run

# Perform the deletion
atuin history prune
```

This is useful when you add a new pattern to `history_filter`: Atuin never records future commands matching the filter, but old entries Atuin recorded before you set up the filter remain. `prune` cleans those up.

## Purging undecryptable local store records

If `atuin store verify` reports that some local store records can't be decrypted with your current key, you can remove only those broken local records:

```
# Check whether every local store record can be decrypted
atuin store verify

# Delete only the local records that fail decryption
atuin store purge
```

This is useful when one machine ends up with local records that Atuin encrypted with a different key than the one it's currently using. See the [store reference](https://docs.atuin.sh/latest/reference/store/index.md) for the other record store commands.

Warning

`atuin store purge` only affects the local record store on the current machine. It doesn't wipe your history, delete your sync account, or reset other machines.

Danger

`atuin store purge` permanently deletes the records it can't decrypt. Before running it, make sure Atuin is using the key you intend to keep, and back up the local store if the records may still be recoverable. Run `atuin store verify` first so you know whether you're cleaning up a real key mismatch and not just deleting data blindly.

## Deduplicating history

Remove duplicate entries (same command, working directory, and hostname):

```
# Preview duplicates that would be removed
atuin history dedup --dry-run --before "2025-01-01" --dupkeep 1

# Delete them
atuin history dedup --before "2025-01-01" --dupkeep 1
```

| Flag             | Description                                                                                                                     |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `--dry-run`/`-n` | List duplicates without deleting                                                                                                |
| `--before`/`-b`  | Only consider entries added before this date, read in the configured `timezone` unless it carries an explicit offset (required) |
| `--dupkeep`      | Number of recent duplicates to keep                                                                                             |

## Deleting your sync account

To delete your remote sync account and all server-side history:

```
atuin account delete
```

This removes your account and all synchronized history from the server. **Local history isn't affected.** See the [sync reference](https://docs.atuin.sh/latest/reference/sync/index.md) for more details.

## Summary

| Goal                                     | Command                                                |
| ---------------------------------------- | ------------------------------------------------------ |
| Delete one entry (TUI)                   | `Ctrl`+`O` then `Ctrl`+`D`, or `Ctrl`+`A` then `D`     |
| Delete entries by query                  | `atuin search --delete <query>`                        |
| Delete all history                       | `atuin search --delete-it-all`                         |
| Start fresh (with sync)                  | `atuin account delete` then `atuin setup --sync cloud` |
| Remove filtered entries                  | `atuin history prune`                                  |
| Remove undecryptable local store records | `atuin store verify` then `atuin store purge`          |
| Remove duplicates                        | `atuin history dedup --before <date> --dupkeep <n>`    |
| Delete sync account                      | `atuin account delete`                                 |
