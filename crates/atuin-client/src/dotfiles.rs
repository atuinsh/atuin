//! Dotfiles alias and shell variable wire codecs and read-only stores backed by `store.db`.
//!
//! Atuin no longer writes aliases or variables, but hosts that run older versions still can, so
//! these records still sync and round-trip exactly.

use std::collections::{BTreeMap, HashMap};
use std::pin::pin;

use atuin_common::db;
use atuin_domain::record::{DecryptedData, RecordId, RecordVersion};
use eyre::{Result, bail, ensure, eyre};
use futures::TryStreamExt as _;
use rmp::{decode, encode};
use serde::Serialize;
use sqlx::Row as _;
use sqlx::sqlite::{SqlitePool, SqliteRow};

use crate::record::decode_error;
use crate::record::sqlite_store::{SqliteStore, encode_record_ids_json, record_ids_json_sql};

const OP_CREATE: i64 = 0;
const OP_DELETE: i64 = 1;

/// A shell alias definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Alias {
    pub name: String,
    pub value: String,
}

/// A shell or environment variable definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Var {
    pub name: String,
    pub value: String,
    pub export: bool,
}

/// Decodes the body of a `v0` delete record of `kind`, which is an array that holds only the name
/// of the deleted entry.
fn decode_v0_delete_name(cursor: &mut decode::Bytes<'_>, kind: &str) -> Result<String> {
    let nfields = decode::read_array_len(cursor).map_err(decode_error)?;
    ensure!(nfields == 1, "unexpected entry count in v0 {kind} delete record: {nfields}");

    let (name, remaining) =
        decode::read_str_from_slice(cursor.remaining_slice()).map_err(decode_error)?;
    ensure!(remaining.is_empty(), "trailing bytes in encoded {kind} record");

    Ok(name.to_owned())
}

impl Var {
    /// Appends this variable's MessagePack payload to `output`.
    pub fn serialize(&self, output: &mut Vec<u8>) -> Result<()> {
        encode::write_array_len(output, 3)?;
        encode::write_str(output, self.name.as_str())?;
        encode::write_str(output, self.value.as_str())?;
        encode::write_bool(output, self.export)?;

        Ok(())
    }

    /// Deserializes a variable payload from `bytes`.
    pub fn deserialize(bytes: &mut decode::Bytes<'_>) -> Result<Self> {
        let nfields = decode::read_array_len(bytes).map_err(decode_error)?;
        ensure!(
            nfields == 3,
            "unexpected entry count in v0 dotfiles var create record: got {nfields}, expected 3"
        );

        let remaining = bytes.remaining_slice();
        let (name, remaining) = decode::read_str_from_slice(remaining).map_err(decode_error)?;
        let (value, remaining) = decode::read_str_from_slice(remaining).map_err(decode_error)?;

        let mut bool_cursor = decode::Bytes::new(remaining);
        let export = decode::read_bool(&mut bool_cursor).map_err(decode_error)?;
        ensure!(
            bool_cursor.remaining_slice().is_empty(),
            "trailing bytes in encoded dotfiles var record"
        );
        *bytes = bool_cursor;

        Ok(Self {
            name: name.to_owned(),
            value: value.to_owned(),
            export,
        })
    }
}

/// A single shell alias mutation record carried over the sync protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AliasRecord {
    Create(Alias),
    Delete(String),
}

impl AliasRecord {
    /// Serializes this record using the exact wire layout of `version`.
    ///
    /// Returns an error if `version` is unsupported.
    pub fn serialize_for_version(&self, version: &RecordVersion) -> Result<DecryptedData> {
        match version {
            RecordVersion::V0 => self.serialize(),
            other => bail!("unknown alias record version {other:?}"),
        }
    }

    /// Serializes this alias record using the `v0` wire format.
    pub fn serialize(&self) -> Result<DecryptedData> {
        let mut output = match self {
            Self::Create(alias) => Vec::with_capacity(12 + alias.name.len() + alias.value.len()),
            Self::Delete(name) => Vec::with_capacity(8 + name.len()),
        };

        match self {
            Self::Create(alias) => {
                encode::write_u8(&mut output, 0)?;
                encode::write_array_len(&mut output, 2)?;
                encode::write_str(&mut output, alias.name.as_str())?;
                encode::write_str(&mut output, alias.value.as_str())?;
            }
            Self::Delete(name) => {
                encode::write_u8(&mut output, 1)?;
                encode::write_array_len(&mut output, 1)?;
                encode::write_str(&mut output, name.as_str())?;
            }
        }

        Ok(DecryptedData(output))
    }

    /// Deserializes an alias record from plaintext wire bytes encoded under `version`.
    pub fn deserialize(data: &DecryptedData, version: &RecordVersion) -> Result<Self> {
        match version {
            RecordVersion::V0 => {
                let mut cursor = decode::Bytes::new(&data.0);
                let record_type = decode::read_u8(&mut cursor).map_err(decode_error)?;

                match record_type {
                    0 => {
                        let nfields = decode::read_array_len(&mut cursor).map_err(decode_error)?;
                        ensure!(
                            nfields == 2,
                            "unexpected entry count in v0 shell alias create record: {nfields}"
                        );

                        let remaining = cursor.remaining_slice();
                        let (name, remaining) =
                            decode::read_str_from_slice(remaining).map_err(decode_error)?;
                        let (value, remaining) =
                            decode::read_str_from_slice(remaining).map_err(decode_error)?;
                        ensure!(
                            remaining.is_empty(),
                            "trailing bytes in encoded shell alias record"
                        );

                        Ok(Self::Create(Alias {
                            name: name.to_owned(),
                            value: value.to_owned(),
                        }))
                    }
                    1 => decode_v0_delete_name(&mut cursor, "shell alias").map(Self::Delete),
                    other => bail!("unknown alias record type {other}"),
                }
            }
            other => bail!("unknown alias record version {other:?}"),
        }
    }
}

/// A single shell variable mutation record carried over the sync protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VarRecord {
    Create(Var),
    Delete(String),
}

impl VarRecord {
    /// Serializes this record using the exact wire layout of `version`.
    ///
    /// Returns an error if `version` is unsupported.
    pub fn serialize_for_version(&self, version: &RecordVersion) -> Result<DecryptedData> {
        match version {
            RecordVersion::V0 => self.serialize(),
            other => bail!("unknown var record version {other:?}"),
        }
    }

    /// Serializes this variable record using the `v0` wire format.
    pub fn serialize(&self) -> Result<DecryptedData> {
        let mut output = match self {
            Self::Create(var) => Vec::with_capacity(12 + var.name.len() + var.value.len()),
            Self::Delete(name) => Vec::with_capacity(8 + name.len()),
        };

        match self {
            Self::Create(var) => {
                encode::write_u8(&mut output, 0)?;
                var.serialize(&mut output)?;
            }
            Self::Delete(name) => {
                encode::write_u8(&mut output, 1)?;
                encode::write_array_len(&mut output, 1)?;
                encode::write_str(&mut output, name.as_str())?;
            }
        }

        Ok(DecryptedData(output))
    }

    /// Deserializes a variable record from plaintext wire bytes encoded under `version`.
    pub fn deserialize(data: &DecryptedData, version: &RecordVersion) -> Result<Self> {
        match version {
            RecordVersion::V0 => {
                let mut cursor = decode::Bytes::new(&data.0);
                let record_type = decode::read_u8(&mut cursor).map_err(decode_error)?;

                match record_type {
                    0 => Ok(Self::Create(Var::deserialize(&mut cursor)?)),
                    1 => decode_v0_delete_name(&mut cursor, "dotfiles var").map(Self::Delete),
                    other => bail!("unknown dotfiles var record type {other}"),
                }
            }
            other => bail!("unknown var record version {other:?}"),
        }
    }
}

/// A typed row read from `dotfiles_alias_ops`.
#[derive(sqlx::FromRow)]
struct AliasOpRow {
    op: i64,
    name: String,
    value: Option<String>,
}

impl AliasOpRow {
    /// Converts this database row into an [`AliasRecord`].
    fn into_record(self) -> Result<AliasRecord> {
        match self.op {
            OP_CREATE => {
                let value =
                    self.value.ok_or_else(|| eyre!("missing value in dotfiles_alias_ops"))?;
                Ok(AliasRecord::Create(Alias {
                    name: self.name,
                    value,
                }))
            }
            OP_DELETE => Ok(AliasRecord::Delete(self.name)),
            other => bail!("unknown dotfiles_alias_ops op {other}"),
        }
    }
}

/// A typed row read from `dotfiles_var_ops`.
#[derive(sqlx::FromRow)]
struct VarOpRow {
    op: i64,
    name: String,
    value: Option<String>,
    export: Option<i64>,
}

impl VarOpRow {
    /// Converts this database row into a [`VarRecord`].
    fn into_record(self) -> Result<VarRecord> {
        match self.op {
            OP_CREATE => {
                let value = self.value.ok_or_else(|| eyre!("missing value in dotfiles_var_ops"))?;
                let export = match self.export {
                    Some(0) => false,
                    Some(1) => true,
                    other => bail!("invalid export flag in dotfiles_var_ops: {other:?}"),
                };
                Ok(VarRecord::Create(Var {
                    name: self.name,
                    value,
                    export,
                }))
            }
            OP_DELETE => Ok(VarRecord::Delete(self.name)),
            other => bail!("unknown dotfiles_var_ops op {other}"),
        }
    }
}

/// Inserts a decoded [`AliasRecord`] into `dotfiles_alias_ops` inside `tx`.
pub(crate) async fn insert_alias_record_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
    record: &AliasRecord,
) -> Result<()> {
    let query = db::query(
        "insert or ignore into dotfiles_alias_ops (record_id, op, name, value)
         values (?1, ?2, ?3, ?4)",
    )
    .bind(record_id.0.as_bytes().as_slice());
    let query = match record {
        AliasRecord::Create(alias) => {
            query.bind(OP_CREATE).bind(alias.name.as_str()).bind(Some(alias.value.as_str()))
        }
        AliasRecord::Delete(name) => query.bind(OP_DELETE).bind(name.as_str()).bind(None::<&str>),
    };
    query.execute(&mut **tx).await?;

    Ok(())
}

/// Inserts a decoded [`VarRecord`] into `dotfiles_var_ops` inside `tx`.
pub(crate) async fn insert_var_record_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
    record: &VarRecord,
) -> Result<()> {
    let query = db::query(
        "insert or ignore into dotfiles_var_ops (record_id, op, name, value, export)
         values (?1, ?2, ?3, ?4, ?5)",
    )
    .bind(record_id.0.as_bytes().as_slice());
    let query = match record {
        VarRecord::Create(var) => query
            .bind(OP_CREATE)
            .bind(var.name.as_str())
            .bind(Some(var.value.as_str()))
            .bind(Some(i64::from(var.export))),
        VarRecord::Delete(name) => {
            query.bind(OP_DELETE).bind(name.as_str()).bind(None::<&str>).bind(None::<i64>)
        }
    };
    query.execute(&mut **tx).await?;

    Ok(())
}

struct KeyedAliasOpRow {
    record_id: RecordId,
    op: AliasOpRow,
}

impl<'r> sqlx::FromRow<'r, SqliteRow> for KeyedAliasOpRow {
    fn from_row(row: &'r SqliteRow) -> sqlx::Result<Self> {
        Ok(Self {
            record_id: RecordId(row.try_get("record_id")?),
            op: AliasOpRow::from_row(row)?,
        })
    }
}

struct KeyedVarOpRow {
    record_id: RecordId,
    op: VarOpRow,
}

impl<'r> sqlx::FromRow<'r, SqliteRow> for KeyedVarOpRow {
    fn from_row(row: &'r SqliteRow) -> sqlx::Result<Self> {
        Ok(Self {
            record_id: RecordId(row.try_get("record_id")?),
            op: VarOpRow::from_row(row)?,
        })
    }
}

/// Loads decoded shell alias mutation records for the requested `ids` from `dotfiles_alias_ops`.
#[cfg_attr(not(feature = "sync"), allow(dead_code))]
pub(crate) async fn load_alias_records_by_ids(
    pool: &SqlitePool,
    ids: impl IntoIterator<Item = RecordId>,
) -> Result<HashMap<RecordId, AliasRecord>> {
    let Some(encoded) = encode_record_ids_json(ids) else {
        return Ok(HashMap::new());
    };

    let mut rows = pin!(
        db::query_as::<_, KeyedAliasOpRow>(concat!(
            "select record_id, op, name, value
             from dotfiles_alias_ops
             where record_id in ",
            record_ids_json_sql!("?1")
        ))
        .bind(encoded.json)
        .fetch(pool)
    );
    let mut records = HashMap::with_capacity(encoded.count);
    while let Some(row) = rows.try_next().await? {
        records.insert(row.record_id, row.op.into_record()?);
    }

    Ok(records)
}

/// Loads decoded shell variable mutation records for the requested `ids` from `dotfiles_var_ops`.
#[cfg_attr(not(feature = "sync"), allow(dead_code))]
pub(crate) async fn load_var_records_by_ids(
    pool: &SqlitePool,
    ids: impl IntoIterator<Item = RecordId>,
) -> Result<HashMap<RecordId, VarRecord>> {
    let Some(encoded) = encode_record_ids_json(ids) else {
        return Ok(HashMap::new());
    };

    let mut rows = pin!(
        db::query_as::<_, KeyedVarOpRow>(concat!(
            "select record_id, op, name, value, export
             from dotfiles_var_ops
             where record_id in ",
            record_ids_json_sql!("?1")
        ))
        .bind(encoded.json)
        .fetch(pool)
    );
    let mut records = HashMap::with_capacity(encoded.count);
    while let Some(row) = rows.try_next().await? {
        records.insert(row.record_id, row.op.into_record()?);
    }

    Ok(records)
}

/// Store for reading shell alias records in `store.db`.
#[derive(Debug, Clone)]
pub struct AliasStore {
    store: SqliteStore,
}

impl AliasStore {
    /// Creates an alias store backed by `store`.
    #[must_use]
    pub const fn new(store: SqliteStore) -> Self {
        Self { store }
    }

    /// Returns all active aliases sorted by name.
    pub async fn aliases(&self) -> Result<Vec<Alias>> {
        let mut rows = pin!(
            db::query_as::<_, AliasOpRow>(
                "select o.op, o.name, o.value
                 from dotfiles_alias_ops o
                 join store s on s.id = o.record_id
                 where s.skipped is null
                 order by s.timestamp asc, s.idx asc, s.id asc",
            )
            .fetch(self.store.sqlite().pool())
        );

        let mut folded = BTreeMap::new();
        while let Some(row) = rows.try_next().await? {
            match row.into_record()? {
                AliasRecord::Create(alias) => {
                    folded.insert(alias.name, alias.value);
                }
                AliasRecord::Delete(name) => {
                    folded.remove(&name);
                }
            }
        }

        Ok(folded.into_iter().map(|(name, value)| Alias { name, value }).collect())
    }
}

struct FoldedVar {
    value: String,
    export: bool,
}

/// Store for reading shell variable records in `store.db`.
#[derive(Debug, Clone)]
pub struct VarStore {
    store: SqliteStore,
}

impl VarStore {
    /// Creates a shell variable store backed by `store`.
    #[must_use]
    pub const fn new(store: SqliteStore) -> Self {
        Self { store }
    }

    /// Returns all active shell variables sorted by name.
    pub async fn vars(&self) -> Result<Vec<Var>> {
        let mut rows = pin!(
            db::query_as::<_, VarOpRow>(
                "select o.op, o.name, o.value, o.export
                 from dotfiles_var_ops o
                 join store s on s.id = o.record_id
                 where s.skipped is null
                 order by s.timestamp asc, s.idx asc, s.id asc",
            )
            .fetch(self.store.sqlite().pool())
        );

        let mut folded = BTreeMap::new();
        while let Some(row) = rows.try_next().await? {
            match row.into_record()? {
                VarRecord::Create(var) => {
                    folded.insert(var.name, FoldedVar {
                        value: var.value,
                        export: var.export,
                    });
                }
                VarRecord::Delete(name) => {
                    folded.remove(&name);
                }
            }
        }

        Ok(folded
            .into_iter()
            .map(|(name, FoldedVar { value, export })| Var {
                name,
                value,
                export,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use atuin_common::db;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::{
        DecryptedData, Host, HostId, Record, RecordId, RecordTag, RecordVersion,
    };
    use pretty_assertions::assert_eq;
    use proptest::prelude::*;
    use rstest::{fixture, rstest};

    use super::{
        Alias, AliasOpRow, AliasRecord, AliasStore, Var, VarOpRow, VarRecord, VarStore,
        insert_alias_record_in_tx, insert_var_record_in_tx,
    };
    use crate::record::newest_record_cases::{Arrival, KeyWrite, NewestRecordCase};
    use crate::record::sqlite_store::SqliteStore;
    use crate::settings::test_local_timeout;

    #[fixture]
    async fn sqlite_store() -> SqliteStore {
        SqliteStore::in_memory(test_local_timeout()).await.unwrap()
    }

    async fn read_alias_op(store: &SqliteStore, record_id: RecordId) -> AliasRecord {
        let row: AliasOpRow =
            db::query_as("select op, name, value from dotfiles_alias_ops where record_id = ?1")
                .bind(record_id.0.as_bytes().as_slice())
                .fetch_one(store.sqlite().pool())
                .await
                .unwrap();

        row.into_record().unwrap()
    }

    async fn read_var_op(store: &SqliteStore, record_id: RecordId) -> VarRecord {
        let row: VarOpRow = db::query_as(
            "select op, name, value, export from dotfiles_var_ops where record_id = ?1",
        )
        .bind(record_id.0.as_bytes().as_slice())
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap();

        row.into_record().unwrap()
    }

    #[rstest]
    fn alias_wire_format_matches_snapshot() {
        let record = AliasRecord::Create(Alias {
            name: "k".to_owned(),
            value: "kubectl".to_owned(),
        });
        let snapshot = [204, 0, 146, 161, 107, 167, 107, 117, 98, 101, 99, 116, 108];

        let encoded = record.serialize().unwrap();
        assert_eq!(encoded.0.as_slice(), &snapshot);
        assert_eq!(
            AliasRecord::deserialize(&DecryptedData(snapshot.to_vec()), &RecordVersion::V0)
                .unwrap(),
            record
        );
    }

    #[rstest]
    fn var_wire_format_matches_snapshot() {
        let record = VarRecord::Create(Var {
            name: "BEEP".to_owned(),
            value: "boop".to_owned(),
            export: false,
        });
        let snapshot = [204, 0, 147, 164, 66, 69, 69, 80, 164, 98, 111, 111, 112, 194];

        let encoded = record.serialize().unwrap();
        assert_eq!(encoded.0.as_slice(), &snapshot);
        assert_eq!(
            VarRecord::deserialize(&DecryptedData(snapshot.to_vec()), &RecordVersion::V0).unwrap(),
            record
        );
    }

    fn arb_alias_record() -> impl Strategy<Value = AliasRecord> {
        prop_oneof![
            (any::<String>(), any::<String>())
                .prop_map(|(name, value)| AliasRecord::Create(Alias { name, value })),
            any::<String>().prop_map(AliasRecord::Delete),
        ]
    }

    fn arb_var_record() -> impl Strategy<Value = VarRecord> {
        prop_oneof![
            (any::<String>(), any::<String>(), any::<bool>()).prop_map(|(name, value, export)| {
                VarRecord::Create(Var {
                    name,
                    value,
                    export,
                })
            }),
            any::<String>().prop_map(VarRecord::Delete),
        ]
    }

    #[rstest]
    fn alias_and_var_records_round_trip_losslessly() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let store = runtime.block_on(SqliteStore::in_memory(test_local_timeout())).unwrap();

        proptest!(
            ProptestConfig::with_cases(48),
            |(alias_record in arb_alias_record(), var_record in arb_var_record())| {
                let alias_bytes = alias_record.serialize().unwrap();
                let decoded_alias =
                    AliasRecord::deserialize(&alias_bytes, &RecordVersion::V0).unwrap();
                prop_assert_eq!(&decoded_alias, &alias_record);

                let stored_alias = runtime.block_on(async {
                    let record_id = RecordId(uuid_v7());
                    let mut tx = store.sqlite().pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
                    insert_alias_record_in_tx(&mut tx, record_id, &decoded_alias)
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                    read_alias_op(&store, record_id).await
                });
                let reencoded_alias = stored_alias.serialize().unwrap();
                prop_assert_eq!(&reencoded_alias, &alias_bytes);
                let roundtripped_alias =
                    AliasRecord::deserialize(&reencoded_alias, &RecordVersion::V0).unwrap();
                prop_assert_eq!(&roundtripped_alias, &alias_record);

                let var_bytes = var_record.serialize().unwrap();
                let decoded_var = VarRecord::deserialize(&var_bytes, &RecordVersion::V0).unwrap();
                prop_assert_eq!(&decoded_var, &var_record);

                let stored_var = runtime.block_on(async {
                    let record_id = RecordId(uuid_v7());
                    let mut tx = store.sqlite().pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
                    insert_var_record_in_tx(&mut tx, record_id, &decoded_var)
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                    read_var_op(&store, record_id).await
                });
                let reencoded_var = stored_var.serialize().unwrap();
                prop_assert_eq!(&reencoded_var, &var_bytes);
                let roundtripped_var =
                    VarRecord::deserialize(&reencoded_var, &RecordVersion::V0).unwrap();
                prop_assert_eq!(&roundtripped_var, &var_record);
            }
        );
    }

    /// Stores `records` under `tag` as if sync had downloaded them from one host, in order.
    async fn push_synced_series(
        store: &SqliteStore,
        tag: RecordTag,
        records: impl IntoIterator<Item = DecryptedData>,
    ) {
        let host = Host::new(HostId(uuid_v7()));
        for (idx, data) in (0..).zip(records) {
            let record = Record::builder()
                .idx(idx)
                .host(host.clone())
                .timestamp(100 + idx)
                .version(RecordVersion::V0)
                .tag(tag.clone())
                .data(data)
                .build();
            store.push_synced_small_tag_record(record).await.unwrap();
        }
    }

    fn create_alias(name: &str, value: &str) -> DecryptedData {
        AliasRecord::Create(Alias {
            name: name.to_owned(),
            value: value.to_owned(),
        })
        .serialize()
        .unwrap()
    }

    fn create_var(name: &str, value: &str, export: bool) -> DecryptedData {
        VarRecord::Create(Var {
            name: name.to_owned(),
            value: value.to_owned(),
            export,
        })
        .serialize()
        .unwrap()
    }

    #[rstest]
    #[tokio::test]
    async fn alias_store_and_var_store_fold_sets_and_deletes(
        #[future(awt)] sqlite_store: SqliteStore,
    ) {
        push_synced_series(&sqlite_store, RecordTag::ConfigShellAlias, [
            create_alias("k", "kubectl"),
            create_alias("gp", "git push"),
            create_alias("k", "kubectl --context prod"),
            AliasRecord::Delete("gp".to_owned()).serialize().unwrap(),
        ])
        .await;

        assert_eq!(AliasStore::new(sqlite_store.clone()).aliases().await.unwrap(), vec![Alias {
            name: "k".to_owned(),
            value: "kubectl --context prod".to_owned(),
        }]);

        push_synced_series(&sqlite_store, RecordTag::DotfilesVar, [
            create_var("BEEP", "boop", false),
            create_var("EDITOR", "vim", true),
            create_var("BEEP", "boop2", true),
            VarRecord::Delete("EDITOR".to_owned()).serialize().unwrap(),
        ])
        .await;

        assert_eq!(VarStore::new(sqlite_store).vars().await.unwrap(), vec![Var {
            name: "BEEP".to_owned(),
            value: "boop2".to_owned(),
            export: true,
        }]);
    }

    #[rstest]
    #[tokio::test]
    async fn alias_store_shows_newest_record_for_each_name(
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
        case.store(
            &sqlite_store,
            &RecordTag::ConfigShellAlias,
            &RecordVersion::V0,
            arrival,
            |write| match write {
                KeyWrite::Set(value) => create_alias("k", value),
                KeyWrite::Delete => AliasRecord::Delete("k".to_owned()).serialize().unwrap(),
            },
        )
        .await;

        let aliases = AliasStore::new(sqlite_store).aliases().await.unwrap();
        let expected: Vec<Alias> = case
            .expected()
            .map(|value| Alias {
                name: "k".to_owned(),
                value: value.to_owned(),
            })
            .into_iter()
            .collect();
        assert_eq!(aliases, expected);
    }

    #[rstest]
    #[tokio::test]
    async fn var_store_shows_newest_record_for_each_name(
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
        case.store(&sqlite_store, &RecordTag::DotfilesVar, &RecordVersion::V0, arrival, |write| {
            match write {
                KeyWrite::Set(value) => create_var("EDITOR", value, true),
                KeyWrite::Delete => VarRecord::Delete("EDITOR".to_owned()).serialize().unwrap(),
            }
        })
        .await;

        let vars = VarStore::new(sqlite_store).vars().await.unwrap();
        let expected: Vec<Var> = case
            .expected()
            .map(|value| Var {
                name: "EDITOR".to_owned(),
                value: value.to_owned(),
                export: true,
            })
            .into_iter()
            .collect();
        assert_eq!(vars, expected);
    }

    #[rstest]
    #[case::empty(&[])]
    #[case::unknown_type(&[204, 9, 145, 161, b'k'])]
    #[case::wrong_create_len(&[204, 0, 145, 161, b'k'])]
    #[case::wrong_delete_len(&[204, 1, 146, 161, b'k', 161, b'v'])]
    #[case::trailing_bytes(&[204, 1, 145, 161, b'k', 0])]
    fn alias_deserialize_rejects_malformed_bytes(#[case] bytes: &[u8]) {
        assert!(
            AliasRecord::deserialize(&DecryptedData(bytes.to_vec()), &RecordVersion::V0).is_err()
        );
    }

    #[rstest]
    #[case::empty(&[])]
    #[case::unknown_type(&[204, 9, 145, 161, b'k'])]
    #[case::wrong_create_len(&[204, 0, 146, 161, b'k', 161, b'v'])]
    #[case::wrong_delete_len(&[204, 1, 146, 161, b'k', 161, b'v'])]
    #[case::trailing_bytes(&[204, 1, 145, 161, b'k', 0])]
    fn var_deserialize_rejects_malformed_bytes(#[case] bytes: &[u8]) {
        assert!(
            VarRecord::deserialize(&DecryptedData(bytes.to_vec()), &RecordVersion::V0).is_err()
        );
    }

    #[rstest]
    fn alias_and_var_codecs_reject_unknown_version() {
        let alias = AliasRecord::Delete("k".to_owned());
        assert_eq!(
            alias.serialize_for_version(&RecordVersion::V0).unwrap(),
            alias.serialize().unwrap()
        );
        assert!(alias.serialize_for_version(&RecordVersion::V1).is_err());
        assert!(AliasRecord::deserialize(&alias.serialize().unwrap(), &RecordVersion::V1).is_err());

        let var = VarRecord::Delete("FOO".to_owned());
        assert_eq!(
            var.serialize_for_version(&RecordVersion::V0).unwrap(),
            var.serialize().unwrap()
        );
        assert!(var.serialize_for_version(&RecordVersion::V1).is_err());
        assert!(VarRecord::deserialize(&var.serialize().unwrap(), &RecordVersion::V1).is_err());
    }
}
