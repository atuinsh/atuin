//! `atuin_desktop_activity`: the windows, dialogs, and notifications of a time range.

use std::fmt;

use atuin_client::settings::{
    GivenEnd, GivenRange, RangeStart, Settings, TimeRange, TimeRangeError,
};
use atuin_daemon::grpc::desktop_capture::pb::{Segment, SegmentKind};
use atuin_daemon::{DesktopCaptureClient, SegmentsFilter};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ZonedDateTime};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Kind, RpcError, SegmentLine, rendered_with_capacity, segment_kinds};

/// The most segments that one reply lists. The newest are kept.
const MAX_SEGMENTS: usize = 200;
/// How far back the listing reaches when `after` is absent.
const DEFAULT_LOOK_BACK: SignedDuration = SignedDuration::from_hours(24);
/// Rough output size per segment line, used to pre-size the response buffer.
const BYTES_PER_SEGMENT: usize = 128;

// Doc comments on the fields are the descriptions that the model reads in the tool schema; the
// struct deliberately has none, as it would become the schema's top-level description.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AtuinDesktopActivityToolCall {
    /// The start of the range: an RFC 3339 time, a duration back from now, or a day. For
    /// example, '2h', '1d 12h', 'today', 'yesterday', or '3 days ago'. A day starts the range at
    /// the day's first moment. Defaults to 24 hours ago.
    #[serde(default)]
    after: Option<String>,
    /// The end of the range, in the same forms as after. The range stops before this time, and a
    /// day stops the range at the day's first moment. For example, after 'yesterday' and before
    /// 'today' cover all of yesterday. Defaults to now.
    #[serde(default)]
    before: Option<String>,
    /// Only the segments of this application, as the listing names it, ignoring case.
    #[serde(default)]
    app: Option<String>,
    /// Only the segments of these kinds. Defaults to active, dialog, and notification, because
    /// background segments are numerous.
    #[serde(default)]
    kinds: Vec<Kind>,
}

/// The kinds that a listing shows when the call doesn't name any.
const DEFAULT_KINDS: [Kind; 3] = [Kind::Active, Kind::Dialog, Kind::Notification];

/// Validated parameters for an `atuin_desktop_activity` daemon call.
pub(super) struct PreparedActivity {
    from_ms: i64,
    to_ms: Option<i64>,
    app: Option<String>,
    /// Segment kinds to request, resolved to [`DEFAULT_KINDS`] when the request omitted them.
    kinds: Vec<SegmentKind>,
}

impl AtuinDesktopActivityToolCall {
    /// Validates the time range and builds the daemon query parameters before any RPC runs.
    pub(super) fn prepare(
        self,
        tz: &TimeZone,
        settings: &Settings,
    ) -> Result<PreparedActivity, String> {
        let now = Timestamp::now().to_zoned_datetime(tz.clone());
        let range = self.range(&now, settings).map_err(|e| format!("Invalid arguments: {e}"))?;
        let kinds = if self.kinds.is_empty() {
            segment_kinds(DEFAULT_KINDS)
        } else {
            segment_kinds(self.kinds)
        };
        Ok(PreparedActivity {
            from_ms: range.from_ms(),
            to_ms: range.to_ms(),
            app: self.app,
            kinds,
        })
    }

    fn range(
        &self,
        now: &ZonedDateTime,
        settings: &Settings,
    ) -> Result<TimeRange, TimeRangeError<'_>> {
        let given = GivenRange {
            after: self.after.as_deref().map_or(
                RangeStart::Default(now.timestamp() - DEFAULT_LOOK_BACK),
                |text| {
                    RangeStart::Given(GivenEnd {
                        name: "after",
                        text,
                    })
                },
            ),
            before: self.before.as_deref().map(|text| GivenEnd {
                name: "before",
                text,
            }),
        };
        settings.dialect.parse_range(given, now)
    }
}

impl PreparedActivity {
    /// Lists the segments. The request copies the arguments because a call that fails over a
    /// dropped connection runs again over a new one.
    pub(super) async fn execute(
        &self,
        mut client: DesktopCaptureClient,
        tz: &TimeZone,
    ) -> Result<String, RpcError> {
        let filter = SegmentsFilter {
            from_ms: self.from_ms,
            to_ms: self.to_ms,
            app: self.app.clone(),
            kinds: self.kinds.clone(),
            limit: Some(cap_with_one_more(MAX_SEGMENTS)),
        };
        // The daemon lists oldest first, as the proto says and its tests pin. One more than the
        // cap tells whether older entries were left out.
        let segments = client
            .list_segments(filter)
            .await
            .map_err(|source| RpcError::Daemon {
                action: "Listing desktop activity",
                source,
            })?
            .segments;
        let shown = segments.len().min(MAX_SEGMENTS);
        Ok(rendered_with_capacity(
            shown.saturating_mul(BYTES_PER_SEGMENT).saturating_add(128),
            Activity {
                segments: &segments,
                tz,
                max_segments: MAX_SEGMENTS,
            },
        ))
    }
}

/// The request limit for a listing of `cap` entries. The extra entry shows whether the listing
/// left out older entries.
fn cap_with_one_more(cap: usize) -> u32 {
    u32::try_from(cap.saturating_add(1)).unwrap_or(u32::MAX)
}

/// The text of the activity listing. The newest segments are kept when the list is longer than
/// `max_segments`.
struct Activity<'a> {
    /// Oldest first.
    segments: &'a [Segment],
    tz: &'a TimeZone,
    max_segments: usize,
}

impl fmt::Display for Activity<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { segments, tz, .. } = *self;
        let omitted = segments.len().saturating_sub(self.max_segments);
        if omitted > 0 {
            f.write_str(
                "Older segments are not shown. Narrow after, before, or app to see them.\n",
            )?;
        }
        for segment in &segments[omitted..] {
            writeln!(f, "{}", SegmentLine { segment, tz })?;
        }
        if segments.is_empty() {
            f.write_str("No segments in this range.\n")?;
        } else {
            f.write_str("\nRead one with atuin_desktop_read and its id.\n")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use atuin_client::settings::Dialect;
    use atuin_daemon::grpc::desktop_capture::pb::SegmentKind;
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    const START_MS: i64 = 1_700_000_000_000;
    const MINUTE_MS: i64 = 60_000;

    fn segment(index: i64) -> Segment {
        Segment {
            id: format!("id-{index}"),
            kind: SegmentKind::Active.into(),
            app: "app".to_owned(),
            title: format!("title {index}"),
            url: None,
            started_ms: START_MS + index * MINUTE_MS,
            ended_ms: None,
            snapshots: 1,
        }
    }

    fn notification(index: i64) -> Segment {
        Segment {
            kind: SegmentKind::Notification.into(),
            ended_ms: Some(START_MS + index * MINUTE_MS),
            ..segment(index)
        }
    }

    fn text(segments: &[Segment], max_segments: usize) -> String {
        Activity {
            segments,
            tz: &TimeZone::UTC,
            max_segments,
        }
        .to_string()
    }

    #[rstest]
    fn nothing_says_so() {
        assert_eq!(text(&[], 10), "No segments in this range.\n");
    }

    #[rstest]
    fn the_newest_segments_are_kept_under_the_cap() {
        let segments: Vec<_> = (0..4).map(segment).collect();
        let out = text(&segments, 2);
        let lines: Vec<_> = out.lines().collect();
        assert_eq!(
            lines[0],
            "Older segments are not shown. Narrow after, before, or app to see them."
        );
        assert!(lines[1].starts_with("id-2 | app | active | \"title 2\""), "{out}");
        assert!(lines[2].starts_with("id-3 "), "{out}");
        assert_eq!(lines.len(), 5, "{out}");
        assert!(out.ends_with("Read one with atuin_desktop_read and its id.\n"));
    }

    #[rstest]
    fn a_notification_is_a_row_of_the_segment_table() {
        let out = text(&[segment(1), notification(2)], 10);

        let lines: Vec<_> = out.lines().collect();
        assert!(lines[0].starts_with("id-1 | app | active | "), "{out}");
        assert!(lines[1].starts_with("id-2 | app | notification | \"title 2\""), "{out}");
        assert!(!out.contains("Notifications:"), "{out}");
    }

    /// A day as `before` stops at the day's start, and an empty or backwards range is refused.
    #[rstest]
    #[case::backwards(Some("1h"), Some("2h"), false)]
    #[case::forwards(Some("2h"), Some("1h"), true)]
    #[case::open_end(Some("2h"), None, true)]
    #[case::words(Some("yesterday"), Some("3 hours ago"), true)]
    #[case::a_whole_day(Some("yesterday"), Some("today"), true)]
    #[case::empty(Some("yesterday"), Some("yesterday"), false)]
    #[case::bad_time(Some("soon"), None, false)]
    #[case::an_end_before_the_default_start(None, Some("3 days ago"), false)]
    #[case::an_end_after_the_default_start(None, Some("3 hours ago"), true)]
    fn ranges(#[case] after: Option<&str>, #[case] before: Option<&str>, #[case] ok: bool) {
        let call = AtuinDesktopActivityToolCall {
            after: after.map(str::to_owned),
            before: before.map(str::to_owned),
            app: None,
            kinds: Vec::new(),
        };
        let mut settings = Settings::utc();
        settings.dialect = Dialect::Uk;
        let now = Timestamp::now().to_zoned_datetime(TimeZone::UTC);
        assert_eq!(call.range(&now, &settings).is_ok(), ok);
    }

    #[rstest]
    #[case::empty(json!({}), true)]
    #[case::everything(
        json!({"after": "2h", "before": "2026-11-14T09:30:00Z", "app": "Settings", "kinds": ["background"]}),
        true
    )]
    #[case::unknown_argument(json!({"since": "2h"}), false)]
    #[case::unknown_background_flag(json!({"include_background": true}), false)]
    #[case::unknown_kind(json!({"kinds": ["window"]}), false)]
    fn arguments_parse(#[case] args: serde_json::Value, #[case] ok: bool) {
        assert_eq!(serde_json::from_value::<AtuinDesktopActivityToolCall>(args).is_ok(), ok);
    }

    #[rstest]
    #[case::defaults(Vec::new(), vec![SegmentKind::Active, SegmentKind::Dialog, SegmentKind::Notification])]
    #[case::explicit(vec![Kind::Background], vec![SegmentKind::Background])]
    fn prepare_resolves_default_kinds_once(
        #[case] input: Vec<Kind>,
        #[case] expected: Vec<SegmentKind>,
    ) {
        let call = AtuinDesktopActivityToolCall {
            after: None,
            before: None,
            app: None,
            kinds: input,
        };
        let prepared = call.prepare(&TimeZone::UTC, &Settings::utc()).unwrap();
        assert_eq!(prepared.kinds, expected);
    }
}
