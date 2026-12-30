# search

Search your history for a query. By default, Atuin performs a fuzzy search. Use `--search-mode` or the [`search_mode`](https://docs.atuin.sh/latest/configuration/config/#search_mode) setting to choose a different mode.

In `prefix` mode, `*` and `%` are wildcards that match any sequence of characters. A wildcard is automatically added to the end of the query.

In the other modes, `*`, `?`, `[`, `%` and `_` match literally. To search for a pattern in `fulltext` or `fuzzy` mode, use a regular expression between `r/` and `/`. For example, `r/ls.*txt/` matches `ls notes.txt`.

| Arg                  | Description                                                                                                                                                                      |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--cwd`/`-c`         | The directory to list history for (default: all dirs)                                                                                                                            |
| `--exclude-cwd`      | Don't include commands that ran in this directory (default: none)                                                                                                                |
| `--exit`/`-e`        | Filter by exit code; repeat to include any listed code (default: none)                                                                                                           |
| `--exclude-exit`     | Exclude an exit code; repeat to exclude all listed codes (default: none)                                                                                                         |
| `--before`           | Only include commands run before this time (default: none)                                                                                                                       |
| `--after`            | Only include commands run after this time (default: none)                                                                                                                        |
| `--timezone`/`--tz`  | Timezone to display times in and to read `--before`/`--after` in (default: configured `timezone`)                                                                                |
| `--interactive`/`-i` | Open the interactive search UI (default: false)                                                                                                                                  |
| `--human`            | Use human-readable formatting for the timestamp and duration (default: false)                                                                                                    |
| `--limit`            | Return at most this many results, which must be 1 or more (default: none)                                                                                                        |
| `--offset`           | Offset from the start of the results (default: none)                                                                                                                             |
| `--delete`           | Delete history matching this query. With `--limit` or `--offset`, it needs `--include-duplicates`                                                                                |
| `--delete-it-all`    | Delete all shell history                                                                                                                                                         |
| `--reverse`          | Reverse order of search results, oldest first                                                                                                                                    |
| `--format`/`-f`      | Available variables: {command}, {directory}, {duration}, {user}, {host}, {time}, {exit} and {relativetime}. Example: --format "{time} - [{duration}] - {directory}$\\t{command}" |
| `--style`            | Print each match as JSON: `json` for one array, `ndjson` for one per line. See [history list](https://docs.atuin.sh/latest/reference/list/#json) for the fields                  |
| `--inline-height`    | Set the maximum number of lines Atuin's interface should take up                                                                                                                 |
| `--help`/`-h`        | Print help                                                                                                                                                                       |

## Dates for `--before` and `--after`

Both accept absolute dates (`2021-04-01`, `2021-04-01T15:00:00`) and relative ones (`yesterday 3pm`, `2 hours ago`).

Slash-separated dates are read **day first**, so `01/04/2021` means 1 April 2021, not 4 January. This isn't configurable: the [`dialect`](https://docs.atuin.sh/latest/configuration/config/#dialect) setting applies to the [`stats`](https://docs.atuin.sh/latest/reference/stats/index.md) command only. Prefer the unambiguous `YYYY-MM-DD` form.

## `atuin search -i`

Use Atuin's interactive search TUI to fuzzy search through your history.

You can replay the `nth` command with `alt + #` where `#` is the line number of the command you would like to replay.

Note: This isn't yet supported on macOS.

## Examples

```
# Open the interactive search TUI
atuin search -i

# Open the interactive search TUI preloaded with a query
atuin search -i atuin

# Search for all commands, beginning with cargo, that exited successfully
atuin search --exit 0 '^cargo'

# Search for commands with exit code 1 or 2
atuin search --exit 1 --exit 2

# Exclude commands with exit code 0 or 130
atuin search --exclude-exit 0 --exclude-exit 130

# Search for all commands, that failed, from the current dir, and were ran before April 1st 2021
atuin search --exclude-exit 0 --before 2021-04-01 --cwd .

# Search for all commands, beginning with cargo, that exited successfully, and were ran after yesterday at 3pm
atuin search --exit 0 --after "yesterday 3pm" '^cargo'

# Delete all commands, beginning with cargo, that exited successfully, and were ran after yesterday at 3pm
atuin search --delete --exit 0 --after "yesterday 3pm" '^cargo'

# Delete the 3 most recent history entries
atuin search --delete --limit 3 --include-duplicates

# Search for a command beginning with cargo, return exactly one result.
atuin search --limit 1 '^cargo'

# Search for a single result for a command beginning with cargo, skipping (offsetting) one result
atuin search --offset 1 --limit 1 '^cargo'

# Find the oldest cargo command
atuin search --limit 1 --reverse cargo
```

When both flags are used, results must match one of the included codes and none of the excluded codes.
