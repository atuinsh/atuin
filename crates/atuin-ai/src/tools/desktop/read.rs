//! `atuin_desktop_read`: the text of one snapshot of a captured window, dialog, or notification.

mod changes;

use std::fmt;
use std::num::NonZeroU64;

use atuin_common::time::UnixMillisDisplay;
use atuin_daemon::grpc::desktop_capture::pb::ReadSegmentReply;
use atuin_daemon::{DesktopCaptureClient, SnapshotChoice};
use jiff::tz::TimeZone;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, de};
use uuid::Uuid;

use super::{RpcError, SegmentLine, rendered_with_capacity};

/// The longest text that one read returns, in bytes. A longer text keeps its beginning and end.
pub(super) const MAX_BYTES: NonZeroU64 = NonZeroU64::new(32 * 1024).unwrap();

/// Extra capacity reserved for segment and snapshot metadata around the snapshot text.
const READ_HEADER_OVERHEAD: usize = 256;

/// Which snapshot of a segment to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, JsonSchema)]
#[schemars(with = "String")]
pub(super) enum Snapshot {
    /// The one snapshot that the choice names.
    One(SnapshotChoice),
    /// Every snapshot, each with the lines that changed since the snapshot before it.
    Changes,
}

impl<'de> Deserialize<'de> for Snapshot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SnapshotVisitor;

        impl de::Visitor<'_> for SnapshotVisitor {
            type Value = Snapshot;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter
                    .write_str("a string: \"first\", \"latest\", \"changes\", or a snapshot id")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Self::Value, E> {
                match text {
                    "first" => Ok(Snapshot::One(SnapshotChoice::First)),
                    "latest" => Ok(Snapshot::One(SnapshotChoice::Latest)),
                    "changes" => Ok(Snapshot::Changes),
                    _ => Uuid::try_parse(text)
                        .map(|record| Snapshot::One(SnapshotChoice::Record(record)))
                        .map_err(|_| {
                            E::custom(format_args!(
                                "snapshot must be \"first\", \"latest\", \"changes\", or a \
                                 snapshot id, not {text:?}"
                            ))
                        }),
                }
            }
        }

        deserializer.deserialize_str(SnapshotVisitor)
    }
}

// Doc comments on the fields are the descriptions that the model reads in the tool schema; the
// struct deliberately has none, as it would become the schema's top-level description.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AtuinDesktopReadToolCall {
    /// The UUID of a segment, as atuin_desktop_activity or atuin_desktop_search lists it, or of
    /// one of its snapshots.
    #[schemars(with = "String")]
    id: Uuid,
    /// Which snapshot of the segment to read. Without this argument, a snapshot id reads that
    /// snapshot, and a segment id reads the latest snapshot. "first" is how the window looked
    /// when the segment began. "latest" is how the window looked last. A snapshot UUID from
    /// atuin_desktop_search or an earlier read reads that snapshot. "changes" starts with the
    /// first snapshot's line count and lists each later snapshot whose text changed, marking
    /// removed lines with "-" and added lines with "+" in order. If the output reaches 32 KiB,
    /// "changes" stops and lists the remaining snapshot ids. For example, "changes" shows
    /// toggled options on a settings page that the window no longer shows.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    snapshot: Option<Snapshot>,
}

impl AtuinDesktopReadToolCall {
    pub(super) async fn execute(
        &self,
        mut client: DesktopCaptureClient,
        tz: &TimeZone,
    ) -> Result<String, RpcError> {
        let reply = match self.snapshot {
            None => client.read_by_id(self.id, Some(MAX_BYTES)).await,
            Some(Snapshot::One(choice)) => {
                client.read_snapshot(self.id, choice, Some(MAX_BYTES)).await
            }
            Some(Snapshot::Changes) => return changes::changes(client, self.id, tz).await,
        };
        let reply = reply.map_err(|source| RpcError::Daemon {
            action: "Reading the segment",
            source,
        })?;
        Ok(rendered_with_capacity(
            reply.text.len().saturating_add(READ_HEADER_OVERHEAD),
            ReadText { reply: &reply, tz },
        ))
    }
}

/// The text of a read: the segment's line, the snapshot's id and time, and the snapshot's text.
struct ReadText<'a> {
    reply: &'a ReadSegmentReply,
    tz: &'a TimeZone,
}

impl fmt::Display for ReadText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { reply, tz } = *self;
        if let Some(segment) = &reply.segment {
            writeln!(f, "{}", SegmentLine { segment, tz })?;
        }
        let at = UnixMillisDisplay::ymd_hm(reply.at_ms, tz);
        write!(f, "Snapshot {} taken {at}\n\n{}", reply.record_id, reply.text)?;
        if reply.truncated {
            f.write_str("\n\nThe text was cut to the limit where […] stands.")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    const RECORD: &str = "018f0000-0000-7000-8000-000000000000";

    #[rstest]
    #[case::minimal(json!({"id": RECORD}), Ok(None))]
    #[case::first(
        json!({"id": RECORD, "snapshot": "first"}),
        Ok(Some(Snapshot::One(SnapshotChoice::First)))
    )]
    #[case::latest(
        json!({"id": RECORD, "snapshot": "latest"}),
        Ok(Some(Snapshot::One(SnapshotChoice::Latest)))
    )]
    #[case::changes(json!({"id": RECORD, "snapshot": "changes"}), Ok(Some(Snapshot::Changes)))]
    #[case::a_record(
        json!({"id": RECORD, "snapshot": RECORD}),
        Ok(Some(Snapshot::One(SnapshotChoice::Record(RECORD.parse().unwrap()))))
    )]
    #[case::not_a_snapshot(json!({"id": RECORD, "snapshot": "newest"}), Err("snapshot"))]
    #[case::not_a_string(json!({"id": RECORD, "snapshot": 3}), Err("expected a string"))]
    #[case::unknown_bool_argument(json!({"id": RECORD, "visible_only": true}), Err("visible_only"))]
    #[case::unknown_segment_field(json!({"segment": "s"}), Err("segment"))]
    #[case::no_id(json!({"snapshot": "first"}), Err("id"))]
    #[case::an_id_that_is_not_a_uuid(json!({"id": "segment"}), Err("invalid"))]
    fn arguments_parse(
        #[case] args: serde_json::Value,
        #[case] expected: Result<Option<Snapshot>, &str>,
    ) {
        let parsed = serde_json::from_value::<AtuinDesktopReadToolCall>(args);
        match (parsed, expected) {
            (Ok(call), Ok(snapshot)) => assert_eq!(call.snapshot, snapshot),
            (Err(err), Err(mention)) => assert!(err.to_string().contains(mention), "{err}"),
            (got, expected) => panic!("{got:?} against {expected:?}"),
        }
    }

    #[rstest]
    #[case::whole(false, "")]
    #[case::cut(true, "\n\nThe text was cut to the limit where […] stands.")]
    fn a_read_names_its_snapshot(#[case] truncated: bool, #[case] ending: &str) {
        let reply = ReadSegmentReply {
            at_ms: 1_700_000_000_000,
            text: "the text".to_owned(),
            truncated,
            record_id: "018f0000-0000-7000-8000-000000000001".to_owned(),
            ..ReadSegmentReply::default()
        };
        let text = ReadText {
            reply: &reply,
            tz: &TimeZone::UTC,
        }
        .to_string();
        assert_eq!(
            text,
            format!(
                "Snapshot 018f0000-0000-7000-8000-000000000001 taken 2023-11-14 22:13\n\nthe \
                 text{ending}"
            )
        );
    }
}
