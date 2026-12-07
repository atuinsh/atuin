# Theming

Atuin draws its terminal interface in the colors of a theme. It ships with a few built-in
themes, and you can write your own as TOML files.

## Choosing a theme

Set the theme in your config file (`~/.atuin/config.toml`):

```toml
[theme]
name = "THEMENAME"
```

`THEMENAME` is the name of a built-in theme or of a theme file. These themes are built in:

* `default`
* `autumn`
* `marine`
* `pumpkin`: orange, purple and slime green, for spooky season
* `default-powershell`: `default` with PowerShell's default syntax colors
* `(none)`: no styling at all

The built-in themes are TOML files like your own, so you can read them as examples in
[`crates/atuin-client/themes/`](https://github.com/atuinsh/atuin/tree/main/crates/atuin-client/themes).

## Writing a theme

A theme maps *meanings* to styles. A meaning says what a piece of text is for, and Atuin
draws each meaning in the style that the theme gives it. These are the meanings:

* `AlertInfo`: an alert at the INFO level, or a success
* `AlertWarn`: an alert at the WARN level
* `AlertError`: an alert at the ERROR level, or a failure
* `Annotation`: supporting text that matters less than what it annotates
* `Base`: text that has no other meaning
* `Guidance`: help or context for the user
* `Important`: what the user should look at first
* `Muted`: text that recedes, usually grey. It stays apart from `Base` when a theme changes
  `Base`, so contrasts such as stacked bar charts keep working.
* `SyntaxCommand`: the command word when Atuin highlights a shell command (`git` in `git status`)
* `SyntaxFlag`: a `-f` or `--flag` argument
* `SyntaxString`: a quoted string
* `SyntaxVariable`: `$VAR`, `${VAR}`, or a `FOO=bar` assignment
* `SyntaxOperator`: an operator such as `|`, `&&`, `;` or `>`
* `SyntaxComment`: a `# comment`

A theme file sets the styles in its `[colors]` table. It doesn't need to set every meaning:
a meaning that the theme leaves out keeps its style from the `default` theme.

```toml
[colors]
AlertInfo = "green"
Guidance = "#888844"
Important = { fg = "#ffb86c", modifiers = ["bold"] }
```

Save the file as `~/.atuin/themes/my-theme.toml`, and then select it in
`~/.atuin/config.toml`:

```toml
[theme]
name = "my-theme"
```

If the theme file is missing or has a mistake, Atuin shows a warning that says where the
mistake is, and it draws everything unstyled, as the `(none)` theme does.

### Colors

A color is one of these:

* One of the 16 ANSI color names: `black`, `red`, `green`, `yellow`, `blue`, `magenta`,
  `cyan`, `gray`, `dark-gray`, `light-red`, `light-green`, `light-yellow`, `light-blue`,
  `light-magenta`, `light-cyan` and `white`. These colors come from your terminal's own
  palette, so they follow your terminal's color scheme. Atuin also accepts `bright-` for
  `light-` and `grey` for `gray`, and it ignores case, `-`, `_` and spaces.
* A number from `0` to `255`, for that color of the 256-color palette.
* `#rrggbb`, such as `#ff0088`.
* `reset`, for the terminal's default color.

### Styles

A style is either a color for the text, or a table with any of these keys:

* `fg`: the color of the text
* `bg`: the color of the background
* `modifiers`: a list of any of `bold`, `dim`, `italic`, `underlined`, `slow_blink`,
  `rapid_blink`, `reversed`, `hidden` and `crossed_out`

A key that the table leaves out keeps the terminal's own color or attribute. An empty table,
`{}`, styles nothing.

A style that a theme sets replaces the style of the `default` theme whole. For example,
`Important` is bold white in the `default` theme, and `Important = "red"` makes it red and
not bold.

### Themes for older versions of Atuin

Older versions of Atuin read theme files differently. A theme written for them can need
these changes:

* **CSS color names**, such as `steelblue` or `teal`, don't work anymore. Write them as hex:
  `#4682b4` and `#008080`.
* **`@` colors**, such as `@ansi_(255)` or `@dark_grey`, don't work anymore. Write the number
  or the name instead: `255` and `dark-gray`.
* **The 16 ANSI names** used to be fixed colors, so `green` was always `#008000`. Now they come
  from the terminal's palette. Write the hex value to keep the old color.
* **`parent`** in the `[theme]` table is ignored, with a warning. Copy the colors that you want
  from the parent into your theme.
* **`Title`** is ignored, because Atuin doesn't draw anything in it.

The `[theme]` table and its `name` are optional, because a theme takes its name from its file.

**Note for Atuin contributors**: when you add a meaning, give it a style in
`crates/atuin-client/themes/default.toml`, so that themes that leave it out still look right.
