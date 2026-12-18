# history prune

## `atuin history prune`

This command deletes history entries matching the [`history_filter`](https://docs.atuin.sh/latest/configuration/config/#history_filter) configuration parameter.

These may be commands that match the current `history_filter` configuration, but were saved to history before the filter excluded them.

It may be useful to run the prune command after updating `history_filter` to remove old history entries that match the new filters.

It can be run with `--dry-run` first to list history entries that will be removed.

| Argument         | Description                                                        |
| ---------------- | ------------------------------------------------------------------ |
| `--dry-run`/`-n` | List matching history lines without performing the actual deletion |
