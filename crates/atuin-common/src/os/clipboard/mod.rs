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
    priorities: Vec<Box<dyn Backend>>,
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct CopyError(#[from] Box<dyn Error + Send + Sync>);

impl Clipboard {
    #[must_use]
    pub fn from_env(
        #[cfg_attr(not(target_os = "linux"), expect(unused_variables))]
        server_cli_args: &'static [&'static str],
    ) -> Self {
        let mut priorities: Vec<Box<dyn Backend>> = vec![Box::new(Osc52)];

        if env::var_nonempty("TMUX").is_some() {
            priorities.push(Box::new(Tmux));
        }

        if env::var_os("SSH_CONNECTION").is_none() {
            #[cfg(target_os = "linux")]
            priorities.push(Box::new(Persistent::new(server_cli_args)));

            #[cfg(any(target_os = "macos", target_os = "windows"))]
            match Arboard::new() {
                Ok(arboard) => priorities.push(Box::new(arboard)),
                Err(err) => tracing::debug!(?err, "couldn't open the system clipboard"),
            }
        }

        Self { priorities }
    }

    pub fn copy(&mut self, text: &str) -> Result<(), CopyError> {
        for (priority, backend) in self.priorities.iter_mut().enumerate().rev() {
            match backend.copy(text) {
                Ok(()) => return Ok(()),
                Err(err) if priority == 0 => return Err(err.into()),
                Err(err) => tracing::debug!(?err, backend = backend.name(), "couldn't copy"),
            }
        }

        unreachable!("the fallback is always there")
    }
}

#[cfg(test)]
mod tests {
    use std::iter;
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

        let clipboard = Clipboard::from_env(&[]);

        let system = if cfg!(target_os = "linux") {
            Some("persistent")
        } else if cfg!(any(target_os = "macos", target_os = "windows")) {
            Some("arboard")
        } else {
            None
        };
        let expected: Vec<_> = iter::once("OSC 52")
            .chain(uses_tmux.then_some("tmux"))
            .chain(system.filter(|_| uses_system))
            .collect();
        let names: Vec<_> = clipboard.priorities.iter().map(|backend| backend.name()).collect();
        assert_eq!(names, expected);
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
        let preferred = ["first", "second"]
            .into_iter()
            .zip(outcomes)
            .map(|(name, &outcome)| Fake::boxed(name, outcome, &calls));
        let fallback = Fake::boxed("fallback", Outcome::Works, &calls);
        let mut clipboard = Clipboard {
            priorities: iter::once(fallback).chain(preferred.rev()).collect(),
        };

        clipboard.copy("text").unwrap();

        assert_eq!(*calls.lock(), expected);
    }

    #[rstest]
    fn when_every_backend_fails_the_error_is_the_fallbacks(calls: Calls) {
        let mut clipboard = Clipboard {
            priorities: vec![
                Fake::boxed("fallback", Outcome::Fails, &calls),
                Fake::boxed("first", Outcome::Fails, &calls),
            ],
        };
        assert_eq!(clipboard.copy("text").unwrap_err().to_string(), "fallback");
    }
}
