//! The secret filter that the helper applies to everything that it captures.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Instant;

use atuin_common::secrets::Redactor;
use atuin_desktop_capture::{Redact, Redacted};

/// Takes credentials out with the patterns that Atuin uses for shell history and output.
#[derive(Debug, Clone, Default)]
pub struct AtuinRedactor(pub Arc<Redactor>);

impl Redact for AtuinRedactor {
    fn redact_before(&self, text: &str, deadline: Instant) -> Redacted {
        if !self.0.is_active() {
            return Redacted::Unchanged;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Redacted::TimedOut;
        }
        match self.0.redact_within(text, remaining) {
            Some(Cow::Borrowed(_)) => Redacted::Unchanged,
            Some(Cow::Owned(redacted)) => Redacted::Replaced(redacted),
            None => Redacted::TimedOut,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use atuin_common::secrets::{BuiltinSecrets, REDACTED};
    use atuin_desktop_capture::testing::{Page, Script, at};
    use atuin_desktop_capture::{Capture, Config, Event, Record, SnapshotContent, render};
    use regex::Regex;
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn redacts_secrets_and_reports_unchanged_and_timeout() {
        let redactor = AtuinRedactor(Arc::new(Redactor::new(
            vec![Regex::new(r"hunter\d+").unwrap()],
            BuiltinSecrets::Off,
        )));
        let future = Instant::now() + Duration::from_secs(2);
        assert_eq!(redactor.redact_before("nothing secret here", future), Redacted::Unchanged);
        assert_eq!(
            redactor.redact_before("password is hunter2", future),
            Redacted::Replaced(format!("password is {REDACTED}"))
        );
        // An already-expired deadline must fail closed with `Redacted::TimedOut`.
        let expired = Instant::now();
        assert_eq!(redactor.redact_before("password is hunter2", expired), Redacted::TimedOut);

        // An inactive redactor returns `Unchanged` even if the deadline has already passed.
        let inactive = AtuinRedactor(Arc::new(Redactor::new(Vec::new(), BuiltinSecrets::Off)));
        assert_eq!(inactive.redact_before("plain text", expired), Redacted::Unchanged);
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn capture_replaces_titles_urls_and_text_when_redaction_times_out() {
        struct AlwaysTimesOut;
        impl Redact for AlwaysTimesOut {
            fn redact_before(&self, _: &str, _: Instant) -> Redacted {
                Redacted::TimedOut
            }
        }

        let script = Script {
            active: Some("browser/1"),
            ..Script::new(
                [at(10_000, Event::Deactivated {
                    window: "browser/1",
                })],
                [Page::new("browser/1", "sensitive body")
                    .with_title("sensitive title")
                    .with_url("https://secret.example/path")],
            )
        };
        let mut capture = Capture::new(script, Config::default()).with_redactor(AlwaysTimesOut);
        let mut started = None;
        let mut snapshot = None;
        while let Some(record) = capture.next().await {
            match record {
                Record::SegmentStarted(segment) => started = Some(segment),
                Record::Snapshot(snap) => snapshot = Some(snap),
                _ => {}
            }
        }

        let segment = started.expect("segment started");
        assert_eq!(segment.title, REDACTED);
        assert_eq!(segment.url.as_deref(), Some(REDACTED));
        let SnapshotContent::Changed(content) = snapshot.expect("snapshot").content else {
            panic!("first snapshot is changed");
        };
        let text = render(&content.tree.decode().unwrap(), usize::MAX).text;
        assert_eq!(text, REDACTED);
    }
}
