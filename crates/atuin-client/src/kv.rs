//! Key-value record wire codec and unencrypted local store backed by `store.db`.

use std::collections::HashMap;
use std::pin::pin;

use atuin_common::db;
use atuin_domain::record::{DecryptedData, HostId, RecordId, RecordTag, RecordVersion};
use eyre::{Result, bail, ensure};
use futures::TryStreamExt as _;
use rmp::{decode, encode};
use sqlx::Row as _;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use typed_builder::TypedBuilder;

use crate::record::decode_error;
use crate::record::sqlite_store::{SqliteStore, encode_record_ids_json, record_ids_json_sql};

/// Maximum byte length allowed for a key-value entry's value.
pub const KV_VAL_MAX_LEN: usize = 100 * 1024;

/// A materialized key-value entry stored under a namespace.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct KvEntry {
    pub namespace: String,
    pub key: String,
    pub value: String,
}

/// A single key-value mutation record carried over the sync protocol.
#[derive(Debug, Clone, PartialEq, Eq, TypedBuilder)]
pub struct KvRecord {
    pub namespace: String,
    pub key: String,
    pub value: Option<String>,
}

impl KvRecord {
    /// Serializes this record using the `v1` wire format.
    pub fn serialize(&self) -> Result<DecryptedData> {
        self.serialize_for_version(&RecordVersion::V1)
    }

    /// Serializes this record using the exact wire layout of `version`.
    ///
    /// Returns an error if `version` is unsupported or if `version` is `v0` and `self.value` is
    /// `None`.
    pub fn serialize_for_version(&self, version: &RecordVersion) -> Result<DecryptedData> {
        let capacity =
            16 + self.namespace.len() + self.key.len() + self.value.as_ref().map_or(0, String::len);
        let mut output = Vec::with_capacity(capacity);

        match version {
            RecordVersion::V0 => {
                let Some(value) = &self.value else {
                    bail!("v0 kv record requires a value");
                };
                encode::write_array_len(&mut output, 3)?;
                encode::write_str(&mut output, &self.namespace)?;
                encode::write_str(&mut output, &self.key)?;
                encode::write_str(&mut output, value)?;
            }
            RecordVersion::V1 => {
                // `v1` always writes an array header of length 4 and omits the 4th element when
                // `value` is `None`.
                encode::write_array_len(&mut output, 4)?;
                encode::write_str(&mut output, &self.namespace)?;
                encode::write_str(&mut output, &self.key)?;
                encode::write_bool(&mut output, self.value.is_some())?;
                if let Some(value) = &self.value {
                    encode::write_str(&mut output, value)?;
                }
            }
            other => {
                bail!("unknown kv record version {other:?}");
            }
        }

        Ok(DecryptedData(output))
    }

    /// Deserializes a key-value record from plaintext wire bytes encoded under `version`.
    pub fn deserialize(data: &DecryptedData, version: &RecordVersion) -> Result<Self> {
        match version {
            RecordVersion::V0 => {
                let mut bytes = decode::Bytes::new(&data.0);
                let nfields = decode::read_array_len(&mut bytes).map_err(decode_error)?;
                ensure!(nfields == 3, "unexpected entry count in v0 kv record: {nfields}");

                let remaining = bytes.remaining_slice();
                let (namespace, remaining) =
                    decode::read_str_from_slice(remaining).map_err(decode_error)?;
                let (key, remaining) =
                    decode::read_str_from_slice(remaining).map_err(decode_error)?;
                let (value, remaining) =
                    decode::read_str_from_slice(remaining).map_err(decode_error)?;

                ensure!(remaining.is_empty(), "trailing bytes in encoded v0 kv record");

                Ok(Self {
                    namespace: namespace.to_owned(),
                    key: key.to_owned(),
                    value: Some(value.to_owned()),
                })
            }
            RecordVersion::V1 => {
                let mut bytes = decode::Bytes::new(&data.0);
                let nfields = decode::read_array_len(&mut bytes).map_err(decode_error)?;
                ensure!(nfields == 4, "unexpected entry count in v1 kv record: {nfields}");

                let remaining = bytes.remaining_slice();
                let (namespace, remaining) =
                    decode::read_str_from_slice(remaining).map_err(decode_error)?;
                let (key, mut remaining) =
                    decode::read_str_from_slice(remaining).map_err(decode_error)?;
                let has_value = decode::read_bool(&mut remaining).map_err(decode_error)?;

                let (value, remaining) = if has_value {
                    let (value, remaining) =
                        decode::read_str_from_slice(remaining).map_err(decode_error)?;
                    (Some(value.to_owned()), remaining)
                } else {
                    (None, remaining)
                };

                ensure!(remaining.is_empty(), "trailing bytes in encoded v1 kv record");

                Ok(Self {
                    namespace: namespace.to_owned(),
                    key: key.to_owned(),
                    value,
                })
            }
            other => {
                bail!("unknown kv record version {other:?}");
            }
        }
    }
}

/// Inserts a decoded key-value operation into `kv_ops` inside `tx`.
async fn insert_op_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
    namespace: &str,
    key: &str,
    value: Option<&str>,
) -> Result<()> {
    db::query(
        "insert or ignore into kv_ops (record_id, namespace, key, value)
         values (?1, ?2, ?3, ?4)",
    )
    .bind(record_id.0.as_bytes().as_slice())
    .bind(namespace)
    .bind(key)
    .bind(value)
    .execute(&mut **tx)
    .await?;

    Ok(())
}

/// Inserts a decoded [`KvRecord`] into `kv_ops` inside `tx`.
pub(crate) async fn insert_record_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
    record: &KvRecord,
) -> Result<()> {
    insert_op_in_tx(tx, record_id, &record.namespace, &record.key, record.value.as_deref()).await
}

struct KeyedKvOpRow {
    record_id: RecordId,
    record: KvRecord,
}

impl<'r> sqlx::FromRow<'r, SqliteRow> for KeyedKvOpRow {
    fn from_row(row: &'r SqliteRow) -> sqlx::Result<Self> {
        Ok(Self {
            record_id: RecordId(row.try_get("record_id")?),
            record: KvRecord {
                namespace: row.try_get("namespace")?,
                key: row.try_get("key")?,
                value: row.try_get("value")?,
            },
        })
    }
}

/// Loads decoded key-value records for the requested `ids` from `kv_ops`.
#[cfg_attr(not(feature = "sync"), allow(dead_code))]
pub(crate) async fn load_records_by_ids(
    pool: &SqlitePool,
    ids: impl IntoIterator<Item = RecordId>,
) -> Result<HashMap<RecordId, KvRecord>> {
    let Some(encoded) = encode_record_ids_json(ids) else {
        return Ok(HashMap::new());
    };

    let mut rows = pin!(
        db::query_as::<_, KeyedKvOpRow>(concat!(
            "select record_id, namespace, key, value
             from kv_ops
             where record_id in ",
            record_ids_json_sql!("?1")
        ))
        .bind(encoded.json)
        .fetch(pool)
    );
    let mut records = HashMap::with_capacity(encoded.count);
    while let Some(row) = rows.try_next().await? {
        records.insert(row.record_id, row.record);
    }

    Ok(records)
}

/// Store for reading and appending key-value entries in `store.db`.
#[derive(Debug, Clone)]
pub struct KvStore {
    store: SqliteStore,
    host_id: HostId,
}

impl KvStore {
    /// Creates a key-value store backed by `store` for local writes attributed to `host_id`.
    #[must_use]
    pub const fn new(store: SqliteStore, host_id: HostId) -> Self {
        Self { store, host_id }
    }

    /// Sets `key` in `namespace` to `value`.
    pub async fn set(&self, namespace: &str, key: &str, value: &str) -> Result<()> {
        self.append(namespace, [key], Some(value)).await
    }

    /// Deletes every key in `keys` from `namespace`.
    pub async fn delete(
        &self,
        namespace: &str,
        keys: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<()> {
        self.append(namespace, keys, None).await
    }

    /// Appends one record for each key in `keys` that sets the key in `namespace` to `value`, or
    /// deletes the key if `value` is `None`.
    async fn append(
        &self,
        namespace: &str,
        keys: impl IntoIterator<Item = impl AsRef<str>>,
        value: Option<&str>,
    ) -> Result<()> {
        let mut keys = keys.into_iter().peekable();
        if keys.peek().is_none() {
            return Ok(());
        }

        let mut append =
            self.store.begin_local_append(self.host_id, &RecordTag::Kv, &RecordVersion::V1).await?;
        for key in keys {
            let appended = append.append().await?;
            insert_op_in_tx(appended.tx, appended.id, namespace, key.as_ref(), value).await?;
        }
        append.commit().await
    }

    /// Returns the latest active value stored for `key` in `namespace`, if one exists.
    pub async fn get(&self, namespace: &str, key: &str) -> Result<Option<String>> {
        let value: Option<Option<String>> = db::query_scalar(
            "select k.value
             from kv_ops k
             join store s on s.id = k.record_id
             where k.namespace = ?1 and k.key = ?2 and s.skipped is null
             order by s.timestamp desc, s.idx desc, s.id desc
             limit 1",
        )
        .bind(namespace)
        .bind(key)
        .fetch_optional(self.store.sqlite().pool())
        .await?;

        Ok(value.flatten())
    }

    /// Returns all active key-value entries, filtered to `namespace` if `namespace` is `Some`.
    pub async fn list(&self, namespace: Option<&str>) -> Result<Vec<KvEntry>> {
        // The two queries differ only in their filter, because `(?1 is null or k.namespace = ?1)`
        // would keep SQLite from searching `idx_kv_ops_ns_key` by namespace.
        macro_rules! list_sql {
            ($filter:literal) => {
                concat!(
                    "select namespace, key, value
                     from (
                         select
                             k.namespace,
                             k.key,
                             k.value,
                             row_number() over (
                                 partition by k.namespace, k.key
                                 order by s.timestamp desc, s.idx desc, s.id desc
                             ) as rn
                         from kv_ops k
                         join store s on s.id = k.record_id
                         where ",
                    $filter,
                    " s.skipped is null
                     )
                     where rn = 1 and value is not null
                     order by namespace asc, key asc"
                )
            };
        }

        let query = match namespace {
            Some(namespace) => {
                db::query_as::<_, KvEntry>(list_sql!("k.namespace = ?1 and")).bind(namespace)
            }
            None => db::query_as::<_, KvEntry>(list_sql!("")),
        };

        Ok(query.fetch_all(self.store.sqlite().pool()).await?)
    }

    /// Returns the number of skipped key-value records currently stored in `store.db`.
    pub async fn skipped_count(&self) -> Result<u64> {
        self.store.skipped_count_for_tag(&RecordTag::Kv).await
    }
}

#[cfg(test)]
mod tests {
    use atuin_common::db;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::{DecryptedData, HostId, RecordId, RecordTag, RecordVersion};
    use pretty_assertions::assert_eq;
    use proptest::prelude::*;
    use rstest::{fixture, rstest};

    use super::{KvEntry, KvRecord, KvStore, insert_op_in_tx};
    use crate::record::newest_record_cases::{Arrival, KeyWrite, NewestRecordCase};
    use crate::record::sqlite_store::{SqliteStore, series_sql};
    use crate::record::{SkipReason, SkippedRecord};
    use crate::settings::test_local_timeout;

    #[fixture]
    async fn sqlite_store() -> SqliteStore {
        SqliteStore::in_memory(test_local_timeout()).await.unwrap()
    }

    async fn read_kv_op(store: &SqliteStore, record_id: RecordId) -> KvRecord {
        #[derive(sqlx::FromRow)]
        struct KvOpRow {
            namespace: String,
            key: String,
            value: Option<String>,
        }

        let row: KvOpRow =
            db::query_as("select namespace, key, value from kv_ops where record_id = ?1")
                .bind(record_id.0.as_bytes().as_slice())
                .fetch_one(store.sqlite().pool())
                .await
                .unwrap();

        KvRecord {
            namespace: row.namespace,
            key: row.key,
            value: row.value,
        }
    }

    #[rstest]
    #[case::v1_some(
        RecordVersion::V1,
        Some("baz".to_owned()),
        &[0x94, 0xa3, b'f', b'o', b'o', 0xa3, b'b', b'a', b'r', 0xc3, 0xa3, b'b', b'a', b'z'],
    )]
    #[case::v1_none(
        RecordVersion::V1,
        None,
        &[0x94, 0xa3, b'f', b'o', b'o', 0xa3, b'b', b'a', b'r', 0xc2],
    )]
    #[case::v0_some(
        RecordVersion::V0,
        Some("baz".to_owned()),
        &[0x93, 0xa3, b'f', b'o', b'o', 0xa3, b'b', b'a', b'r', 0xa3, b'b', b'a', b'z'],
    )]
    fn wire_format_matches_snapshot(
        #[case] version: RecordVersion,
        #[case] value: Option<String>,
        #[case] snapshot: &[u8],
    ) {
        let kv = KvRecord {
            namespace: "foo".to_owned(),
            key: "bar".to_owned(),
            value,
        };

        let encoded = kv.serialize_for_version(&version).unwrap();
        assert_eq!(encoded.0.as_slice(), snapshot);

        if version == RecordVersion::V1 {
            assert_eq!(kv.serialize().unwrap().0.as_slice(), snapshot);
        }

        let decoded = KvRecord::deserialize(&DecryptedData(snapshot.to_vec()), &version).unwrap();
        assert_eq!(decoded, kv);
    }

    #[rstest]
    fn serialize_for_v0_rejects_missing_value() {
        let kv = KvRecord {
            namespace: "foo".to_owned(),
            key: "bar".to_owned(),
            value: None,
        };

        assert!(kv.serialize_for_version(&RecordVersion::V0).is_err());
    }

    #[rstest]
    fn unknown_version_fails_serialize_and_deserialize() {
        let kv = KvRecord {
            namespace: "foo".to_owned(),
            key: "bar".to_owned(),
            value: Some("baz".to_owned()),
        };

        assert!(kv.serialize_for_version(&RecordVersion::V2).is_err());
        let encoded = kv.serialize().unwrap();
        assert!(KvRecord::deserialize(&encoded, &RecordVersion::V2).is_err());
    }

    #[rstest]
    fn kv_record_round_trips_losslessly() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let store = runtime.block_on(SqliteStore::in_memory(test_local_timeout())).unwrap();

        let strategy = (any::<String>(), any::<String>(), prop::option::of(any::<String>()));
        proptest!(ProptestConfig::with_cases(48), |((namespace, key, value) in strategy)| {
            let record = KvRecord {
                namespace,
                key,
                value,
            };

            let v1_bytes = record.serialize_for_version(&RecordVersion::V1).unwrap();
            let decoded_v1 = KvRecord::deserialize(&v1_bytes, &RecordVersion::V1).unwrap();
            prop_assert_eq!(&decoded_v1, &record);

            let stored_v1 = runtime.block_on(async {
                let record_id = RecordId(uuid_v7());
                let mut tx = store.sqlite().pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
                insert_op_in_tx(
                    &mut tx,
                    record_id,
                    &decoded_v1.namespace,
                    &decoded_v1.key,
                    decoded_v1.value.as_deref(),
                )
                .await
                .unwrap();
                tx.commit().await.unwrap();
                read_kv_op(&store, record_id).await
            });
            let reencoded_v1 = stored_v1.serialize_for_version(&RecordVersion::V1).unwrap();
            prop_assert_eq!(&reencoded_v1, &v1_bytes);
            let roundtripped_v1 = KvRecord::deserialize(&reencoded_v1, &RecordVersion::V1).unwrap();
            prop_assert_eq!(&roundtripped_v1, &record);

            if record.value.is_some() {
                let v0_bytes = record.serialize_for_version(&RecordVersion::V0).unwrap();
                let decoded_v0 = KvRecord::deserialize(&v0_bytes, &RecordVersion::V0).unwrap();
                prop_assert_eq!(&decoded_v0, &record);

                let stored_v0 = runtime.block_on(async {
                    let record_id = RecordId(uuid_v7());
                    let mut tx = store.sqlite().pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
                    insert_op_in_tx(
                        &mut tx,
                        record_id,
                        &decoded_v0.namespace,
                        &decoded_v0.key,
                        decoded_v0.value.as_deref(),
                    )
                    .await
                    .unwrap();
                    tx.commit().await.unwrap();
                    read_kv_op(&store, record_id).await
                });
                let reencoded_v0 = stored_v0.serialize_for_version(&RecordVersion::V0).unwrap();
                prop_assert_eq!(&reencoded_v0, &v0_bytes);
                let roundtripped_v0 =
                    KvRecord::deserialize(&reencoded_v0, &RecordVersion::V0).unwrap();
                prop_assert_eq!(&roundtripped_v0, &record);
            }
        });
    }

    #[rstest]
    #[tokio::test]
    async fn kv_store_keeps_dotted_namespace_and_key_distinct(
        #[future(awt)] sqlite_store: SqliteStore,
    ) {
        let kv = KvStore::new(sqlite_store, HostId(uuid_v7()));

        kv.set("a.b", "c", "first").await.unwrap();
        kv.set("a", "b.c", "second").await.unwrap();
        kv.delete("a.b", ["c"]).await.unwrap();

        assert_eq!(kv.get("a.b", "c").await.unwrap(), None);
        assert_eq!(kv.get("a", "b.c").await.unwrap(), Some("second".to_owned()));
        assert_eq!(kv.list(None).await.unwrap(), vec![KvEntry {
            namespace: "a".to_owned(),
            key: "b.c".to_owned(),
            value: "second".to_owned(),
        }]);
        assert_eq!(kv.list(Some("a.b")).await.unwrap(), Vec::new());
        assert_eq!(kv.list(Some("a")).await.unwrap(), vec![KvEntry {
            namespace: "a".to_owned(),
            key: "b.c".to_owned(),
            value: "second".to_owned(),
        }]);
    }

    #[rstest]
    #[case::v0_empty(RecordVersion::V0, &[])]
    #[case::v0_wrong_len(RecordVersion::V0, &[0x94, 0xa1, b'a', 0xa1, b'b', 0xa1, b'c'])]
    #[case::v0_trailing(RecordVersion::V0, &[0x93, 0xa1, b'a', 0xa1, b'b', 0xa1, b'c', 0x00])]
    #[case::v1_empty(RecordVersion::V1, &[])]
    #[case::v1_wrong_len(RecordVersion::V1, &[0x93, 0xa1, b'a', 0xa1, b'b', 0xc2])]
    #[case::v1_trailing_on_none(RecordVersion::V1, &[0x94, 0xa1, b'a', 0xa1, b'b', 0xc2, 0xa1, b'x'])]
    #[case::v1_missing_value_on_some(RecordVersion::V1, &[0x94, 0xa1, b'a', 0xa1, b'b', 0xc3])]
    fn deserialize_rejects_malformed_bytes(#[case] version: RecordVersion, #[case] bytes: &[u8]) {
        assert!(KvRecord::deserialize(&DecryptedData(bytes.to_vec()), &version).is_err());
    }

    #[rstest]
    #[tokio::test]
    async fn kv_store_overwrites_deletes_multiple_keys_and_resets(
        #[future(awt)] sqlite_store: SqliteStore,
    ) {
        let kv = KvStore::new(sqlite_store, HostId(uuid_v7()));

        kv.set("ns", "a", "1").await.unwrap();
        kv.set("ns", "b", "2").await.unwrap();
        kv.set("ns", "a", "1-updated").await.unwrap();
        assert_eq!(kv.get("ns", "a").await.unwrap(), Some("1-updated".to_owned()));

        kv.delete("ns", std::iter::empty::<&str>()).await.unwrap();
        kv.delete("ns", ["a", "b"]).await.unwrap();
        assert_eq!(kv.get("ns", "a").await.unwrap(), None);
        assert_eq!(kv.get("ns", "b").await.unwrap(), None);
        assert_eq!(kv.list(Some("ns")).await.unwrap(), Vec::new());

        kv.set("ns", "a", "reborn").await.unwrap();
        assert_eq!(kv.get("ns", "a").await.unwrap(), Some("reborn".to_owned()));
    }

    #[rstest]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn kv_store_concurrent_writes_assign_distinct_indices(
        #[future(awt)] sqlite_store: SqliteStore,
    ) {
        const WRITES: usize = 16;

        let host_id = HostId(uuid_v7());
        let kv = KvStore::new(sqlite_store.clone(), host_id);

        let handles: Vec<_> = (0..WRITES)
            .map(|i| {
                let kv = kv.clone();
                tokio::spawn(async move {
                    let key = format!("key-{i:02}");
                    let value = format!("val-{i:02}");
                    kv.set("concurrent", &key, &value).await
                })
            })
            .collect();

        for handle in handles {
            handle.await.unwrap().unwrap();
        }

        for i in 0..WRITES {
            let key = format!("key-{i:02}");
            let expected = format!("val-{i:02}");
            assert_eq!(kv.get("concurrent", &key).await.unwrap(), Some(expected));
        }

        let indices: Vec<i64> = db::query_scalar(concat!(
            "select s.idx
             from store s
             left join legacy_store_payloads p on p.record_id = s.id
             where ",
            series_sql!("s", "?1", "?2"),
            " and s.skipped is null and p.record_id is null
             order by s.idx asc"
        ))
        .bind(host_id.0.as_bytes().as_slice())
        .bind(RecordTag::Kv.as_str())
        .fetch_all(sqlite_store.sqlite().pool())
        .await
        .unwrap();

        let expected: Vec<i64> = (0..i64::try_from(WRITES).unwrap()).collect();
        assert_eq!(indices, expected);
    }

    #[rstest]
    #[tokio::test]
    async fn kv_store_shows_newest_record_for_each_key(
        #[future(awt)] sqlite_store: SqliteStore,
        #[values(
            NewestRecordCase::TimestampBeatsIdx,
            NewestRecordCase::EqualTimestampsFallBackToIdx,
            NewestRecordCase::EqualTimestampsAndIdxFallBackToId,
            NewestRecordCase::NewestRecordSkipped,
            NewestRecordCase::DeleteBeatsOlderSetThatArrivesLater
        )]
        case: NewestRecordCase,
        #[values(Arrival::AsListed, Arrival::Reversed)] arrival: Arrival,
    ) {
        case.store(&sqlite_store, &RecordTag::Kv, &RecordVersion::V1, arrival, |write| {
            KvRecord {
                namespace: "ns".to_owned(),
                key: "key".to_owned(),
                value: match write {
                    KeyWrite::Set(value) => Some(value.to_owned()),
                    KeyWrite::Delete => None,
                },
            }
            .serialize()
            .unwrap()
        })
        .await;

        let kv = KvStore::new(sqlite_store, HostId(uuid_v7()));
        let expected = case.expected().map(str::to_owned);
        assert_eq!(kv.get("ns", "key").await.unwrap(), expected);

        let expected_entries: Vec<KvEntry> = expected
            .map(|value| KvEntry {
                namespace: "ns".to_owned(),
                key: "key".to_owned(),
                value,
            })
            .into_iter()
            .collect();
        assert_eq!(kv.list(Some("ns")).await.unwrap(), expected_entries);
        assert_eq!(kv.list(None).await.unwrap(), expected_entries);
    }

    #[rstest]
    #[tokio::test]
    async fn kv_store_skipped_count_counts_only_kv_skipped_rows(
        #[future(awt)] sqlite_store: SqliteStore,
    ) {
        let host_id = HostId(uuid_v7());
        let kv = KvStore::new(sqlite_store.clone(), host_id);

        kv.set("ns", "k", "v").await.unwrap();
        assert_eq!(kv.skipped_count().await.unwrap(), 0);

        let skipped_kv = SkippedRecord {
            id: RecordId(uuid_v7()),
            idx: 1,
            host: host_id,
            tag: RecordTag::Kv,
            timestamp: 100,
            version: RecordVersion::V2,
            reason: SkipReason::UnknownVersion,
        };
        let skipped_other = SkippedRecord {
            id: RecordId(uuid_v7()),
            idx: 0,
            host: host_id,
            tag: RecordTag::Script,
            timestamp: 101,
            version: RecordVersion::V1,
            reason: SkipReason::UnknownVersion,
        };
        sqlite_store.push_skipped([&skipped_kv, &skipped_other]).await.unwrap();

        assert_eq!(kv.skipped_count().await.unwrap(), 1);
    }
}
