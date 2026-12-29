use std::fmt;

use toml_edit::Item;

/// Displays a string item as the string itself and any other item as TOML.
#[derive(Debug, Clone, Copy)]
pub struct Unquoted<'a>(pub &'a Item);

impl fmt::Display for Unquoted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.as_str() {
            Some(string) => f.write_str(string),
            None => self.0.fmt(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;
    use toml_edit::{Document, Value};

    use super::*;

    #[rstest]
    #[case::a_literal_string(r"'C:\Users\alice'", r"C:\Users\alice")]
    #[case::a_multi_line_string("\"\"\"\nline one\nline two\"\"\"", "line one\nline two")]
    #[case::an_integer_with_a_comment("10 # ten", "10")]
    #[case::an_array_of_strings(r#"["a", "b"]"#, r#"["a", "b"]"#)]
    fn displays_a_string_bare_and_anything_else_as_toml(
        #[case] toml: &str,
        #[case] expected: &str,
    ) {
        let doc = format!("key = {toml}").parse::<Document<_>>().unwrap();

        assert_eq!(Unquoted(&doc["key"]).to_string(), expected);
    }

    proptest! {
        /// `atuin config get` prints a string that `atuin config set` wrote as the string itself,
        /// even when `toml_edit` writes it as a literal or multi-line string.
        #[test]
        fn a_string_reads_back_as_set(value in any::<String>()) {
            let config = super::super::update_config("", [("key", Value::from(value.as_str()))])
                .unwrap();
            let doc = config.parse::<Document<_>>().unwrap();

            prop_assert_eq!(Unquoted(&doc["key"]).to_string(), value);
        }
    }
}
