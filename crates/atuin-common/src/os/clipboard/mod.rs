#[cfg(target_os = "linux")]
pub mod persistent;
mod provider;

use std::error::Error;

#[cfg(any(target_os = "macos", target_os = "windows"))]
use self::provider::Arboard;
#[cfg(any(test, feature = "test-utils"))]
use self::provider::Generic;
use self::provider::Osc52;
#[cfg(target_os = "linux")]
use self::provider::Persistent;
pub use self::provider::Provider;
use crate::env;
use crate::termemu::tmux::Tmux;

pub struct Clipboard {
    priorities: Vec<Box<dyn Provider>>,
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct CopyError(#[from] Box<dyn Error + Send + Sync>);

impl Clipboard {
    #[must_use]
    pub fn from_env() -> Self {
        let mut priorities: Vec<Box<dyn Provider>> = vec![Box::new(Osc52)];

        if let Some(tmux) = Tmux::find_active() {
            priorities.push(Box::new(tmux));
        }

        if env::var_os("SSH_CONNECTION").is_none() {
            #[cfg(target_os = "linux")]
            priorities.push(Box::new(Persistent::default()));

            #[cfg(any(target_os = "macos", target_os = "windows"))]
            match Arboard::new() {
                Ok(arboard) => priorities.push(Box::new(arboard)),
                Err(err) => tracing::debug!(?err, "couldn't open the system clipboard"),
            }
        }

        Self { priorities }
    }

    #[cfg(any(test, feature = "test-utils"))]
    #[must_use]
    pub fn with_mock(
        mut self,
        copy: impl FnMut(&str) -> Result<(), Box<dyn Error + Send + Sync>> + Send + 'static,
    ) -> Self {
        self.priorities.push(Box::new(Generic(copy)));
        self
    }

    pub async fn copy(&mut self, text: &str) -> Result<(), CopyError> {
        for (priority, provider) in self.priorities.iter_mut().enumerate().rev() {
            match provider.copy(text).await {
                Ok(()) => return Ok(()),
                Err(err) if priority == 0 => return Err(err.into()),
                Err(err) => tracing::debug!(?err, provider = provider.name(), "couldn't copy"),
            }
        }

        unreachable!("the fallback is always there")
    }
}

#[cfg(test)]
mod tests {
    use std::iter;
    use std::sync::{Arc, mpsc};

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

    impl Outcome {
        fn provider(self, name: &'static str, calls: &Calls) -> Box<dyn Provider> {
            let calls = Arc::clone(calls);
            Box::new(Generic(move |text: &str| {
                assert_eq!(text, "text");
                calls.lock().push(name);
                match self {
                    Self::Works => Ok(()),
                    Self::Fails => Err(name.into()),
                }
            }))
        }
    }

    #[rstest]
    #[case::locally(None, None, true, false)]
    #[case::locally_in_tmux(None, TMUX, true, true)]
    #[case::with_an_empty_tmux_variable(None, Some(""), true, false)]
    #[case::over_ssh(SSH, None, false, false)]
    #[case::over_ssh_in_tmux(SSH, TMUX, false, true)]
    fn the_environment_decides_which_providers_apply(
        #[case] ssh_connection: Option<&str>,
        #[case] tmux: Option<&str>,
        #[case] uses_system: bool,
        #[case] uses_tmux: bool,
    ) {
        let env = env::MockEnv::install();
        #[cfg(unix)]
        let program = crate::test_utils::FakeProgram::new("tmux", "");
        #[cfg(unix)]
        env.set("PATH", program.dir());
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
        let expected: Vec<_> = iter::once("OSC 52")
            .chain((uses_tmux && cfg!(unix)).then_some("tmux"))
            .chain(system.filter(|_| uses_system))
            .collect();
        let names: Vec<_> = clipboard.priorities.iter().map(|provider| provider.name()).collect();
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
    #[tokio::test]
    async fn a_copy_stops_at_the_first_provider_that_works(
        calls: Calls,
        #[case] outcomes: &[Outcome],
        #[case] expected: &[&str],
    ) {
        let preferred = ["first", "second"]
            .into_iter()
            .zip(outcomes)
            .map(|(name, &outcome)| outcome.provider(name, &calls));
        let fallback = Outcome::Works.provider("fallback", &calls);
        let mut clipboard = Clipboard {
            priorities: iter::once(fallback).chain(preferred.rev()).collect(),
        };

        clipboard.copy("text").await.unwrap();

        assert_eq!(*calls.lock(), expected);
    }

    #[rstest]
    #[tokio::test]
    async fn a_mock_gets_the_text_before_the_other_providers(calls: Calls) {
        let (sender, copied) = mpsc::channel();
        let mut clipboard = Clipboard {
            priorities: vec![Outcome::Works.provider("fallback", &calls)],
        }
        .with_mock(move |text| Ok(sender.send(text.to_owned())?));

        clipboard.copy("text").await.unwrap();

        assert_eq!(copied.try_recv().unwrap(), "text");
        assert!(calls.lock().is_empty());
    }

    #[rstest]
    #[tokio::test]
    async fn when_every_provider_fails_the_error_is_the_fallbacks(calls: Calls) {
        let mut clipboard = Clipboard {
            priorities: vec![
                Outcome::Fails.provider("fallback", &calls),
                Outcome::Fails.provider("first", &calls),
            ],
        };
        assert_eq!(clipboard.copy("text").await.unwrap_err().to_string(), "fallback");
    }
}
