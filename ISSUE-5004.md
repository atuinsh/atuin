# Theme-based selected history rows

Tracks [issue #5004](https://github.com/atuinsh/atuin/issues/5004). Compare [PR #4290, the UI setting](https://github.com/atuinsh/atuin/pull/4290), with [PR #5005, the theme style](https://github.com/atuinsh/atuin/pull/5005).

## What did you expect to happen?

A theme should be able to define or inherit a background for the selected history row. The background should work in every keymap and preserve foreground colours, syntax colours and bold search matches. Existing themes should keep their current appearance.

## What happened?

[PR #4290](https://github.com/atuinsh/atuin/pull/4290) provides this behaviour through `ui.selected_row_background`. That setting belongs to the UI configuration and does not change with the active theme. Theme files currently use colour strings for foregrounds.

## Scope

Compare an optional `Selection.background` theme style with the existing UI setting. This work uses a separate branch based on PR commit `7c601c6d`. The code in the original upstream PR, the Homebrew installation, personal configuration and daily updater retain the existing approach.

## Atuin doctor output

This is a source-level design comparison. Reproduction uses temporary configuration and history rather than the personal database.
