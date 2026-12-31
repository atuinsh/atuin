mod backend;
#[cfg(target_os = "linux")]
pub mod persistent;

use std::error::Error;

#[cfg(any(target_os = "macos", target_os = "windows"))]
use self::backend::Arboard;
#[cfg(target_os = "linux")]
use self::backend::Persistent;
use self::backend::{Backend, Osc52, Tmux};
use crate::env;

pub struct Clipboard {
    preferred: Vec<Box<dyn Backend>>,
    fallback: Box<dyn Backend>,
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct CopyError(#[from] Box<dyn Error + Send + Sync>);

impl Clipboard {
    #[must_use]
    pub fn from_env() -> Self {
        let mut preferred: Vec<Box<dyn Backend>> = Vec::new();
        // Over SSH, the system clipboard belongs to the remote machine. With X11 forwarding, a
        // server would also keep the SSH session open until another app takes the clipboard.
        if env::var_os("SSH_CONNECTION").is_none() {
            #[cfg(target_os = "linux")]
            preferred.push(Box::new(Persistent::default()));
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            match Arboard::new() {
                Ok(arboard) => preferred.push(Box::new(arboard)),
                Err(err) => tracing::debug!(?err, "couldn't open the system clipboard"),
            }
        }
        if env::var_nonempty("TMUX").is_some() {
            preferred.push(Box::new(Tmux));
        }
        Self {
            preferred,
            fallback: Box::new(Osc52),
        }
    }

    pub fn copy(&mut self, text: &str) -> Result<(), CopyError> {
        for backend in &mut self.preferred {
            match backend.copy(text) {
                Ok(()) => return Ok(()),
                Err(err) => tracing::debug!(?err, backend = backend.name(), "couldn't copy"),
            }
        }
        Ok(self.fallback.copy(text)?)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use parking_lot::Mutex;
    use rstest::{fixture, rstest};

    use super::*;

    const SSH: Option<&str> = Some("192.0.2.1 50000 192.0.2.2 22");
    const TMUX: Option<&str> = Some("/tmp/tmux-1000/default,1234,0");

    type Calls = Arc<Mutex<Vec<&'static str>>>;

    #[fixture]
    fn calls() -> Calls {
        Calls::default()
    }

    #[derive(Debug, Clone, Copy)]
    enum Outcome {
        Works,
        Fails,
    }

    struct Fake {
        name: &'static str,
        outcome: Outcome,
        calls: Calls,
    }

    impl Fake {
        fn boxed(name: &'static str, outcome: Outcome, calls: &Calls) -> Box<dyn Backend> {
            Box::new(Self {
                name,
                outcome,
                calls: Arc::clone(calls),
            })
        }
    }

    impl Backend for Fake {
        fn name(&self) -> &'static str {
            self.name
        }

        fn copy(&mut self, text: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
            assert_eq!(text, "text");
            self.calls.lock().push(self.name);
            match self.outcome {
                Outcome::Works => Ok(()),
                Outcome::Fails => Err(self.name.into()),
            }
        }
    }

    #[rstest]
    #[case::locally(None, None, true, false)]
    #[case::locally_in_tmux(None, TMUX, true, true)]
    #[case::with_an_empty_tmux_variable(None, Some(""), true, false)]
    #[case::over_ssh(SSH, None, false, false)]
    #[case::over_ssh_in_tmux(SSH, TMUX, false, true)]
    fn the_environment_decides_which_backends_apply(
        #[case] ssh_connection: Option<&str>,
        #[case] tmux: Option<&str>,
        #[case] uses_system: bool,
        #[case] uses_tmux: bool,
    ) {
        let env = env::MockEnv::install();
        for (name, value) in [("SSH_CONNECTION", ssh_connection), ("TMUX", tmux)] {
            if let Some(value) = value {
                env.set(name, value);
            }
        }

        let clipboard = Clipboard::from_env();

        let system = if cfg!(target_os = "linux") {
            Some("persistent")
        } else if cfg!(any(target_os = "macos", target_os = "windows")) {
            Some("arboard")
        } else {
            None
        };
        let expected: Vec<_> =
            system.filter(|_| uses_system).into_iter().chain(uses_tmux.then_some("tmux")).collect();
        let preferred: Vec<_> = clipboard.preferred.iter().map(|backend| backend.name()).collect();
        assert_eq!(preferred, expected);
        assert_eq!(clipboard.fallback.name(), "OSC 52");
    }

    #[rstest]
    #[case::the_first_works(&[Outcome::Works, Outcome::Works], &["first"])]
    #[case::the_second_works(&[Outcome::Fails, Outcome::Works], &["first", "second"])]
    #[case::only_the_fallback_works(
        &[Outcome::Fails, Outcome::Fails],
        &["first", "second", "fallback"]
    )]
    #[case::there_is_only_the_fallback(&[], &["fallback"])]
    fn a_copy_stops_at_the_first_backend_that_works(
        calls: Calls,
        #[case] outcomes: &[Outcome],
        #[case] expected: &[&str],
    ) {
        let mut clipboard = Clipboard {
            preferred: ["first", "second"]
                .into_iter()
                .zip(outcomes)
                .map(|(name, &outcome)| Fake::boxed(name, outcome, &calls))
                .collect(),
            fallback: Fake::boxed("fallback", Outcome::Works, &calls),
        };

        clipboard.copy("text").unwrap();

        assert_eq!(*calls.lock(), expected);
    }

    #[rstest]
    fn when_every_backend_fails_the_error_is_the_fallbacks(calls: Calls) {
        let mut clipboard = Clipboard {
            preferred: vec![Fake::boxed("first", Outcome::Fails, &calls)],
            fallback: Fake::boxed("fallback", Outcome::Fails, &calls),
        };
        assert_eq!(clipboard.copy("text").unwrap_err().to_string(), "fallback");
    }
}
