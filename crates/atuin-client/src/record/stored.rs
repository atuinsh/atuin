//! Log rows of `store.db`, paired with the payloads that the tag tables store for them.

use std::collections::HashMap;
use std::ops::RangeInclusive;

use atuin_common::db;
use atuin_domain::record::{RecordId, RecordIdx, RecordSeriesKey};
use easy_cast::Conv;
use eyre::{Result, eyre};
use sqlx::sqlite::{SqlitePool, SqliteRow};
use sqlx::{FromRow, Row as _};
use thiserror::Error;

use super::SkipReason;
use super::sqlite_store::{RecordMeta, record_ids_json_sql, series_sql};

/// The payload state of a log row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredState<P> {
    /// The tag table holds the decoded payload.
    Decoded(P),
    /// The record is a payloadless log row that sync skipped for this reason.
    Skipped(SkipReason),
    /// The record is from an earlier Atuin version, and the legacy migration hasn't decoded the
    /// record yet.
    Pending,
}

/// Reports that the legacy migration hasn't decoded a record yet, so the record's payload can't
/// be read.
#[derive(Debug, Error)]
#[error("record {} of an earlier Atuin version isn't migrated yet", .id.0)]
pub struct PendingRecordError {
    id: RecordId,
}

/// A log row with its payload state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRecord<P> {
    pub meta: RecordMeta,
    pub state: StoredState<P>,
}

/// A log row whose decoded payload, if any, hasn't been loaded from its tag table yet.
pub type RawStoreRow = StoredRecord<()>;

impl<P> StoredRecord<P> {
    /// Returns the index of this record within its series.
    #[cfg(any(test, feature = "sync"))]
    #[must_use]
    pub const fn idx(&self) -> RecordIdx {
        self.meta.idx
    }

    /// Returns whether this record is a payloadless skipped log row.
    #[must_use]
    pub const fn is_skipped(&self) -> bool {
        matches!(self.state, StoredState::Skipped(_))
    }

    /// Returns the decoded payload of this record.
    ///
    /// Returns `Ok(None)` for a skipped record, which has no payload, and an error for a pending
    /// record.
    #[cfg_attr(not(feature = "sync"), allow(dead_code))]
    pub fn payload(&self) -> Result<Option<&P>, PendingRecordError> {
        match &self.state {
            StoredState::Decoded(payload) => Ok(Some(payload)),
            StoredState::Skipped(_) => Ok(None),
            StoredState::Pending => Err(PendingRecordError { id: self.meta.id }),
        }
    }

    /// Builds the upload of this record by passing the decoded payload to `encode`.
    ///
    /// Returns `Ok(None)` for a skipped record, which has nothing to upload. Returns an error for a
    /// pending record, because an upload that left the record out would leave a hole in the
    /// record's series.
    pub fn into_upload<U, E: From<PendingRecordError>>(
        self,
        encode: impl FnOnce(RecordMeta, P) -> Result<Option<U>, E>,
    ) -> Result<Option<U>, E> {
        match self.state {
            StoredState::Decoded(payload) => encode(self.meta, payload),
            StoredState::Skipped(_) => Ok(None),
            StoredState::Pending => Err(PendingRecordError { id: self.meta.id }.into()),
        }
    }
}

impl RawStoreRow {
    /// Returns whether the tag table holds this record's decoded payload.
    #[must_use]
    pub const fn is_decoded(&self) -> bool {
        matches!(self.state, StoredState::Decoded(()))
    }

    /// Pairs this row with its decoded payload, which `load` produces if the tag table holds one.
    pub fn hydrate<P, E>(
        self,
        load: impl FnOnce(&RecordMeta) -> Result<P, E>,
    ) -> Result<StoredRecord<P>, E> {
        let state = match self.state {
            StoredState::Decoded(()) => StoredState::Decoded(load(&self.meta)?),
            StoredState::Skipped(reason) => StoredState::Skipped(reason),
            StoredState::Pending => StoredState::Pending,
        };
        Ok(StoredRecord {
            meta: self.meta,
            state,
        })
    }
}

impl<'r> FromRow<'r, SqliteRow> for RawStoreRow {
    fn from_row(row: &'r SqliteRow) -> sqlx::Result<Self> {
        let meta = RecordMeta::from_row(row)?;
        let skipped: Option<&str> = row.try_get("skipped")?;
        let state = if let Some(reason) = skipped {
            StoredState::Skipped(reason.parse().unwrap_or_else(|_| {
                warn!(
                    reason,
                    id = %meta.id.0,
                    "unrecognized skip reason in store row; treating as corrupt"
                );
                SkipReason::Corrupt
            }))
        } else if row.try_get("pending")? {
            StoredState::Pending
        } else {
            StoredState::Decoded(())
        };
        Ok(Self { meta, state })
    }
}

/// Returns the ids of the `rows` whose decoded payloads live in their tag tables.
pub fn decoded_ids(rows: &[RawStoreRow]) -> impl Iterator<Item = RecordId> + '_ {
    rows.iter().filter(|row| row.is_decoded()).map(|row| row.meta.id)
}

/// Pairs each of `rows` with its payload from `decoded`, which `wrap` converts.
///
/// Returns an error if `decoded` lacks the payload of a decoded row.
pub fn hydrate_page<T, P>(
    rows: Vec<RawStoreRow>,
    mut decoded: HashMap<RecordId, T>,
    mut wrap: impl FnMut(T) -> P,
) -> Result<Vec<StoredRecord<P>>> {
    rows.into_iter()
        .map(|row| {
            row.hydrate(|meta| {
                decoded.remove(&meta.id).map(&mut wrap).ok_or_else(|| {
                    eyre!("missing decoded {} payload for record {}", meta.tag.as_str(), meta.id.0)
                })
            })
        })
        .collect()
}

/// Selects the columns of [`RawStoreRow`] for the log rows that `$condition` selects.
macro_rules! select_raw_store_rows {
    ($condition:expr) => {
        concat!(
            "select ",
            $crate::record::sqlite_store::store_meta_columns!(),
            ", s.skipped, p.record_id is not null as pending
             from store s
             left join legacy_store_payloads p on p.record_id = s.id
             where ",
            $condition
        )
    };
}

/// Loads up to `limit` log rows in `series` whose index falls within `range`, ordered by
/// ascending index.
pub async fn page_rows(
    pool: &SqlitePool,
    series: &RecordSeriesKey,
    range: RangeInclusive<RecordIdx>,
    limit: u64,
) -> sqlx::Result<Vec<RawStoreRow>> {
    if range.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }

    db::query_as(select_raw_store_rows!(concat!(
        series_sql!("s", "?1", "?2"),
        " and s.idx >= ?3 and s.idx <= ?4
         order by s.idx asc
         limit ?5"
    )))
    .bind(series.host_id.0.as_bytes().as_slice())
    .bind(series.tag.as_str())
    .bind(i64::conv(*range.start()))
    .bind(i64::conv(*range.end()))
    .bind(i64::conv(limit))
    .fetch_all(pool)
    .await
}

/// Loads the log row of the record `id`, if `store` holds one.
#[cfg(test)]
pub async fn get_row(pool: &SqlitePool, id: RecordId) -> sqlx::Result<Option<RawStoreRow>> {
    db::query_as(select_raw_store_rows!("s.id = ?1"))
        .bind(id.0.as_bytes().as_slice())
        .fetch_optional(pool)
        .await
}

/// Loads the log rows of the records whose ids `ids_json` lists, in no particular order.
///
/// `ids_json` is an array of ids that
/// [`encode_record_ids_json`](super::sqlite_store::encode_record_ids_json) encoded.
#[cfg_attr(not(feature = "ai"), allow(dead_code))]
pub async fn rows_by_ids(pool: &SqlitePool, ids_json: &str) -> sqlx::Result<Vec<RawStoreRow>> {
    db::query_as(select_raw_store_rows!(concat!("s.id in ", record_ids_json_sql!("?1"))))
        .bind(ids_json)
        .fetch_all(pool)
        .await
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use atuin_common::encryption::paseto_v4::EncryptedData;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::{HostId, RecordId, RecordTag, RecordVersion};
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{PendingRecordError, RawStoreRow, StoredRecord, StoredState, hydrate_page};
    use crate::record::SkipReason;
    use crate::record::sqlite_store::RecordMeta;

    fn row(idx: u64, state: StoredState<()>) -> RawStoreRow {
        StoredRecord {
            meta: RecordMeta {
                id: RecordId(uuid_v7()),
                idx,
                host: HostId(uuid_v7()),
                tag: RecordTag::Kv,
                timestamp: idx,
                version: RecordVersion::V1,
            },
            state,
        }
    }

    #[rstest]
    fn hydrate_page_pairs_decoded_rows_with_their_payloads() {
        let rows = vec![
            row(0, StoredState::Decoded(())),
            row(1, StoredState::Skipped(SkipReason::WrongKey)),
            row(2, StoredState::Pending),
        ];
        let decoded = HashMap::from([(rows[0].meta.id, "payload")]);

        let page = hydrate_page(rows, decoded, str::len).unwrap();

        let states: Vec<_> = page.into_iter().map(|record| record.state).collect();
        assert_eq!(states, vec![
            StoredState::Decoded(7),
            StoredState::Skipped(SkipReason::WrongKey),
            StoredState::Pending,
        ]);
    }

    #[rstest]
    fn hydrate_page_fails_if_a_decoded_payload_is_missing() {
        let rows = vec![row(0, StoredState::Decoded(()))];

        let result = hydrate_page(rows, HashMap::<RecordId, ()>::new(), |()| ());

        assert!(result.is_err());
    }

    /// The error of a record that [`StoredRecord::into_upload`] refused.
    #[derive(Debug, PartialEq, Eq)]
    struct Refused;

    impl From<PendingRecordError> for Refused {
        fn from(_: PendingRecordError) -> Self {
            Self
        }
    }

    #[rstest]
    #[case::decoded(StoredState::Decoded(()), Ok(Some("encoded".to_owned())))]
    #[case::skipped(StoredState::Skipped(SkipReason::Corrupt), Ok(None))]
    #[case::pending(StoredState::Pending, Err(Refused))]
    fn into_upload_encodes_decoded_rows_and_refuses_pending_rows(
        #[case] state: StoredState<()>,
        #[case] expected_raw: Result<Option<String>, Refused>,
    ) {
        let record = row(0, state);
        let id = record.meta.id;

        let uploaded = record.into_upload(|meta, ()| {
            Ok(Some(meta.into_record(EncryptedData {
                raw: "encoded".to_owned(),
                cek: String::new(),
            })))
        });

        if let Ok(Some(uploaded)) = &uploaded {
            assert_eq!(uploaded.id, id);
        }
        assert_eq!(
            uploaded.map(|uploaded| uploaded.map(|uploaded| uploaded.data.raw)),
            expected_raw
        );
    }
}
