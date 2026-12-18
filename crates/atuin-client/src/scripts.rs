//! Script record wire codec and unencrypted local store backed by `store.db`.

use std::collections::HashMap;
use std::pin::pin;

use atuin_common::db;
use atuin_common::db::sqlite::parse_uuid_column;
use atuin_domain::record::{DecryptedData, HostId, RecordId, RecordTag, RecordVersion};
use eyre::{Result, bail, ensure, eyre};
use futures::TryStreamExt as _;
use rmp::{decode, encode};
use sqlx::Row as _;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use typed_builder::TypedBuilder;
use uuid::Uuid;

use crate::record::decode_error;
use crate::record::sqlite_store::{SqliteStore, encode_record_ids_json, record_ids_json_sql};

/// Maximum byte length allowed for a script payload.
pub const SCRIPT_LEN: usize = 20000;

const OP_CREATE: i64 = 0;
const OP_DELETE: i64 = 1;
const OP_UPDATE: i64 = 2;

/// A reusable script stored in Atuin.
#[derive(Debug, Clone, PartialEq, Eq, TypedBuilder)]
pub struct Script {
    /// The unique identifier of this script.
    #[builder(default = Uuid::new_v4())]
    pub id: Uuid,

    /// The name of this script.
    pub name: String,

    /// The human-readable description of this script.
    #[builder(default = String::new())]
    pub description: String,

    /// The interpreter line that executes this script.
    #[builder(default = String::new())]
    pub shebang: String,

    /// The tags attached to this script.
    #[builder(default = Vec::new())]
    pub tags: Vec<String>,

    /// The body of this script.
    pub script: String,
}

impl Script {
    /// Serializes this script into its MessagePack wire representation.
    pub fn serialize(&self) -> Result<DecryptedData> {
        let mut id_buf = [0u8; uuid::fmt::Hyphenated::LENGTH];
        let id_str = self.id.as_hyphenated().encode_lower(&mut id_buf);

        let tags_len = u32::try_from(self.tags.len()).map_err(|_| eyre!("too many script tags"))?;
        let tags_capacity: usize = self.tags.iter().map(|tag| tag.len() + 2).sum();
        let capacity = 64
            + self.name.len()
            + self.description.len()
            + self.shebang.len()
            + tags_capacity
            + self.script.len();
        let mut output = Vec::with_capacity(capacity);

        encode::write_array_len(&mut output, 6)?;
        encode::write_str(&mut output, id_str)?;
        encode::write_str(&mut output, &self.name)?;
        encode::write_str(&mut output, &self.description)?;
        encode::write_str(&mut output, &self.shebang)?;
        encode::write_array_len(&mut output, tags_len)?;

        if self.tags.is_sorted() {
            for tag in &self.tags {
                encode::write_str(&mut output, tag)?;
            }
        } else {
            let mut sorted_tags: Vec<&str> = self.tags.iter().map(String::as_str).collect();
            sorted_tags.sort_unstable();
            for tag in sorted_tags {
                encode::write_str(&mut output, tag)?;
            }
        }

        encode::write_str(&mut output, &self.script)?;

        Ok(DecryptedData(output))
    }

    /// Deserializes a script from its MessagePack wire representation.
    pub fn deserialize(bytes: &[u8]) -> Result<Self> {
        let mut cursor = decode::Bytes::new(bytes);
        let nfields = decode::read_array_len(&mut cursor).map_err(decode_error)?;
        ensure!(nfields == 6, "unexpected entry count in v0 script record: {nfields}");

        let remaining = cursor.remaining_slice();
        let (id, remaining) = decode::read_str_from_slice(remaining).map_err(decode_error)?;
        let (name, remaining) = decode::read_str_from_slice(remaining).map_err(decode_error)?;
        let (description, remaining) =
            decode::read_str_from_slice(remaining).map_err(decode_error)?;
        let (shebang, remaining) = decode::read_str_from_slice(remaining).map_err(decode_error)?;

        let mut tags_cursor = decode::Bytes::new(remaining);
        let tags_len = decode::read_array_len(&mut tags_cursor).map_err(decode_error)?;
        let mut remaining = tags_cursor.remaining_slice();

        // Every MessagePack string occupies at least one byte, so any declared count larger than
        // the remaining buffer is truncated.
        let tags_len = usize::try_from(tags_len).map_err(|_| eyre!("script tag count overflow"))?;
        ensure!(
            tags_len <= remaining.len(),
            "script tag count {tags_len} exceeds remaining {} bytes",
            remaining.len()
        );

        let mut tags = Vec::with_capacity(tags_len);
        for _ in 0..tags_len {
            let (tag, next) = decode::read_str_from_slice(remaining).map_err(decode_error)?;
            tags.push(tag.to_owned());
            remaining = next;
        }

        let (script, remaining) = decode::read_str_from_slice(remaining).map_err(decode_error)?;
        ensure!(remaining.is_empty(), "trailing bytes in encoded script record");

        let id = Uuid::parse_str(id)?;

        Ok(Self {
            id,
            name: name.to_owned(),
            description: description.to_owned(),
            shebang: shebang.to_owned(),
            tags,
            script: script.to_owned(),
        })
    }
}

/// A single script mutation record carried over the sync protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptRecord {
    Create(Script),
    Update(Script),
    Delete(Uuid),
}

impl ScriptRecord {
    /// Serializes this record using the exact wire layout of `version`.
    ///
    /// Returns an error if `version` is unsupported.
    pub fn serialize_for_version(&self, version: &RecordVersion) -> Result<DecryptedData> {
        match version {
            RecordVersion::V0 => self.serialize(),
            other => bail!("unknown script record version {other:?}"),
        }
    }

    /// Serializes this record using the `v0` wire format.
    pub fn serialize(&self) -> Result<DecryptedData> {
        let output = match self {
            Self::Create(script) => encode_script_record(0, script)?,
            Self::Delete(id) => {
                let mut id_buf = [0u8; uuid::fmt::Hyphenated::LENGTH];
                let id_str = id.as_hyphenated().encode_lower(&mut id_buf);
                let mut output = Vec::with_capacity(uuid::fmt::Hyphenated::LENGTH + 4);
                encode::write_u8(&mut output, 1)?;
                encode::write_str(&mut output, id_str)?;
                output
            }
            Self::Update(script) => encode_script_record(2, script)?,
        };

        Ok(DecryptedData(output))
    }

    /// Deserializes a script record from plaintext wire bytes encoded under `version`.
    pub fn deserialize(data: &DecryptedData, version: &RecordVersion) -> Result<Self> {
        match version {
            RecordVersion::V0 => {
                let mut cursor = decode::Bytes::new(&data.0);
                let record_type = decode::read_u8(&mut cursor).map_err(decode_error)?;

                match record_type {
                    0 => {
                        let script = decode_script_bin(&mut cursor)?;
                        Ok(Self::Create(script))
                    }
                    1 => {
                        let remaining = cursor.remaining_slice();
                        let (id, remaining) =
                            decode::read_str_from_slice(remaining).map_err(decode_error)?;
                        ensure!(
                            remaining.is_empty(),
                            "trailing bytes in encoded script delete record"
                        );
                        Ok(Self::Delete(Uuid::parse_str(id)?))
                    }
                    2 => {
                        let script = decode_script_bin(&mut cursor)?;
                        Ok(Self::Update(script))
                    }
                    _ => bail!("unknown script record type {record_type}"),
                }
            }
            other => bail!("unknown script record version {other:?}"),
        }
    }
}

fn encode_script_record(kind: u8, script: &Script) -> Result<Vec<u8>> {
    let bytes = script.serialize()?;
    let mut output = Vec::with_capacity(bytes.0.len() + 8);
    encode::write_u8(&mut output, kind)?;
    encode::write_bin(&mut output, &bytes.0)?;
    Ok(output)
}

fn decode_script_bin(cursor: &mut decode::Bytes<'_>) -> Result<Script> {
    let bin_len = decode::read_bin_len(cursor).map_err(decode_error)?;
    let remaining = cursor.remaining_slice();
    ensure!(
        usize::try_from(bin_len).ok() == Some(remaining.len()),
        "script payload length mismatch: header declares {bin_len} bytes, found {}",
        remaining.len()
    );
    Script::deserialize(remaining)
}

fn column_decode_error(
    column: &'static str,
    source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> sqlx::Error {
    sqlx::Error::ColumnDecode {
        index: column.to_owned(),
        source: source.into(),
    }
}

/// A decoded [`ScriptRecord`] read from a `script_ops` row.
struct ScriptOpRow(ScriptRecord);

impl<'r> sqlx::FromRow<'r, SqliteRow> for ScriptOpRow {
    fn from_row(row: &'r SqliteRow) -> sqlx::Result<Self> {
        let op: i64 = row.try_get("op")?;
        let id = parse_uuid_column(row, "script_id")?;

        let record = match op {
            OP_CREATE => ScriptRecord::Create(decode_script_columns(row, id)?),
            OP_DELETE => ScriptRecord::Delete(id),
            OP_UPDATE => ScriptRecord::Update(decode_script_columns(row, id)?),
            other => {
                return Err(column_decode_error("op", format!("unknown script_ops op {other}")));
            }
        };

        Ok(Self(record))
    }
}

fn decode_script_columns(row: &SqliteRow, id: Uuid) -> sqlx::Result<Script> {
    let name: String = row
        .try_get::<Option<String>, _>("name")?
        .ok_or_else(|| column_decode_error("name", "missing name in script_ops"))?;
    let description: String = row
        .try_get::<Option<String>, _>("description")?
        .ok_or_else(|| column_decode_error("description", "missing description in script_ops"))?;
    let shebang: String = row
        .try_get::<Option<String>, _>("shebang")?
        .ok_or_else(|| column_decode_error("shebang", "missing shebang in script_ops"))?;
    let tags_json: &str = row
        .try_get::<Option<&str>, _>("tags_json")?
        .ok_or_else(|| column_decode_error("tags_json", "missing tags_json in script_ops"))?;
    let tags: Vec<String> = serde_json::from_str(tags_json)
        .map_err(|err| column_decode_error("tags_json", Box::new(err)))?;
    let script: String = row
        .try_get::<Option<String>, _>("script")?
        .ok_or_else(|| column_decode_error("script", "missing script in script_ops"))?;

    Ok(Script {
        id,
        name,
        description,
        shebang,
        tags,
        script,
    })
}

struct KeyedScriptOpRow {
    record_id: RecordId,
    record: ScriptRecord,
}

impl<'r> sqlx::FromRow<'r, SqliteRow> for KeyedScriptOpRow {
    fn from_row(row: &'r SqliteRow) -> sqlx::Result<Self> {
        Ok(Self {
            record_id: RecordId(row.try_get("record_id")?),
            record: ScriptOpRow::from_row(row)?.0,
        })
    }
}

async fn insert_script_row_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
    op: i64,
    script: &Script,
) -> Result<()> {
    let mut script_id_buf = [0u8; uuid::fmt::Hyphenated::LENGTH];
    let script_id_str = &*script.id.as_hyphenated().encode_lower(&mut script_id_buf);
    let tags_json = serde_json::to_string(&script.tags)?;

    db::query(
        "insert or ignore into script_ops (
             record_id, op, script_id, name, description, shebang, tags_json, script
         ) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )
    .bind(record_id.0.as_bytes().as_slice())
    .bind(op)
    .bind(script_id_str)
    .bind(script.name.as_str())
    .bind(script.description.as_str())
    .bind(script.shebang.as_str())
    .bind(tags_json.as_str())
    .bind(script.script.as_str())
    .execute(&mut **tx)
    .await?;

    Ok(())
}

/// Inserts a decoded [`ScriptRecord`] into `script_ops` inside `tx`.
pub(crate) async fn insert_record_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    record_id: RecordId,
    record: &ScriptRecord,
) -> Result<()> {
    match record {
        ScriptRecord::Create(script) => {
            insert_script_row_in_tx(tx, record_id, OP_CREATE, script).await
        }
        ScriptRecord::Update(script) => {
            insert_script_row_in_tx(tx, record_id, OP_UPDATE, script).await
        }
        ScriptRecord::Delete(id) => {
            let mut script_id_buf = [0u8; uuid::fmt::Hyphenated::LENGTH];
            let script_id_str = &*id.as_hyphenated().encode_lower(&mut script_id_buf);
            db::query(
                "insert or ignore into script_ops (
                     record_id, op, script_id, name, description, shebang, tags_json, script
                 ) values (?1, ?2, ?3, null, null, null, null, null)",
            )
            .bind(record_id.0.as_bytes().as_slice())
            .bind(OP_DELETE)
            .bind(script_id_str)
            .execute(&mut **tx)
            .await?;

            Ok(())
        }
    }
}

/// Loads decoded script mutation records for the requested `ids` from `script_ops`.
#[cfg_attr(not(feature = "sync"), allow(dead_code))]
pub(crate) async fn load_records_by_ids(
    pool: &SqlitePool,
    ids: impl IntoIterator<Item = RecordId>,
) -> Result<HashMap<RecordId, ScriptRecord>> {
    let Some(encoded) = encode_record_ids_json(ids) else {
        return Ok(HashMap::new());
    };

    let mut rows = pin!(
        db::query_as::<_, KeyedScriptOpRow>(concat!(
            "select record_id, op, script_id, name, description, shebang, tags_json, script
             from script_ops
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

#[derive(Default)]
struct FoldedScripts {
    by_id: HashMap<Uuid, Script>,
    name_to_id: HashMap<String, Uuid>,
}

impl FoldedScripts {
    fn apply(&mut self, record: ScriptRecord) {
        match record {
            ScriptRecord::Create(script) => {
                if self.by_id.contains_key(&script.id) || self.name_to_id.contains_key(&script.name)
                {
                    return;
                }
                self.name_to_id.insert(script.name.clone(), script.id);
                self.by_id.insert(script.id, script);
            }
            ScriptRecord::Update(script) => {
                if !self.by_id.contains_key(&script.id) {
                    return;
                }
                if self.name_to_id.get(&script.name).is_some_and(|&owner| owner != script.id) {
                    return;
                }
                if let Some(existing) = self.by_id.get_mut(&script.id) {
                    if existing.name != script.name {
                        self.name_to_id.remove(&existing.name);
                        self.name_to_id.insert(script.name.clone(), script.id);
                    }
                    *existing = script;
                }
            }
            ScriptRecord::Delete(id) => {
                if let Some(removed) = self.by_id.remove(&id) {
                    self.name_to_id.remove(&removed.name);
                }
            }
        }
    }

    fn into_sorted_vec(self) -> Vec<Script> {
        let mut scripts: Vec<Script> = self.by_id.into_values().collect();
        scripts.sort_by(|a, b| a.name.cmp(&b.name));
        scripts
    }

    fn take_by_name(mut self, name: &str) -> Option<Script> {
        let id = self.name_to_id.get(name).copied()?;
        self.by_id.remove(&id)
    }

    #[cfg(test)]
    fn take_by_id(mut self, id: Uuid) -> Option<Script> {
        self.by_id.remove(&id)
    }
}

const SCRIPT_OPS_QUERY: &str = "select o.op, o.script_id, o.name, o.description, o.shebang, \
                                o.tags_json, o.script
                                from script_ops o
                                join store s on s.id = o.record_id
                                where s.skipped is null
                                order by s.timestamp asc, s.idx asc, s.id asc";

/// Store for reading and appending script records in `store.db`.
#[derive(Debug, Clone)]
pub struct ScriptStore {
    store: SqliteStore,
    host_id: HostId,
}

impl ScriptStore {
    /// Creates a script store backed by `store` for local writes attributed to `host_id`.
    #[must_use]
    pub const fn new(store: SqliteStore, host_id: HostId) -> Self {
        Self { store, host_id }
    }

    async fn append_record(&self, record: &ScriptRecord) -> Result<()> {
        let mut append = self
            .store
            .begin_local_append(self.host_id, &RecordTag::Script, &RecordVersion::V0)
            .await?;
        let appended = append.append().await?;
        insert_record_in_tx(appended.tx, appended.id, record).await?;
        append.commit().await
    }

    /// Appends a script creation record.
    pub async fn create(&self, mut script: Script) -> Result<()> {
        script.tags.sort_unstable();
        self.append_record(&ScriptRecord::Create(script)).await
    }

    /// Appends a script update record.
    pub async fn update(&self, mut script: Script) -> Result<()> {
        script.tags.sort_unstable();
        self.append_record(&ScriptRecord::Update(script)).await
    }

    /// Appends a script deletion record for `id`.
    pub async fn delete(&self, id: Uuid) -> Result<()> {
        self.append_record(&ScriptRecord::Delete(id)).await
    }

    async fn load_folded(&self) -> Result<FoldedScripts> {
        let mut rows = pin!(
            db::query_as::<_, ScriptOpRow>(SCRIPT_OPS_QUERY).fetch(self.store.sqlite().pool())
        );
        let mut folded = FoldedScripts::default();
        while let Some(row) = rows.try_next().await? {
            folded.apply(row.0);
        }
        Ok(folded)
    }

    /// Returns all active scripts sorted by name.
    pub async fn list(&self) -> Result<Vec<Script>> {
        Ok(self.load_folded().await?.into_sorted_vec())
    }

    /// Returns the active script with `name`, if one exists.
    pub async fn get_by_name(&self, name: &str) -> Result<Option<Script>> {
        Ok(self.load_folded().await?.take_by_name(name))
    }

    /// Returns the active script with `id`, if one exists.
    #[cfg(test)]
    pub(crate) async fn get_by_id(&self, id: Uuid) -> Result<Option<Script>> {
        Ok(self.load_folded().await?.take_by_id(id))
    }

    /// Returns every decoded script mutation record in replay order.
    #[cfg(test)]
    pub(crate) async fn scripts(&self) -> Result<Vec<ScriptRecord>> {
        let mut rows = pin!(
            db::query_as::<_, ScriptOpRow>(SCRIPT_OPS_QUERY).fetch(self.store.sqlite().pool())
        );
        let mut records = Vec::new();
        while let Some(row) = rows.try_next().await? {
            records.push(row.0);
        }
        Ok(records)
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
    use uuid::Uuid;

    use super::{Script, ScriptOpRow, ScriptRecord, ScriptStore, insert_record_in_tx};
    use crate::record::newest_record_cases::{Arrival, KeyWrite, NewestRecordCase};
    use crate::record::sqlite_store::SqliteStore;
    use crate::settings::test_local_timeout;

    #[fixture]
    async fn sqlite_store() -> SqliteStore {
        SqliteStore::in_memory(test_local_timeout()).await.unwrap()
    }

    async fn read_script_op(store: &SqliteStore, record_id: RecordId) -> ScriptRecord {
        let row: ScriptOpRow = db::query_as(
            "select op, script_id, name, description, shebang, tags_json, script
             from script_ops
             where record_id = ?1",
        )
        .bind(record_id.0.as_bytes().as_slice())
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap();

        row.0
    }

    #[rstest]
    #[case::create(
        ScriptRecord::Create(
            Script::builder()
                .id(Uuid::parse_str("0195c825a35f7982bdb016168881cbc6").unwrap())
                .name("test".to_owned())
                .description("test".to_owned())
                .shebang("test".to_owned())
                .tags(vec!["test".to_owned()])
                .script("test".to_owned())
                .build(),
        ),
        &[
            204, 0, 196, 65, 150, 217, 36, 48, 49, 57, 53, 99, 56, 50, 53, 45, 97, 51, 53, 102, 45,
            55, 57, 56, 50, 45, 98, 100, 98, 48, 45, 49, 54, 49, 54, 56, 56, 56, 49, 99, 98, 99,
            54, 164, 116, 101, 115, 116, 164, 116, 101, 115, 116, 164, 116, 101, 115, 116, 145,
            164, 116, 101, 115, 116, 164, 116, 101, 115, 116,
        ],
    )]
    #[case::delete(
        ScriptRecord::Delete(Uuid::parse_str("0195c825a35f7982bdb016168881cbc6").unwrap()),
        &[
            204, 1, 217, 36, 48, 49, 57, 53, 99, 56, 50, 53, 45, 97, 51, 53, 102, 45, 55, 57, 56,
            50, 45, 98, 100, 98, 48, 45, 49, 54, 49, 54, 56, 56, 56, 49, 99, 98, 99, 54,
        ],
    )]
    #[case::update(
        ScriptRecord::Update(
            Script::builder()
                .id(Uuid::parse_str("0195c825a35f7982bdb016168881cbc6").unwrap())
                .name("test".to_owned())
                .description("test".to_owned())
                .shebang("test".to_owned())
                .tags(vec!["test".to_owned(), "test2".to_owned()])
                .script("test".to_owned())
                .build(),
        ),
        &[
            204, 2, 196, 71, 150, 217, 36, 48, 49, 57, 53, 99, 56, 50, 53, 45, 97, 51, 53, 102, 45,
            55, 57, 56, 50, 45, 98, 100, 98, 48, 45, 49, 54, 49, 54, 56, 56, 56, 49, 99, 98, 99,
            54, 164, 116, 101, 115, 116, 164, 116, 101, 115, 116, 164, 116, 101, 115, 116, 146,
            164, 116, 101, 115, 116, 165, 116, 101, 115, 116, 50, 164, 116, 101, 115, 116,
        ],
    )]
    fn script_record_wire_format_matches_snapshot(
        #[case] record: ScriptRecord,
        #[case] snapshot: &[u8],
    ) {
        let serialized = record.serialize().unwrap();
        assert_eq!(serialized.0.as_slice(), snapshot);

        let decoded =
            ScriptRecord::deserialize(&DecryptedData(snapshot.to_vec()), &RecordVersion::V0)
                .unwrap();
        assert_eq!(decoded, record);
    }

    #[rstest]
    #[case::empty(&[])]
    #[case::wrong_array_len(&[0x95])]
    #[case::truncated_string(&[0x96, 0xa5, b'a', b'b'])]
    #[case::invalid_utf8(&[0x96, 0xa2, 0xff, 0xfe])]
    #[case::invalid_uuid(&[0x96, 0xa3, b'b', b'a', b'd', 0xa0, 0xa0, 0xa0, 0x90, 0xa0])]
    #[case::oversized_tags_len(&[
        0x96, 0xd9, 36,
        b'0', b'1', b'9', b'5', b'c', b'8', b'2', b'5', b'-',
        b'a', b'3', b'5', b'f', b'-',
        b'7', b'9', b'8', b'2', b'-',
        b'b', b'd', b'b', b'0', b'-',
        b'1', b'6', b'1', b'6', b'8', b'8', b'8', b'1', b'c', b'b', b'c', b'6',
        0xa0, 0xa0, 0xa0,
        0xdd, 0xff, 0xff, 0xff, 0xff,
    ])]
    fn script_deserialize_rejects_corrupt_bytes_without_panicking(#[case] bytes: &[u8]) {
        assert!(Script::deserialize(bytes).is_err());
    }

    #[rstest]
    fn script_record_serialize_for_version_supports_only_v0() {
        let record = ScriptRecord::Delete(Uuid::new_v4());

        assert_eq!(
            record.serialize_for_version(&RecordVersion::V0).unwrap(),
            record.serialize().unwrap()
        );
        assert!(record.serialize_for_version(&RecordVersion::V1).is_err());
    }

    #[rstest]
    fn script_record_deserialize_validates_bin_len_and_trailing_bytes() {
        let create = ScriptRecord::Create(
            Script::builder().name("a".to_owned()).script("echo a".to_owned()).build(),
        );
        let mut with_trailing = create.serialize().unwrap().0;
        with_trailing.push(0x00);
        assert!(
            ScriptRecord::deserialize(&DecryptedData(with_trailing), &RecordVersion::V0).is_err()
        );

        let mut delete_with_trailing = ScriptRecord::Delete(Uuid::new_v4()).serialize().unwrap().0;
        delete_with_trailing.push(0x00);
        assert!(
            ScriptRecord::deserialize(&DecryptedData(delete_with_trailing), &RecordVersion::V0)
                .is_err()
        );
    }

    fn arb_script() -> impl Strategy<Value = Script> {
        (
            any::<[u8; 16]>(),
            any::<String>(),
            any::<String>(),
            any::<String>(),
            prop::collection::vec(any::<String>(), 0..6),
            any::<String>(),
        )
            .prop_map(|(bytes, name, description, shebang, mut tags, script)| {
                tags.sort();
                Script {
                    id: Uuid::from_bytes(bytes),
                    name,
                    description,
                    shebang,
                    tags,
                    script,
                }
            })
    }

    fn arb_script_record() -> impl Strategy<Value = ScriptRecord> {
        prop_oneof![
            arb_script().prop_map(ScriptRecord::Create),
            arb_script().prop_map(ScriptRecord::Update),
            any::<[u8; 16]>().prop_map(|bytes| ScriptRecord::Delete(Uuid::from_bytes(bytes))),
        ]
    }

    #[rstest]
    fn script_record_round_trips_losslessly() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let store = runtime.block_on(SqliteStore::in_memory(test_local_timeout())).unwrap();

        proptest!(ProptestConfig::with_cases(48), |(record in arb_script_record())| {
            let encoded = record.serialize().unwrap();
            let decoded = ScriptRecord::deserialize(&encoded, &RecordVersion::V0).unwrap();
            prop_assert_eq!(&decoded, &record);

            let stored = runtime.block_on(async {
                let record_id = RecordId(uuid_v7());
                let mut tx = store.sqlite().pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
                insert_record_in_tx(&mut tx, record_id, &decoded).await.unwrap();
                tx.commit().await.unwrap();
                read_script_op(&store, record_id).await
            });

            let reencoded = stored.serialize().unwrap();
            prop_assert_eq!(&reencoded, &encoded);
            let roundtripped = ScriptRecord::deserialize(&reencoded, &RecordVersion::V0).unwrap();
            prop_assert_eq!(&roundtripped, &record);
        });
    }

    #[rstest]
    #[tokio::test]
    async fn script_store_create_update_delete_and_get_by_name(
        #[future(awt)] sqlite_store: SqliteStore,
    ) {
        let store = ScriptStore::new(sqlite_store, HostId(uuid_v7()));

        let first = Script::builder()
            .name("deploy".to_owned())
            .description("Deploy app".to_owned())
            .shebang("#!/usr/bin/env bash".to_owned())
            .tags(vec!["prod".to_owned(), "ops".to_owned()])
            .script("echo deploy".to_owned())
            .build();
        let second = Script::builder()
            .name("cleanup".to_owned())
            .description("Clean tmp".to_owned())
            .shebang("#!/bin/sh".to_owned())
            .tags(vec!["local".to_owned()])
            .script("rm -rf /tmp/demo".to_owned())
            .build();

        store.create(first.clone()).await.unwrap();
        store.create(second.clone()).await.unwrap();

        // Tags are stored in sorted order to match wire serialization.
        let mut expected_first = first.clone();
        expected_first.tags.sort();
        assert_eq!(store.get_by_id(first.id).await.unwrap(), Some(expected_first));

        let mut updated_first = first.clone();
        updated_first.name = "release".to_owned();
        updated_first.description = "Release app".to_owned();
        updated_first.tags = vec!["ci".to_owned(), "release".to_owned()];
        updated_first.script = "echo release".to_owned();

        store.update(updated_first.clone()).await.unwrap();
        store.delete(second.id).await.unwrap();

        assert_eq!(store.list().await.unwrap(), vec![updated_first.clone()]);
        assert_eq!(store.get_by_name("deploy").await.unwrap(), None);
        assert_eq!(store.get_by_name("cleanup").await.unwrap(), None);
        assert_eq!(store.get_by_name("release").await.unwrap(), Some(updated_first.clone()));
        assert_eq!(store.get_by_id(first.id).await.unwrap(), Some(updated_first));
        assert_eq!(store.get_by_id(second.id).await.unwrap(), None);
        assert_eq!(store.scripts().await.unwrap().len(), 4);
    }

    #[rstest]
    #[tokio::test]
    async fn script_store_shows_newest_record_for_each_script(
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
        let created =
            Script::builder().name("deploy".to_owned()).script("created".to_owned()).build();
        let create = Record::builder()
            .idx(0)
            .host(Host::new(HostId(uuid_v7())))
            .timestamp(1)
            .version(RecordVersion::V0)
            .tag(RecordTag::Script)
            .data(ScriptRecord::Create(created.clone()).serialize().unwrap())
            .build();
        sqlite_store.push_synced_small_tag_record(create).await.unwrap();

        case.store(&sqlite_store, &RecordTag::Script, &RecordVersion::V0, arrival, |write| {
            let record = match write {
                KeyWrite::Set(body) => ScriptRecord::Update(Script {
                    script: body.to_owned(),
                    ..created.clone()
                }),
                KeyWrite::Delete => ScriptRecord::Delete(created.id),
            };
            record.serialize().unwrap()
        })
        .await;

        let store = ScriptStore::new(sqlite_store, HostId(uuid_v7()));
        let script = store.get_by_name("deploy").await.unwrap();
        assert_eq!(script.map(|script| script.script), case.expected().map(str::to_owned));
    }

    #[rstest]
    #[tokio::test]
    async fn script_store_fold_enforces_unique_id_and_name(
        #[future(awt)] sqlite_store: SqliteStore,
    ) {
        let store = ScriptStore::new(sqlite_store, HostId(uuid_v7()));

        let alpha =
            Script::builder().name("alpha".to_owned()).script("echo alpha".to_owned()).build();
        let beta = Script::builder().name("beta".to_owned()).script("echo beta".to_owned()).build();
        let dup_name =
            Script::builder().name("alpha".to_owned()).script("echo dup".to_owned()).build();
        let dup_id = Script::builder()
            .id(alpha.id)
            .name("gamma".to_owned())
            .script("echo dup-id".to_owned())
            .build();

        store.create(alpha.clone()).await.unwrap();
        store.create(beta.clone()).await.unwrap();
        store.create(dup_name.clone()).await.unwrap();
        store.create(dup_id).await.unwrap();

        // Attempting to rename beta onto alpha's name is ignored if alpha holds that name.
        let mut conflicting_update = beta.clone();
        conflicting_update.name = "alpha".to_owned();
        store.update(conflicting_update).await.unwrap();

        assert_eq!(store.list().await.unwrap(), vec![alpha.clone(), beta.clone()]);
        assert_eq!(store.get_by_id(dup_name.id).await.unwrap(), None);
        assert_eq!(store.get_by_name("gamma").await.unwrap(), None);

        // Deleting alpha frees its name for a subsequent rename of beta.
        store.delete(alpha.id).await.unwrap();
        let mut renamed_beta = beta.clone();
        renamed_beta.name = "alpha".to_owned();
        store.update(renamed_beta.clone()).await.unwrap();

        assert_eq!(store.list().await.unwrap(), vec![renamed_beta.clone()]);
        assert_eq!(store.get_by_name("alpha").await.unwrap(), Some(renamed_beta));
    }
}
