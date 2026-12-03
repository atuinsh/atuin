//! Recognizes what Homebrew installed, from launchd labels alone.

/// The prefixes of the labels of the launchd jobs that `brew services` installs. The first is the
/// current one, and the second is the one that older versions of Homebrew used.
const SERVICE_LABEL_PREFIXES: [&str; 2] = ["sh.brew.", "homebrew.mxcl."];

/// The formula that the `brew services` launchd job `label` runs.
#[must_use]
pub fn service_formula(label: &str) -> Option<&str> {
    SERVICE_LABEL_PREFIXES
        .iter()
        .find_map(|prefix| label.strip_prefix(prefix))
        .filter(|formula| !formula.is_empty())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::current("sh.brew.atuin", Some("atuin"))]
    #[case::legacy("homebrew.mxcl.atuin", Some("atuin"))]
    #[case::empty_current("sh.brew.", None)]
    #[case::empty_legacy("homebrew.mxcl.", None)]
    #[case::atuins_own_agent("sh.atuin.daemon", None)]
    #[case::other_job("org.nix-community.home.atuin-daemon", None)]
    fn finds_the_formula_of_a_service(#[case] label: &str, #[case] expected: Option<&str>) {
        assert_eq!(service_formula(label), expected);
    }
}
