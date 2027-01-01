//! Whether the film is running inside tmux, and what the terminal that shows tmux supports.

use std::ffi::{OsStr, OsString};

use atuin_common::env;
use atuin_common::termemu::tmux;

use super::timing::TMUX_QUERY_TIMEOUT;

/// Whether the film is running inside tmux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tmux {
    Outside,
    /// Inside tmux, whose client has `client_features`, as tmux lists them in
    /// `#{client_termfeatures}`. The features are `None` if tmux didn't answer.
    Inside {
        client_features: Option<String>,
    },
}

impl Tmux {
    /// Checks the environment, and asks tmux what its client supports if the film is running in
    /// a pane of tmux.
    pub async fn detect() -> Self {
        let hints = TmuxHints::from_env();
        if !hints.inside_tmux() {
            return Self::Outside;
        }
        // Only a pane of tmux can ask its own server. Over SSH, `$TERM` can name tmux on a host
        // whose tmux server is unrelated to this terminal.
        let client_features = match tmux::Tmux::find_active() {
            Some(tmux) => tmux
                .client_features(TMUX_QUERY_TIMEOUT)
                .await
                .inspect_err(|err| tracing::debug!(?err, "couldn't list the client's features"))
                .ok(),
            None => None,
        };
        Self::Inside { client_features }
    }

    /// Whether 24-bit colors reach the terminal. tmux turns them into the nearest of 256 colors
    /// by their RGB distance, unless its client has the `RGB` feature.
    pub fn keeps_true_color(&self) -> bool {
        match self {
            Self::Outside => true,
            Self::Inside { client_features } => client_features
                .as_deref()
                .is_some_and(|features| features.split(',').any(|feature| feature == "RGB")),
        }
    }
}

/// The environment variables that tell whether the film is running inside tmux.
struct TmuxHints {
    /// `$TMUX`, which tmux sets in its panes.
    tmux: Option<OsString>,
    /// `$TERM`, which tmux sets to `tmux` or `tmux-256color`, and which SSH forwards.
    term: Option<OsString>,
    /// `$TERM_PROGRAM`, which tmux 3.2 and later set to `tmux`.
    term_program: Option<OsString>,
}

impl TmuxHints {
    fn from_env() -> Self {
        Self {
            tmux: env::var_os("TMUX"),
            term: env::var_os("TERM"),
            term_program: env::var_os("TERM_PROGRAM"),
        }
    }

    /// Whether any of the variables says that the film might be running inside tmux.
    fn inside_tmux(&self) -> bool {
        let term_is_tmux = |term: &OsString| term.as_encoded_bytes().starts_with(b"tmux");
        self.tmux.is_some()
            || self.term.as_ref().is_some_and(term_is_tmux)
            || self.term_program.as_deref() == Some(OsStr::new("tmux"))
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use rstest::rstest;

    use super::TmuxHints;

    #[rstest]
    #[case::nothing_set(None, None, None, false)]
    #[case::other_program(None, Some("xterm-kitty"), Some("kitty"), false)]
    #[case::tmux_variable_only(Some("/tmp/tmux-1000/default,1234,0"), Some("xterm"), None, true)]
    #[case::empty_tmux_variable(Some(""), Some("xterm"), None, true)]
    #[case::ssh_from_tmux(None, Some("tmux-256color"), None, true)]
    #[case::tmux_term(None, Some("tmux"), None, true)]
    #[case::tmux_program_only(None, Some("xterm-256color"), Some("tmux"), true)]
    #[case::screen_term(None, Some("screen-256color"), None, false)]
    fn tmux_is_recognized(
        #[case] tmux: Option<&str>,
        #[case] term: Option<&str>,
        #[case] term_program: Option<&str>,
        #[case] expected: bool,
    ) {
        let hints = TmuxHints {
            tmux: tmux.map(OsString::from),
            term: term.map(OsString::from),
            term_program: term_program.map(OsString::from),
        };
        assert_eq!(hints.inside_tmux(), expected);
    }
}
