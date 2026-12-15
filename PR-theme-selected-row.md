# feat(theme): style selected history rows through the active theme

## Result

Themes can set `Selection = { background = "#363a4f" }` under `[colors]`. The selected row uses that background in every keymap while retaining normal foreground and syntax colours. Themes without a selection background retain alert-colour or Vim Normal reverse-video highlighting.

## Comparison

| Behaviour | Existing PR #4290 | Theme branch |
| --- | --- | --- |
| Configuration | `ui.selected_row_background` in the main config | `colors.Selection.background` in the theme |
| Theme inheritance | Independent of the theme | Inherited and overridden by child themes |
| Existing colour strings | Supported | Supported |
| General theme backgrounds | Foregrounds only | Optional foreground and background style fields |
| Foreground and syntax colours | Preserved with a configured background | Preserved with a theme background |
| No selected background | Existing highlighting | Existing highlighting |

The theme branch removes the UI setting. It is an alternative implementation, so configurations from PR #4290 should move that colour into a theme when trying this branch. The installed binary and its configuration are unchanged.

## Implementation

The theme parser accepts either a foreground string or a table with optional `foreground` and `background` fields. Missing components inherit from the parent. Invalid colours are logged and clear only their own component. The history list reads the selection background from the loaded theme. An explicit selection foreground does not replace history text colours.

The renderer also paints the full empty ultracompact prompt row. Selection tests cover scrolled results, row direction, Vim Normal reverse video, syntax colours, search matches, padding and clipping.

## Validation

On Apple Silicon macOS, all 1,000 client unit tests and 14 history-list rendering tests passed. Strict Clippy checks passed for all client targets and for the CLI, including test targets. Changed Rust files passed nightly formatting. The documentation changes add no new Markdown lint findings; the existing README and config reference retain their pre-existing lint findings.

The review found and fixed legacy colour overrides inheriting bold attributes, unknown style fields being silently ignored, and theme overrides being dropped for meanings that use a fallback. The new tests caught the attribute and unknown-field faults before their fixes. A Linux-only test constant now has the same platform guard as its test, allowing strict macOS test checks to pass.

An initial reduced-feature CLI test build hit existing feature-gating errors. The successful CLI validation uses the normal feature set. The debug linker reports a large unwind-table warning; the binary runs and the strict compile-time checks pass.

## Screenshots and configuration

These screenshots use the same temporary history and terminal theme. The installed UI-setting build and theme-based comparison produce the same selected-row appearance. The child-theme example overrides the inherited background.

Original highlighting:

![Original selected command highlighting](docs/docs/assets/selected-row-legacy.png)

Existing UI-setting implementation:

![Selected background from the existing UI setting](docs/docs/assets/selected-row-ui-setting.png)

Theme-based implementation:

![Selected background from the active theme](docs/docs/assets/selected-row-theme.png)

Child-theme override:

![Selected background overridden by a child theme](docs/docs/assets/selected-row-child-theme.png)

Save this theme as `~/.atuin/themes/selected-row.toml`:

```toml
[theme]
name = "selected-row"
parent = "default"

[colors]
Selection = { background = "#363a4f" }
```

Then select it in `~/.atuin/config.toml`:

```toml
[theme]
name = "selected-row"
```

The [theming guide](docs/docs/guide/theming.md#selected-history-rows) documents colour formats, inheritance, overrides, reset and fallback behaviour.

## Publication

This branch is an alternative to [PR #4290](https://github.com/atuinsh/atuin/pull/4290). Both approaches address [issue #5004](https://github.com/atuinsh/atuin/issues/5004); maintainers can choose which approach to merge. The code on PR #4290, the Homebrew installation and the scheduled updater retain the existing UI setting.

## Checks

- [ ] I am happy for maintainers to push small adjustments to this PR, to speed up the review cycle
- [ ] I have checked that there are no existing pull requests for the same thing
