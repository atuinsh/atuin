//! `atuin_desktop_search`: full-text search over captured windows, dialogs, and notifications.

use std::fmt;
use std::num::NonZeroU32;

use atuin_client::settings::Settings;
use atuin_client::time_range::{GivenRange, GivenTime, RangeStart, TimeRange, TimeRangeError};
use atuin_common::range::Clamped;
use atuin_common::string::{NonBlankString, OneLine};
use atuin_common::time::UnixMillisDisplay;
use atuin_daemon::grpc::desktop_capture::SNIPPET_CHARS;
use atuin_daemon::grpc::desktop_capture::pb::{SearchHit, SegmentKind};
use atuin_daemon::{DesktopCaptureClient, SearchQuery};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Field, Kind, RpcError, rendered_with_capacity, segment_kinds};

/// Rough output size per search hit, used to pre-size the response buffer.
const BYTES_PER_HIT: usize = 256;

// Doc comments on the fields are the descriptions that the model reads in the tool schema; the
// struct deliberately has none, as it would become the schema's top-level description.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AtuinDesktopSearchToolCall {
    /// What to look for. Every word must appear in the text, application, or title of a captured
    /// segment, ignoring case. Windows, dialogs, notifications, and background segments are all
    /// searched.
    ///
    /// Use two or three distinctive words that the segment would hold. For example, "migration
    /// deadline".
    query: NonBlankString,
    /// Maximum number of segments to return, best match first. Each segment appears once, with
    /// its best matching snapshot.
    #[serde(default)]
    limit: Clamped<u32, 1, 100, 20>,
    /// Only the segments that ended at this time or later, or are still open. Defaults to the
    /// oldest capture.
    ///
    /// The time is an RFC 3339 time, a duration back from now, or a day. For example, '2h',
    /// '1d 12h', 'today', 'yesterday', or '3 days ago'. A day stands for the day's first moment.
    #[serde(default)]
    after: Option<String>,
    /// Only the segments that started before this time, in the same forms as after. A day stands
    /// for the day's first moment. For example, after 'yesterday' and before 'today' cover all of
    /// yesterday. Defaults to now.
    #[serde(default)]
    before: Option<String>,
    /// Only the segments of this application, as atuin_desktop_activity names it, ignoring case.
    #[serde(default)]
    app: Option<String>,
    /// Only the segments of these kinds. Defaults to every kind.
    #[serde(default)]
    kinds: Vec<Kind>,
}

/// Validated parameters for an `atuin_desktop_search` daemon call.
pub(super) struct PreparedSearch {
    query: String,
    limit: Option<NonZeroU32>,
    app: Option<String>,
    kinds: Vec<SegmentKind>,
    from_ms: i64,
    to_ms: Option<i64>,
}

impl AtuinDesktopSearchToolCall {
    /// Validates the time range and builds the daemon query parameters before any RPC runs.
    pub(super) fn prepare(
        self,
        tz: &TimeZone,
        settings: &Settings,
    ) -> Result<PreparedSearch, String> {
        let now = Timestamp::now().to_zoned_datetime(tz.clone());
        let range = self.range(&now, settings).map_err(|e| format!("Invalid arguments: {e}"))?;
        Ok(PreparedSearch {
            query: self.query.into_inner(),
            limit: NonZeroU32::new(self.limit.get()),
            app: self.app,
            kinds: segment_kinds(self.kinds),
            from_ms: range.from_ms(),
            to_ms: range.to_ms(),
        })
    }

    fn range(&self, now: &ZonedDateTime, settings: &Settings) -> Result<TimeRange, TimeRangeError> {
        let given = GivenRange {
            start: self.after.as_deref().map_or(
                RangeStart::Default(Timestamp::UNIX_EPOCH),
                |text| {
                    RangeStart::Given(GivenTime {
                        name: "after",
                        text,
                    })
                },
            ),
            end: self.before.as_deref().map(|text| GivenTime {
                name: "before",
                text,
            }),
        };
        settings.dialect.parse_range(given, now)
    }
}

impl PreparedSearch {
    /// Runs the search. The query copies the arguments because a call that fails over a dropped
    /// connection runs again over a new one.
    pub(super) async fn execute(
        &self,
        mut client: DesktopCaptureClient,
        tz: &TimeZone,
    ) -> Result<String, RpcError> {
        let query = SearchQuery {
            query: self.query.clone(),
            limit: self.limit,
            app: self.app.clone(),
            kinds: self.kinds.clone(),
            from_ms: self.from_ms,
            to_ms: self.to_ms,
        };
        let reply = client.search(query).await.map_err(|source| RpcError::Daemon {
            action: "Searching desktop capture",
            source,
        })?;
        Ok(rendered_with_capacity(
            reply.hits.len().saturating_mul(BYTES_PER_HIT).saturating_add(128),
            Hits {
                hits: &reply.hits,
                tz,
            },
        ))
    }
}

/// The text of the hits of a search: for each hit, the segment and snapshot to read, and a
/// snippet.
struct Hits<'a> {
    hits: &'a [SearchHit],
    tz: &'a TimeZone,
}

impl fmt::Display for Hits<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.hits.is_empty() {
            return f.write_str("No captured window, dialog, or notification matches.");
        }
        for hit in self.hits {
            let at = UnixMillisDisplay::ymd_hm(hit.at_ms, self.tz);
            let snippet = OneLine {
                text: &hit.snippet,
                max_chars: SNIPPET_CHARS,
            };
            writeln!(
                f,
                "{} | {} | {} | \"{}\" | snapshot {} at {at}\n    {snippet}",
                hit.segment,
                hit.app,
                hit.kind().name(),
                Field(&hit.title),
                hit.record_id
            )?;
        }
        f.write_str(
            "\nTo read the text that matched, call atuin_desktop_read with the segment id as id \
             and the snapshot id as snapshot.",
        )
    }
}

#[cfg(test)]
mod tests {
    use atuin_daemon::grpc::desktop_capture::pb::SegmentKind;
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    fn a_hit_names_its_segment_and_snapshot() {
        let hit = SearchHit {
            segment: "018f0000-0000-7000-8000-000000000001".to_owned(),
            app: "Firefox".to_owned(),
            title: "Docs".to_owned(),
            snippet: "the  migration\ndeadline".to_owned(),
            record_id: "018f0000-0000-7000-8000-000000000002".to_owned(),
            at_ms: 1_700_000_000_000,
            kind: SegmentKind::Dialog.into(),
        };
        let text = Hits {
            hits: &[hit],
            tz: &TimeZone::UTC,
        }
        .to_string();
        assert_eq!(
            text,
            "018f0000-0000-7000-8000-000000000001 | Firefox | dialog | \"Docs\" | snapshot \
             018f0000-0000-7000-8000-000000000002 at 2023-11-14 22:13\n    the migration \
             deadline\n\nTo read the text that matched, call atuin_desktop_read with the segment \
             id as id and the snapshot id as snapshot."
        );
    }

    /// A page chooses its own title, so a hit shows only the start of a long one.
    #[rstest]
    fn a_hit_cuts_a_long_title() {
        let hit = SearchHit {
            title: "t".repeat(10_000),
            ..SearchHit::default()
        };
        let text = Hits {
            hits: &[hit],
            tz: &TimeZone::UTC,
        }
        .to_string();
        let title = format!(" | \"{}…\" | ", "t".repeat(crate::tools::desktop::MAX_FIELD_CHARS));
        assert!(text.contains(&title), "{text}");
    }

    /// An absent `after` reaches back to the oldest capture, and an absent `before` is now. An
    /// empty or backwards range is refused.
    #[rstest]
    #[case::open(None, None, Ok(Bounds { from_ms: 0, to_ms: None }))]
    #[case::closed(
        Some("2026-11-14T09:30:00Z"),
        Some("2026-11-14T10:30:00Z"),
        Ok(Bounds { from_ms: 1_794_648_600_000, to_ms: Some(1_794_652_200_000) })
    )]
    #[case::backwards(Some("1h"), Some("2h"), Err(()))]
    #[case::empty(Some("2026-11-14T09:30:00Z"), Some("2026-11-14T09:30:00Z"), Err(()))]
    #[case::bad_time(None, Some("soon"), Err(()))]
    fn ranges(
        #[case] after: Option<&str>,
        #[case] before: Option<&str>,
        #[case] expected: Result<Bounds, ()>,
    ) {
        let call = AtuinDesktopSearchToolCall {
            query: NonBlankString::new("x".to_owned()).unwrap(),
            limit: Clamped::default(),
            after: after.map(str::to_owned),
            before: before.map(str::to_owned),
            app: None,
            kinds: Vec::new(),
        };
        let now = Timestamp::now().to_zoned_datetime(TimeZone::UTC);
        let range = call.range(&now, &Settings::utc()).map(|range| Bounds {
            from_ms: range.from_ms(),
            to_ms: range.to_ms(),
        });
        assert_eq!(range.map_err(|_| ()), expected);
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Bounds {
        from_ms: i64,
        to_ms: Option<i64>,
    }

    #[rstest]
    #[case::words(json!({"query": "migration deadline"}), Some(20))]
    #[case::limit(json!({"query": "x", "limit": 5}), Some(5))]
    #[case::capped(json!({"query": "x", "limit": 500}), Some(100))]
    #[case::no_query(json!({"limit": 5}), None)]
    #[case::blank_query(json!({"query": "  "}), None)]
    #[case::filters(
        json!({"query": "x", "after": "2h", "before": "1h", "app": "kate", "kinds": ["active", "dialog"]}),
        Some(20)
    )]
    #[case::unknown_kind(json!({"query": "x", "kinds": ["window"]}), None)]
    fn arguments_parse(#[case] args: serde_json::Value, #[case] limit: Option<u32>) {
        let call = serde_json::from_value::<AtuinDesktopSearchToolCall>(args).ok();
        assert_eq!(call.map(|call| call.limit.get()), limit);
    }

    #[rstest]
    fn no_hits_say_so() {
        let text = Hits {
            hits: &[],
            tz: &TimeZone::UTC,
        };
        assert_eq!(text.to_string(), "No captured window, dialog, or notification matches.");
    }
}
