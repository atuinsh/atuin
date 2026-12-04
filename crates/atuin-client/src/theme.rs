//! Themes: the style that Atuin draws each [`Meaning`] in.
//!
//! A theme is a TOML file whose `[colors]` table gives some meanings a style:
//!
//! ```toml
//! [colors]
//! AlertInfo = "green"
//! Important = { fg = "#ffb86c", bg = "black", modifiers = ["bold", "italic"] }
//! ```
//!
//! A style is a color for the text, or a table that can also set the background and modifiers. A
//! color is one of the 16 ANSI names, which follow the terminal's own palette, a number from `0`
//! to `255`, or `#rrggbb`. A meaning that a theme leaves out keeps its style from the `default`
//! theme, and a style that a theme sets replaces the default's style whole.
//!
//! The built-in themes are the files in `themes/` at the root of this crate. They go through the
//! same parser as the user's themes.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::{fmt, io};

use atuin_common::path::PathBufExt as _;
use atuin_common::userio;
use ratatui_core::style::{Color, Modifier, Style};
use serde::de::{self, IntoDeserializer as _};
use serde::{Deserialize, Deserializer};
use strum::EnumCount as _;

/// What a piece of text is for, which a theme gives a style.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Deserialize, strum_macros::EnumCount)]
pub enum Meaning {
    /// An INFO-level alert, or a success.
    AlertInfo,
    AlertWarn,
    AlertError,
    /// Supporting text that matters less than what it annotates.
    Annotation,
    /// Text that has no other meaning.
    Base,
    /// Help or context for the user.
    Guidance,
    /// What the user should look at first.
    Important,
    /// Text that recedes, usually grey. It stays apart from `Base` when a theme changes `Base`.
    Muted,
    /// The command word of a shell command: `git` in `git status`.
    SyntaxCommand,
    /// A `-f` or `--flag` argument.
    SyntaxFlag,
    /// A quoted string.
    SyntaxString,
    /// `$VAR`, `${VAR}`, or a `FOO=bar` assignment.
    SyntaxVariable,
    /// An operator such as `|`, `&&`, `;` or `>`.
    SyntaxOperator,
    /// A `# comment`.
    SyntaxComment,
}

/// The style of each [`Meaning`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Theme {
    styles: [Style; Meaning::COUNT],
}

impl Theme {
    /// The `(none)` theme, which styles nothing, so that all text keeps the terminal's colors.
    pub const UNSTYLED: Self = Self {
        styles: [Style::new(); Meaning::COUNT],
    };

    /// The theme called `name`: a built-in one, or `{name}.toml` in the themes directory.
    ///
    /// A theme that fails to load is logged and replaced by [`Self::UNSTYLED`].
    #[must_use]
    pub fn load(name: &str) -> Self {
        if let Ok(builtin) = BuiltinTheme::from_str(name) {
            return Self::builtin(builtin);
        }
        let path = atuin_common::dirs::config_path("themes").joined(format!("{name}.toml"));
        let file = match ThemeFile::read(&path) {
            Ok(file) => file,
            Err(err) => {
                userio::log::warn!("theme-load-failed", name = name, error = err.to_string());
                return Self::UNSTYLED;
            }
        };
        if let Some(parent) = &file.theme.parent {
            userio::log::warn!(
                "theme-parent-ignored",
                name = name,
                parent = parent.as_str(),
                path = path.display().to_string()
            );
        }
        Self::builtin(BuiltinTheme::Default).overlaid(file)
    }

    /// The built-in theme `theme`.
    #[must_use]
    pub fn builtin(theme: BuiltinTheme) -> Self {
        let base = match theme {
            BuiltinTheme::Default | BuiltinTheme::Unstyled => Self::UNSTYLED,
            BuiltinTheme::Autumn
            | BuiltinTheme::Marine
            | BuiltinTheme::Pumpkin
            | BuiltinTheme::DefaultPowershell => Self::builtin(BuiltinTheme::Default),
        };
        base.overlaid(theme.file())
    }

    /// The style of `meaning`.
    #[must_use]
    pub const fn style(&self, meaning: Meaning) -> Style {
        self.styles[meaning as usize]
    }

    /// This theme, with the styles that `file` sets in place of its own.
    fn overlaid(mut self, file: ThemeFile) -> Self {
        for (key, ThemeStyle(style)) in file.colors {
            let ColorKey::Meaning(meaning) = key else {
                continue;
            };
            self.styles[meaning as usize] = style;
        }
        self
    }
}

/// A theme that ships with Atuin, by the name that the `theme.name` setting gives it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum_macros::EnumString, strum_macros::EnumIter)]
#[strum(serialize_all = "kebab-case")]
pub enum BuiltinTheme {
    /// The theme that every other theme starts from.
    Default,
    /// `(none)`, which styles nothing.
    #[strum(serialize = "(none)")]
    Unstyled,
    Autumn,
    Marine,
    /// Orange, purple and slime green, for spooky season.
    Pumpkin,
    /// `default` with PowerShell's default syntax colors.
    DefaultPowershell,
}

impl BuiltinTheme {
    fn file(self) -> ThemeFile {
        let toml = match self {
            Self::Default => include_str!("../themes/default.toml"),
            Self::Unstyled => "",
            Self::Autumn => include_str!("../themes/autumn.toml"),
            Self::Marine => include_str!("../themes/marine.toml"),
            Self::Pumpkin => include_str!("../themes/pumpkin.toml"),
            Self::DefaultPowershell => include_str!("../themes/default-powershell.toml"),
        };
        toml::from_str(toml).expect("the built-in themes parse")
    }
}

/// A theme file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeFile {
    #[serde(default)]
    theme: ThemeTable,
    #[serde(default)]
    colors: HashMap<ColorKey, ThemeStyle>,
}

impl ThemeFile {
    fn read(path: &Path) -> Result<Self, ThemeReadError> {
        let toml = fs_err::read_to_string(path)?;
        toml::from_str(&toml).map_err(|source: toml::de::Error| ThemeReadError::Parse {
            location: FileLocation::new(path, &toml, source.span()),
            source: Box::new(source),
        })
    }
}

/// A theme file's `[theme]` table, which themes written for older versions of Atuin have.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeTable {
    /// Unused, because a theme is named after its file.
    #[serde(rename = "name")]
    _name: Option<de::IgnoredAny>,
    /// A theme to inherit from, which Atuin ignores with a warning.
    parent: Option<String>,
}

/// A key of a theme file's `[colors]` table.
#[derive(Eq, PartialEq, Hash)]
enum ColorKey {
    Meaning(Meaning),
    /// A meaning that nothing is drawn in, which themes written for older versions of Atuin set.
    Title,
}

impl<'de> Deserialize<'de> for ColorKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let key = String::deserialize(deserializer)?;
        if key == "Title" {
            return Ok(Self::Title);
        }
        Meaning::deserialize(key.into_deserializer()).map(Self::Meaning)
    }
}

/// A style in a theme file: a color for the text, or a [`StyleTable`].
struct ThemeStyle(Style);

impl<'de> Deserialize<'de> for ThemeStyle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ThemeStyleVisitor)
    }
}

/// Reads a [`ThemeStyle`] from a string or a table.
struct ThemeStyleVisitor;

impl<'de> de::Visitor<'de> for ThemeStyleVisitor {
    type Value = ThemeStyle;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a color, or a table of `fg`, `bg` and `modifiers`")
    }

    fn visit_str<E: de::Error>(self, color: &str) -> Result<ThemeStyle, E> {
        let ThemeColor(fg) = ThemeColor::parse(color)?;
        Ok(ThemeStyle(Style::new().fg(fg)))
    }

    fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<ThemeStyle, A::Error> {
        let table = StyleTable::deserialize(de::value::MapAccessDeserializer::new(map))?;
        Ok(ThemeStyle(table.into()))
    }
}

/// A style written as a table. Each field that it leaves out keeps the terminal's own.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StyleTable {
    fg: Option<ThemeColor>,
    bg: Option<ThemeColor>,
    #[serde(default)]
    modifiers: Vec<ThemeModifier>,
}

impl From<StyleTable> for Style {
    fn from(table: StyleTable) -> Self {
        Self {
            fg: table.fg.map(|ThemeColor(color)| color),
            bg: table.bg.map(|ThemeColor(color)| color),
            add_modifier: table.modifiers.into_iter().map(Modifier::from).collect(),
            ..Self::new()
        }
    }
}

/// A color in a theme file.
struct ThemeColor(Color);

impl ThemeColor {
    fn parse<E: de::Error>(color: &str) -> Result<Self, E> {
        Color::from_str(color).map(Self).map_err(|_| {
            E::invalid_value(
                de::Unexpected::Str(color),
                &"an ANSI color name such as `red`, a number from 0 to 255, or #rrggbb",
            )
        })
    }
}

impl<'de> Deserialize<'de> for ThemeColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(deserializer)?)
    }
}

/// A modifier in a [`StyleTable`]'s `modifiers` list.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ThemeModifier {
    Bold,
    Dim,
    Italic,
    Underlined,
    SlowBlink,
    RapidBlink,
    Reversed,
    Hidden,
    CrossedOut,
}

impl From<ThemeModifier> for Modifier {
    fn from(modifier: ThemeModifier) -> Self {
        match modifier {
            ThemeModifier::Bold => Self::BOLD,
            ThemeModifier::Dim => Self::DIM,
            ThemeModifier::Italic => Self::ITALIC,
            ThemeModifier::Underlined => Self::UNDERLINED,
            ThemeModifier::SlowBlink => Self::SLOW_BLINK,
            ThemeModifier::RapidBlink => Self::RAPID_BLINK,
            ThemeModifier::Reversed => Self::REVERSED,
            ThemeModifier::Hidden => Self::HIDDEN,
            ThemeModifier::CrossedOut => Self::CROSSED_OUT,
        }
    }
}

/// Errors returned by [`ThemeFile::read`].
#[derive(Debug, thiserror::Error)]
enum ThemeReadError {
    #[error(transparent)]
    Read(#[from] io::Error),
    #[error("{location}: {}", source.message())]
    Parse {
        location: FileLocation,
        #[source]
        source: Box<toml::de::Error>,
    },
}

/// A place in a file, written `path:line:column`, or `path` when the place isn't known.
#[derive(Debug)]
struct FileLocation {
    path: PathBuf,
    /// The line and the column, both counted from 1.
    position: Option<(usize, usize)>,
}

impl FileLocation {
    /// Where `span`, a range of bytes in the file's `text`, starts.
    fn new(path: &Path, text: &str, span: Option<Range<usize>>) -> Self {
        let position = span.and_then(|span| text.get(..span.start)).map(|before| {
            let line = before.matches('\n').count() + 1;
            let column = before.rsplit('\n').next().map_or(0, |line| line.chars().count()) + 1;
            (line, column)
        });
        Self {
            path: path.to_owned(),
            position,
        }
    }
}

impl fmt::Display for FileLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.path.display())?;
        let Some((line, column)) = self.position else {
            return Ok(());
        };
        write!(f, ":{line}:{column}")
    }
}

#[cfg(test)]
mod tests {
    use atuin_common::env::MockEnv;
    use atuin_common::test_utils::capture_logs;
    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};
    use strum::IntoEnumIterator as _;
    use tempfile::TempDir;

    use super::*;

    /// A mock environment whose `ATUIN_HOME` is a temporary directory with an empty `themes`
    /// directory.
    struct ThemesDir {
        home: TempDir,
        _env: MockEnv,
    }

    impl ThemesDir {
        fn path(&self, name: &str) -> PathBuf {
            self.home.path().join("themes").joined(format!("{name}.toml"))
        }

        fn write(&self, name: &str, toml: &str) {
            std::fs::write(self.path(name), toml).unwrap();
        }
    }

    #[fixture]
    fn themes_dir() -> ThemesDir {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("themes")).unwrap();
        let env = MockEnv::install();
        env.set("ATUIN_HOME", home.path());
        ThemesDir { home, _env: env }
    }

    impl Theme {
        /// The `default` theme with the theme file `toml` over it.
        fn parse(toml: &str) -> Result<Self, toml::de::Error> {
            let file: ThemeFile = toml::from_str(toml)?;
            Ok(Self::builtin(BuiltinTheme::Default).overlaid(file))
        }
    }

    /// Every built-in theme file parses, which [`BuiltinTheme::file`] counts on.
    #[rstest]
    fn every_builtin_theme_parses() {
        for theme in BuiltinTheme::iter() {
            let _ = Theme::builtin(theme);
        }
    }

    #[rstest]
    #[case::default("default", Meaning::Important, Style::new().white().bold())]
    #[case::none("(none)", Meaning::AlertError, Style::new())]
    #[case::autumn("autumn", Meaning::Guidance, Style::new().fg(Color::Rgb(165, 42, 42)))]
    #[case::marine("marine", Meaning::Base, Style::new().fg(Color::Rgb(176, 196, 222)))]
    #[case::pumpkin(
        "pumpkin",
        Meaning::Important,
        Style::new().fg(Color::Rgb(255, 184, 108)).bold()
    )]
    #[case::powershell("default-powershell", Meaning::SyntaxCommand, Style::new().light_yellow())]
    fn loads_builtin_theme_by_name(
        #[case] name: &str,
        #[case] meaning: Meaning,
        #[case] expected: Style,
    ) {
        assert_eq!(Theme::load(name).style(meaning), expected);
    }

    #[rstest]
    #[case::ansi_name("\"green\"", Style::new().green())]
    #[case::bright_name("\"bright-white\"", Style::new().white())]
    #[case::indexed("\"8\"", Style::new().fg(Color::Indexed(8)))]
    #[case::hex("\"#ff8800\"", Style::new().fg(Color::Rgb(255, 136, 0)))]
    #[case::table(
        "{ fg = \"#ffb86c\", bg = \"black\", modifiers = [\"bold\", \"italic\"] }",
        Style::new().fg(Color::Rgb(255, 184, 108)).on_black().bold().italic()
    )]
    #[case::empty_table("{}", Style::new())]
    #[case::modifiers_only("{ modifiers = [\"crossed_out\"] }", Style::new().crossed_out())]
    fn reads_style(#[case] value: &str, #[case] expected: Style) {
        let theme = Theme::parse(&format!("[colors]\nAlertInfo = {value}\n")).unwrap();
        assert_eq!(theme.style(Meaning::AlertInfo), expected);
    }

    #[rstest]
    #[case::unset_meaning_keeps_default("AlertInfo = \"blue\"", Meaning::AlertError, Style::new().red())]
    #[case::style_replaces_default_whole("Important = \"red\"", Meaning::Important, Style::new().red())]
    #[case::title_is_ignored("Title = \"#ffffff\"", Meaning::Important, Style::new().white().bold())]
    fn overlays_the_default_theme(
        #[case] colors: &str,
        #[case] meaning: Meaning,
        #[case] expected: Style,
    ) {
        let theme = Theme::parse(&format!("[colors]\n{colors}\n")).unwrap();
        assert_eq!(theme.style(meaning), expected);
    }

    #[rstest]
    #[case::css_name(
        "[colors]\nAlertInfo = \"steelblue\"",
        "invalid value: string \"steelblue\", expected an ANSI color name such as `red`, a number \
         from 0 to 255, or #rrggbb"
    )]
    #[case::crossterm_name(
        "[colors]\nAlertInfo = \"@ansi_(255)\"",
        "invalid value: string \"@ansi_(255)\", expected an ANSI color name such as `red`, a \
         number from 0 to 255, or #rrggbb"
    )]
    #[case::not_a_style(
        "[colors]\nAlertInfo = 3",
        "invalid type: integer `3`, expected a color, or a table of `fg`, `bg` and `modifiers`"
    )]
    #[case::unknown_field(
        "[colors]\nAlertInfo = { fg = \"red\", underline = true }",
        "unknown field `underline`, expected one of `fg`, `bg`, `modifiers`"
    )]
    #[case::unknown_modifier(
        "[colors]\nAlertInfo = { modifiers = [\"blink\"] }",
        "unknown variant `blink`, expected one of `bold`, `dim`, `italic`, `underlined`, \
         `slow_blink`, `rapid_blink`, `reversed`, `hidden`, `crossed_out`"
    )]
    #[case::unknown_meaning(
        "[colors]\nAlertInf = \"red\"",
        "unknown variant `AlertInf`, expected one of `AlertInfo`, `AlertWarn`, `AlertError`, \
         `Annotation`, `Base`, `Guidance`, `Important`, `Muted`, `SyntaxCommand`, `SyntaxFlag`, \
         `SyntaxString`, `SyntaxVariable`, `SyntaxOperator`, `SyntaxComment`"
    )]
    #[case::unknown_table(
        "[color]\nAlertInfo = \"red\"",
        "unknown field `color`, expected `theme` or `colors`"
    )]
    fn rejects_theme_file(#[case] toml: &str, #[case] expected: &str) {
        assert_eq!(Theme::parse(toml).unwrap_err().message(), expected);
    }

    #[rstest]
    #[case::plain("[colors]\nAlertInfo = \"blue\"\n", &[])]
    #[case::with_parent(
        "[theme]\nname = \"mine\"\nparent = \"autumn\"\n[colors]\nAlertInfo = \"blue\"\n",
        &["theme mine sets parent = \"autumn\", which Atuin ignores: copy the colors you want \
           from autumn into {path}"]
    )]
    fn loads_theme_file(themes_dir: ThemesDir, #[case] toml: &str, #[case] warnings: &[&str]) {
        let logs = capture_logs();
        themes_dir.write("mine", toml);

        let theme = Theme::load("mine");

        assert_eq!(theme.style(Meaning::AlertInfo), Style::new().blue());
        assert_eq!(theme.style(Meaning::AlertError), Style::new().red());
        let path = themes_dir.path("mine").display().to_string();
        let warnings: Vec<_> = warnings.iter().map(|w| w.replace("{path}", &path)).collect();
        let messages: Vec<_> = logs.get().iter().map(|log| log.message.clone()).collect();
        assert_eq!(messages, warnings);
    }

    /// A theme that fails to load leaves Atuin unstyled, and the warning says where the theme
    /// file went wrong.
    #[rstest]
    fn reports_where_a_theme_file_is_broken(themes_dir: ThemesDir) {
        let logs = capture_logs();
        themes_dir.write("broken", "[colors]\nBase = \"red\"\nAlertInfo = \"xinetic\"\n");

        let theme = Theme::load("broken");

        assert_eq!(theme, Theme::UNSTYLED);
        let messages: Vec<_> = logs.get().iter().map(|log| log.message.clone()).collect();
        assert_eq!(messages, [format!(
            "could not load theme broken: {}:3:13: invalid value: string \"xinetic\", expected an \
             ANSI color name such as `red`, a number from 0 to 255, or #rrggbb",
            themes_dir.path("broken").display()
        )]);
    }

    #[rstest]
    fn reports_a_missing_theme_file(themes_dir: ThemesDir) {
        let logs = capture_logs();

        let theme = Theme::load("missing");

        assert_eq!(theme, Theme::UNSTYLED);
        let messages: Vec<_> = logs.get().iter().map(|log| log.message.clone()).collect();
        let prefix = format!(
            "could not load theme missing: failed to open file `{}`: ",
            themes_dir.path("missing").display()
        );
        assert!(
            messages.len() == 1 && messages[0].starts_with(&prefix),
            "expected one warning that starts with {prefix:?}: {messages:?}"
        );
    }
}
