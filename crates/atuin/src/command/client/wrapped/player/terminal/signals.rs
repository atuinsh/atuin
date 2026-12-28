//! Signals that end or suspend the film.

use std::io;

#[cfg(unix)]
use rustix::process::{Signal, kill_current_process_group};
#[cfg(unix)]
use tokio::signal::unix::{Signal as SignalStream, SignalKind, signal};

use crate::command::client::wrapped::player::playback::Outcome;

/// What a signal asks of the film.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(windows, allow(dead_code, reason = "Windows has no such signals"))]
pub enum Signalled {
    /// End the film, as a quit does.
    End,
    /// Give the terminal back and stop.
    Suspend,
}

impl Signalled {
    /// What the signal asks of the film.
    pub const fn outcome(self) -> Outcome {
        match self {
            Self::End => Outcome::Quit,
            Self::Suspend => Outcome::Suspend,
        }
    }
}

/// The signals that the film handles.
///
/// Receiving starts when [`Signals::new`] returns, so a signal that arrives before the film's loop
/// starts waits for the loop.
pub struct Signals {
    #[cfg(unix)]
    streams: UnixSignals,
}

#[cfg(unix)]
struct UnixSignals {
    end: [SignalStream; 4],
    stop: SignalStream,
}

impl Signals {
    /// Starts receiving the signals that end or suspend the film.
    ///
    /// Windows lacks such signals, so a [`Signals`] there never receives one.
    pub fn new() -> io::Result<Self> {
        #[cfg(unix)]
        {
            let kinds = [
                SignalKind::terminate(),
                SignalKind::hangup(),
                SignalKind::quit(),
                SignalKind::interrupt(),
            ];
            let [terminate, hangup, quit, interrupt] = kinds.map(signal);
            Ok(Self {
                streams: UnixSignals {
                    end: [terminate?, hangup?, quit?, interrupt?],
                    stop: signal(SignalKind::from_raw(rustix::process::Signal::TSTP.as_raw()))?,
                },
            })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    /// Waits for the next signal that the film handles.
    pub async fn recv(&mut self) -> Signalled {
        #[cfg(unix)]
        {
            let [terminate, hangup, quit, interrupt] = &mut self.streams.end;
            tokio::select! {
                _ = terminate.recv() => Signalled::End,
                _ = hangup.recv() => Signalled::End,
                _ = quit.recv() => Signalled::End,
                _ = interrupt.recv() => Signalled::End,
                _ = self.streams.stop.recv() => Signalled::Suspend,
            }
        }
        #[cfg(not(unix))]
        std::future::pending().await
    }
}

/// Stops the process group until the shell continues it, which returns once the group has
/// continued.
///
/// The whole group stops, as it does for a terminal's own Ctrl+Z, so that a shell that started
/// the film through a wrapper sees the job stop. The group stops with SIGSTOP because the film's
/// own handler receives SIGTSTP.
pub fn stop_process() -> io::Result<()> {
    #[cfg(unix)]
    {
        kill_current_process_group(Signal::STOP)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Duration;

    use rstest::rstest;
    use rustix::process::{Signal, getpid, kill_process};

    use super::{Signalled, Signals};
    use crate::command::client::wrapped::player::playback::Outcome;

    /// One test sends every signal, because the signals of a process reach every receiver in it.
    #[rstest]
    #[tokio::test]
    async fn signals_end_or_suspend_the_film() {
        let mut signals = Signals::new().expect("signal receivers");
        let cases = [
            (Signal::TERM, Signalled::End),
            (Signal::HUP, Signalled::End),
            (Signal::QUIT, Signalled::End),
            (Signal::INT, Signalled::End),
            (Signal::TSTP, Signalled::Suspend),
        ];
        for (signal, expected) in cases {
            kill_process(getpid(), signal).expect("a signal to this process");
            let got = tokio::time::timeout(Duration::from_secs(5), signals.recv()).await;
            assert_eq!(got, Ok(expected), "{signal:?}");
        }
    }

    /// The environment variable that makes the test below run as the child that stops its group.
    const CHILD: &str = "ATUIN_TEST_STOP_PROCESS_GROUP_CHILD";

    /// A child that starts a `sleep` in its group and then calls [`stop_process`] stops the
    /// `sleep` as well.
    #[cfg(target_os = "linux")]
    #[rstest]
    fn stopping_the_process_stops_its_group() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::time::Instant;

        use rustix::process::{Pid, kill_process_group};

        if atuin_common::env::var_os(CHILD).is_some() {
            // The parent kills the group, which ends the sleeper.
            let sleeper = Command::new("sleep").arg("60").spawn().expect("sleep").id();
            println!("sleeper={sleeper}");
            super::stop_process().expect("the stop");
            return;
        }

        // The name that the test harness knows this test by lacks the crate prefix.
        let name = concat!(module_path!(), "::stopping_the_process_stops_its_group");
        let name = name.split_once("::").expect("a crate prefix").1;
        let mut child = Command::new(std::env::current_exe().expect("the test binary"))
            .args(["--exact", name, "--nocapture"])
            .env(CHILD, "1")
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .expect("the child");
        let sleeper = BufReader::new(child.stdout.take().expect("stdout"))
            .lines()
            .map_while(Result::ok)
            .find_map(|line| line.strip_prefix("sleeper=")?.parse::<u32>().ok())
            .expect("the sleeper's id");
        let group = Pid::from_raw(child.id().cast_signed()).expect("a group id");

        let state = |pid: u32| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            stat.rsplit_once(") ").and_then(|(_, rest)| rest.chars().next())
        };
        let started = Instant::now();
        let group_state = || (state(child.id()), state(sleeper));
        while group_state() != (Some('T'), Some('T')) && started.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let stopped = group_state();

        kill_process_group(group, Signal::KILL).expect("kill the group");
        child.wait().expect("the child's end");
        assert_eq!(stopped, (Some('T'), Some('T')));
    }

    #[rstest]
    #[case::end(Signalled::End, Outcome::Quit)]
    #[case::suspend(Signalled::Suspend, Outcome::Suspend)]
    fn signals_quit_or_suspend_the_film(#[case] signal: Signalled, #[case] outcome: Outcome) {
        assert_eq!(signal.outcome(), outcome);
    }
}
