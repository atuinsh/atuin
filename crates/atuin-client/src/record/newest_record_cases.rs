//! Shared test cases that check which record the small-tag stores show for a key that several
//! hosts wrote.
//!
//! Each store shows the newest decoded record for a key. Records are ordered by timestamp, then
//! by idx, then by id, regardless of the order in which they arrived.

use atuin_domain::record::{
    DecryptedData, Host, HostId, Record, RecordId, RecordIdx, RecordTag, RecordVersion,
};
use uuid::Uuid;

use crate::record::sqlite_store::SqliteStore;
use crate::record::{SkipReason, SkippedRecord};

/// A write to the one key that a case covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyWrite {
    Set(&'static str),
    Delete,
}

#[derive(Debug, Clone, Copy)]
enum Payload {
    Decoded(KeyWrite),
    Skipped,
}

/// One log row of a case, with the record id given as a number so that cases can order ids.
#[derive(Debug, Clone, Copy)]
struct LogRow {
    host: u128,
    idx: RecordIdx,
    timestamp: u64,
    id: u128,
    payload: Payload,
}

const fn set(host: u128, idx: RecordIdx, timestamp: u64, id: u128, value: &'static str) -> LogRow {
    LogRow {
        host,
        idx,
        timestamp,
        id,
        payload: Payload::Decoded(KeyWrite::Set(value)),
    }
}

/// A case of records from several hosts that all write one key.
#[derive(Debug, Clone, Copy)]
pub enum NewestRecordCase {
    /// The record with the lower idx has the higher timestamp, so the timestamp decides.
    TimestampBeatsIdx,
    /// Two records share a timestamp, so the higher idx decides.
    EqualTimestampsFallBackToIdx,
    /// Two records share a timestamp and an idx, so the higher id decides.
    EqualTimestampsAndIdxFallBackToId,
    /// The newest record is skipped, so the older decoded value shows.
    NewestRecordSkipped,
    /// A delete on one host arrives before an older set from another host.
    DeleteBeatsOlderSetThatArrivesLater,
}

/// The order in which a case's records arrive in the store.
#[derive(Debug, Clone, Copy)]
pub enum Arrival {
    AsListed,
    Reversed,
}

impl NewestRecordCase {
    const fn rows(self) -> &'static [LogRow] {
        match self {
            Self::TimestampBeatsIdx => {
                const { &[set(1, 0, 200, 1, "newer"), set(2, 5, 100, 2, "older")] }
            }
            Self::EqualTimestampsFallBackToIdx => {
                const { &[set(1, 0, 100, 2, "lower idx"), set(2, 1, 100, 1, "higher idx")] }
            }
            Self::EqualTimestampsAndIdxFallBackToId => {
                const { &[set(1, 0, 100, 1, "lower id"), set(2, 0, 100, 2, "higher id")] }
            }
            Self::NewestRecordSkipped => {
                const {
                    &[set(1, 0, 100, 1, "decoded"), LogRow {
                        host: 2,
                        idx: 0,
                        timestamp: 200,
                        id: 2,
                        payload: Payload::Skipped,
                    }]
                }
            }
            Self::DeleteBeatsOlderSetThatArrivesLater => {
                const {
                    &[
                        LogRow {
                            host: 1,
                            idx: 0,
                            timestamp: 200,
                            id: 1,
                            payload: Payload::Decoded(KeyWrite::Delete),
                        },
                        set(2, 0, 100, 2, "deleted"),
                    ]
                }
            }
        }
    }

    /// Returns the value that the store should show for the key.
    pub const fn expected(self) -> Option<&'static str> {
        match self {
            Self::TimestampBeatsIdx => Some("newer"),
            Self::EqualTimestampsFallBackToIdx => Some("higher idx"),
            Self::EqualTimestampsAndIdxFallBackToId => Some("higher id"),
            Self::NewestRecordSkipped => Some("decoded"),
            Self::DeleteBeatsOlderSetThatArrivesLater => None,
        }
    }

    /// Stores the case's records under `tag` and `version` in `arrival` order, through the path
    /// that sync uses for downloaded records.
    ///
    /// `encode` serializes each decoded write into the wire format of `tag` and `version`.
    pub async fn store(
        self,
        store: &SqliteStore,
        tag: &RecordTag,
        version: &RecordVersion,
        arrival: Arrival,
        encode: impl Fn(KeyWrite) -> DecryptedData,
    ) {
        let mut rows = self.rows().to_vec();
        if matches!(arrival, Arrival::Reversed) {
            rows.reverse();
        }

        for row in rows {
            let id = RecordId(Uuid::from_u128(row.id));
            let host = HostId(Uuid::from_u128(row.host));
            match row.payload {
                Payload::Decoded(write) => {
                    let record = Record::builder()
                        .id(id)
                        .idx(row.idx)
                        .host(Host::new(host))
                        .timestamp(row.timestamp)
                        .version(version.clone())
                        .tag(tag.clone())
                        .data(encode(write))
                        .build();
                    store.push_synced_small_tag_record(record).await.unwrap();
                }
                Payload::Skipped => {
                    let skipped = SkippedRecord {
                        id,
                        idx: row.idx,
                        host,
                        tag: tag.clone(),
                        timestamp: row.timestamp,
                        version: version.clone(),
                        reason: SkipReason::WrongKey,
                    };
                    store.push_skipped([&skipped]).await.unwrap();
                }
            }
        }
    }
}
