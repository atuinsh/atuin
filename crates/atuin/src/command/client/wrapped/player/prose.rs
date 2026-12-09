//! Prose markup for scene text.
//!
//! `*x*` is emphasis, `**x**` is a value, `` `x` `` is code, `~x~` is
//! muted, `|` is a short beat, `||` is a long beat, and `\` escapes the
//! next character. `{name}` inserts an argument's `Display` text with the
//! enclosing role, and the argument text is never parsed as markup.

use std::fmt::{self, Display, Write as _};

use ratatui::style::Color;

/// Styled text with suspense beats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prose(Vec<Piece>);

/// A run of styled text or a suspense beat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text {
        text: String,
        role: Role,
    },
    Beat(Beat),
}

/// How a run of text is styled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Plain,
    Emphasis,
    Value,
    Code,
    Muted,
    /// The blue of the Atuin wordmark, which prose markup doesn't produce.
    Brand,
    /// Words that someone said, in italics, which prose markup doesn't produce.
    Quoted,
    /// A color that the step chooses, which prose markup doesn't produce. The palette brings the
    /// color to the terminal's color depth.
    Accent(Color),
}

/// The length of a pause in typing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Beat {
    Short,
    Long,
}

/// A named value for a `{name}` placeholder.
pub struct ProseArg<'a> {
    pub name: &'static str,
    pub value: &'a dyn Display,
}

impl Role {
    const fn delimiter(self) -> Option<&'static str> {
        match self {
            Self::Plain | Self::Brand | Self::Quoted | Self::Accent(_) => None,
            Self::Emphasis => Some("*"),
            Self::Value => Some("**"),
            Self::Code => Some("`"),
            Self::Muted => Some("~"),
        }
    }
}

impl Prose {
    /// Parses a template.
    ///
    /// # Panics
    ///
    /// Panics on an unknown placeholder or unbalanced markup, because
    /// templates are static.
    #[must_use]
    pub fn parse(template: &str, args: &[ProseArg<'_>]) -> Self {
        let mut pieces = Vec::new();
        let mut role = Role::Plain;
        let mut chars = template.char_indices().peekable();

        while let Some((start, c)) = chars.next() {
            let delimiter = match c {
                '\\' => {
                    let (_, escaped) = chars
                        .next()
                        .unwrap_or_else(|| panic!("trailing backslash in prose {template:?}"));
                    text_buffer(&mut pieces, role).push(escaped);
                    continue;
                }
                '{' => {
                    let name_start = start + 1;
                    let name_len = template[name_start..]
                        .find('}')
                        .unwrap_or_else(|| panic!("unclosed placeholder in prose {template:?}"));
                    let name = &template[name_start..name_start + name_len];
                    while chars.next_if(|&(i, _)| i <= name_start + name_len).is_some() {}
                    let arg = args.iter().find(|a| a.name == name).unwrap_or_else(|| {
                        panic!("unknown placeholder {{{name}}} in {template:?}")
                    });
                    write!(text_buffer(&mut pieces, role), "{}", arg.value)
                        .expect("writing to a String cannot fail");
                    if matches!(pieces.last(), Some(Piece::Text { text, .. }) if text.is_empty()) {
                        pieces.pop();
                    }
                    continue;
                }
                '|' => {
                    let beat = if chars.next_if(|&(_, n)| n == '|').is_some() {
                        Beat::Long
                    } else {
                        Beat::Short
                    };
                    pieces.push(Piece::Beat(beat));
                    continue;
                }
                '*' if chars.next_if(|&(_, n)| n == '*').is_some() => Role::Value,
                '*' => Role::Emphasis,
                '`' => Role::Code,
                '~' => Role::Muted,
                other => {
                    text_buffer(&mut pieces, role).push(other);
                    continue;
                }
            };

            if role == Role::Plain {
                role = delimiter;
            } else if role == delimiter {
                role = Role::Plain;
            } else {
                panic!("nested markup in prose {template:?}");
            }
        }

        if let Some(open) = role.delimiter() {
            panic!("unclosed {open} in prose {template:?}");
        }
        Self(pieces)
    }

    #[must_use]
    pub fn pieces(&self) -> &[Piece] {
        &self.0
    }

    /// Returns the prose with its text in uppercase.
    #[must_use]
    pub fn to_uppercase(&self) -> Self {
        let pieces = self.0.iter().map(|piece| match piece {
            Piece::Text { text, role } => Piece::Text {
                text: text.to_uppercase(),
                role: *role,
            },
            Piece::Beat(beat) => Piece::Beat(*beat),
        });
        Self(pieces.collect())
    }
}

/// Concatenates the prose in order, so that text of the same role on either side of a seam
/// becomes one piece.
impl FromIterator<Self> for Prose {
    fn from_iter<I: IntoIterator<Item = Self>>(iter: I) -> Self {
        let mut pieces: Vec<Piece> = Vec::new();
        for piece in iter.into_iter().flat_map(|prose| prose.0) {
            match (pieces.last_mut(), piece) {
                (
                    Some(Piece::Text { text, role }),
                    Piece::Text {
                        text: more,
                        role: next,
                    },
                ) if *role == next => {
                    text.push_str(&more);
                }
                (_, piece) => pieces.push(piece),
            }
        }
        Self(pieces)
    }
}

/// Returns the text of the last piece if it has this role, or of a new piece.
fn text_buffer(pieces: &mut Vec<Piece>, role: Role) -> &mut String {
    if !matches!(pieces.last(), Some(Piece::Text { role: last, .. }) if *last == role) {
        pieces.push(Piece::Text {
            text: String::new(),
            role,
        });
    }
    match pieces.last_mut() {
        Some(Piece::Text { text, .. }) => text,
        _ => unreachable!("a text piece was just ensured"),
    }
}

/// Writes the text without markup or beats.
impl Display for Prose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for piece in &self.0 {
            if let Piece::Text { text, .. } = piece {
                f.write_str(text)?;
            }
        }
        Ok(())
    }
}

/// Builds a `Prose` from a markup template and named arguments.
///
/// Markup characters inside a code span of the template still need `\` escaping.
macro_rules! prose {
    ($t:literal $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::command::client::wrapped::player::prose::Prose::parse(
            $t,
            &[$($crate::command::client::wrapped::player::prose::ProseArg {
                name: stringify!($name),
                value: &$value,
            }),*],
        )
    };
}
pub(crate) use prose;

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn text(s: &str, role: Role) -> Piece {
        Piece::Text {
            text: s.to_owned(),
            role,
        }
    }

    #[rstest]
    #[case(prose!("plain"), vec![text("plain", Role::Plain)])]
    #[case(
        prose!("You *berated* them"),
        vec![text("You ", Role::Plain), text("berated", Role::Emphasis), text(" them", Role::Plain)]
    )]
    #[case(
        prose!("**{n}** times", n = 3),
        vec![text("3", Role::Value), text(" times", Role::Plain)]
    )]
    #[case(
        prose!("Archetype: |**{a}**", a = "Night Owl"),
        vec![text("Archetype: ", Role::Plain), Piece::Beat(Beat::Short), text("Night Owl", Role::Value)]
    )]
    #[case(
        prose!("a || b"),
        vec![text("a ", Role::Plain), Piece::Beat(Beat::Long), text(" b", Role::Plain)]
    )]
    #[case(prose!("`{c}`", c = "a|b*c"), vec![text("a|b*c", Role::Code)])]
    #[case(prose!(r"100\% \*x\*"), vec![text("100% *x*", Role::Plain)])]
    #[case(prose!("~quiet~ {w}", w = "x"), vec![text("quiet", Role::Muted), text(" x", Role::Plain)])]
    fn parse_cases(#[case] parsed: Prose, #[case] expected: Vec<Piece>) {
        assert_eq!(parsed.pieces(), expected.as_slice());
    }

    #[rstest]
    fn display_strips_markup() {
        let p = prose!("You *ran* **{n}** `ls` ~times~ |now|| ok", n = 3);
        assert_eq!(p.to_string(), "You ran 3 ls times now ok");
    }

    #[rstest]
    fn to_uppercase_keeps_roles_and_beats() {
        let p = prose!("Top *cmds*|in **{y}**", y = "straße");
        assert_eq!(p.to_uppercase().pieces(), [
            text("TOP ", Role::Plain),
            text("CMDS", Role::Emphasis),
            Piece::Beat(Beat::Short),
            text("IN ", Role::Plain),
            text("STRASSE", Role::Value),
        ]);
    }

    /// Collected prose runs on from one prose into the next, and text of the same role becomes
    /// one piece.
    #[rstest]
    fn collect_concatenates() {
        let parts = [prose!("You ran **{n}**", n = 3), prose!("|** times**"), prose!(" today")];
        let joined: Prose = parts.into_iter().collect();
        assert_eq!(joined.pieces(), [
            text("You ran ", Role::Plain),
            text("3", Role::Value),
            Piece::Beat(Beat::Short),
            text(" times", Role::Value),
            text(" today", Role::Plain),
        ]);
        let merged: Prose = [prose!("a *b*"), prose!("*c* d")].into_iter().collect();
        assert_eq!(merged.pieces(), [
            text("a ", Role::Plain),
            text("bc", Role::Emphasis),
            text(" d", Role::Plain),
        ]);
    }

    #[rstest]
    #[should_panic(expected = "unknown placeholder")]
    fn unknown_placeholder_panics() {
        let _ = prose!("hello {nope}");
    }

    #[rstest]
    #[case("*open", "unclosed *")]
    #[case("**open", "unclosed **")]
    #[case("`open", "unclosed `")]
    #[case("~open", "unclosed ~")]
    #[case("*a**b*", "nested markup")]
    #[case("end\\", "trailing backslash")]
    #[case("{open", "unclosed placeholder")]
    fn unbalanced_markup_panics(#[case] template: &'static str, #[case] message: &'static str) {
        let payload = std::panic::catch_unwind(|| Prose::parse(template, &[])).unwrap_err();
        let text = payload.downcast_ref::<String>().expect("string panic");
        assert!(text.contains(message), "{text:?} lacks {message:?}");
    }
}
