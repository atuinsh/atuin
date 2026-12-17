//! `atuin_threads_list`: recent AI-agent sessions, newest first.

use std::fmt::Write as _;

use atuin_client::settings::{Dialect, Settings};
use atuin_client::time_range::{GivenRange, GivenTime, RangeStart};
use atuin_common::range::Clamped;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use schemars::JsonSchema;
use serde::Deserialize;

use super::caller::{Caller, is_own};
use super::{connect, elsewhere_note, is_subagent, render_session_summary, resolve_cwd};
use crate::commands::session::HarnessArg;
use crate::tools::ToolOutcome;

// Doc comments on the fields are the descriptions the model reads in the tool schema.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AtuinThreadsListToolCall {
    /// Only sessions whose working directory is this path or inside it. Relative paths,
    /// including '.', resolve against the current project directory, so '.' lists the sessions
    /// for this project.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Only sessions from this AI harness. Omit for every harness.
    #[serde(default)]
    pub harness: Option<HarnessArg>,
    /// Only sessions active at or after this time.
    ///
    /// Give an RFC 3339 time, a duration to count back from now such as '2h' or '1d 12h', or a
    /// date such as 'today', 'yesterday', '3 days ago', or '2026-09-01'. A date without a clock
    /// time means the start of that day. Dates are in the user's local time.
    #[serde(default)]
    pub since: Option<String>,
    /// Maximum number of sessions to return, newest first.
    #[serde(default)]
    pub limit: Clamped<u32, 1, 50, 10>,
    /// Include subagent sessions (spawned by another agent session to do part of its work). Off
    /// by default: they are fragments of their parent and usually crowd out the sessions a person
    /// ran. Forks and continuations of a session are always listed, marked with where they came
    /// from.
    #[serde(default)]
    pub include_subagents: bool,
}

impl AtuinThreadsListToolCall {
    pub(crate) async fn execute(&self, settings: &Settings, caller: &Caller<'_>) -> ToolOutcome {
        let tz = TimeZone::system();
        let since = match self.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(since) => {
                let now = Timestamp::now().to_zoned_datetime(tz.clone());
                Some(parse_since(since, &now, settings.dialect)?)
            }
        };
        let mut client = connect(settings).await?;
        let harness = self.harness.map(Into::into);
        let root = resolve_cwd(self.cwd.as_deref())?;
        let limit = self.limit.get() as usize;

        // The whole listing, not just a page: it also identifies the caller's own session, and
        // with a cwd filter, the sessions outside it say whether the project lives elsewhere too.
        // `since` is applied after identifying the caller: filtering first can drop the caller's
        // idle session and leave a parallel agent's as the lone candidate, hiding it. So fetch
        // back to whichever is earlier, the cutoff or what identifying the caller needs.
        let fetch_since = since.map(|since| since.min(caller.active_since()));
        let all = match super::list_sessions(&mut client, harness, fetch_since).await {
            Ok(all) => all,
            Err(e) => return Err(format!("Listing threads failed: {e}")),
        };
        let own = caller.own_in(&all);
        let (mut sessions, elsewhere): (Vec<_>, Vec<_>) = all
            .into_iter()
            .filter(|s| {
                !is_own(s, own.as_ref())
                    && (self.include_subagents || !is_subagent(s))
                    && since.is_none_or(|since| s.updated_at >= since)
            })
            .partition(|s| {
                root.as_deref()
                    .is_none_or(|root| s.cwd.as_deref().is_some_and(|c| c.starts_with(root)))
            });
        let note = root.as_deref().and_then(|root| elsewhere_note(root, &elsewhere, true, false));
        sessions.truncate(limit);

        if sessions.is_empty() {
            let mut scope = root.map_or_else(String::new, |r| format!(" under {}", r.display()));
            if let Some(since) = since {
                let _ = write!(scope, " active since {}", super::timestamp(since, &tz));
            }
            let note = note.map_or_else(String::new, |n| format!(" {n}"));
            return Ok(format!(
                "No captured threads{scope}.{note} Only threads recorded while thread capture was \
                 enabled are available."
            ));
        }

        let mut out = String::new();
        for (index, session) in sessions.iter().enumerate() {
            render_session_summary(&mut out, index + 1, session, &tz);
        }
        if let Some(note) = note {
            let _ = writeln!(out, "\n{note}");
        }
        let _ = write!(out, "\nRead one with atuin_threads_read and its thread id.");
        Ok(out)
    }
}

/// Reads `since` as the start of the listing, or returns the error that the model sees.
fn parse_since(since: &str, now: &ZonedDateTime, dialect: Dialect) -> Result<Timestamp, String> {
    let given = GivenRange {
        start: RangeStart::Given(GivenTime {
            name: "since",
            text: since,
        }),
        end: None,
    };
    dialect
        .parse_range(given, now)
        .map(|range| range.from)
        .map_err(|e| format!("Could not read {e}."))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    fn defaults() {
        let call: AtuinThreadsListToolCall = serde_json::from_value(json!({})).unwrap();
        assert_eq!(call.limit.get(), 10);
        assert!(!call.include_subagents);
        assert!(call.cwd.is_none());
        assert!(call.since.is_none());
    }

    /// The model reads these errors, so each one says what went wrong with `since` and how to
    /// fix the input.
    #[rstest]
    #[case::ago("2h", Ok("2026-11-14T10:00:00Z"))]
    #[case::later_than_now(
        "tomorrow",
        Err(r#"Could not read since "tomorrow": the start of the range is later than now."#)
    )]
    #[case::unrecognized(
        "soon",
        Err(
            r#"Could not read since "soon": give an RFC 3339 time such as '2026-11-14T09:30:00+01:00', a duration to count back from now such as '2h' or '1d 12h', or a date such as 'yesterday' or '3 days ago'."#
        )
    )]
    fn since_is_read_or_explained(#[case] since: &str, #[case] expected: Result<&str, &str>) {
        let now =
            "2026-11-14T12:00:00Z".parse::<Timestamp>().unwrap().to_zoned_datetime(TimeZone::UTC);
        let expected = expected.map(|at| at.parse::<Timestamp>().unwrap()).map_err(str::to_owned);
        assert_eq!(parse_since(since, &now, Dialect::Uk), expected);
    }
}
