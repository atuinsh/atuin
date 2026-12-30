use rusqlite::types::{ToSqlOutput, ValueRef};
use serde::Serialize;
use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::sqlite::{SqliteArgumentsBuffer, SqliteTypeInfo};
use sqlx::{Encode, Sqlite, Type};
use uuid::Uuid;

use crate::ai_session::{NativeSessionId, SourceId};

/// Represents a key we use for the `source_key`, `parent_source_key` and `parent_session_key`.
///
/// Note that internally the data representation is super janky. We encode UUIDs as plain bytes, but
/// then there's other types of IDs, such as our internal synthetic ones `syn-<id...>`, which we
/// encode as strings.
///
/// This type is supposed to present you with a more-or-less stable opaque type into that.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum IdKey<'a> {
    Uuid(#[serde(with = "uuid::serde::simple")] Uuid),
    Text(&'a str),
}

impl<'a> IdKey<'a> {
    fn new(id: &'a str) -> Self {
        let mut canonical = Uuid::encode_buffer();
        match Uuid::try_parse(id) {
            Ok(uuid) if uuid.hyphenated().encode_lower(&mut canonical) == id => Self::Uuid(uuid),
            _ => Self::Text(id),
        }
    }
}

impl<'a> From<&'a SourceId> for IdKey<'a> {
    fn from(id: &'a SourceId) -> Self {
        Self::new(id.as_ref())
    }
}

impl<'a> From<&'a NativeSessionId> for IdKey<'a> {
    fn from(id: &'a NativeSessionId) -> Self {
        Self::new(id.as_ref())
    }
}

impl Type<Sqlite> for IdKey<'_> {
    fn type_info() -> SqliteTypeInfo {
        <str as Type<Sqlite>>::type_info()
    }

    fn compatible(ty: &SqliteTypeInfo) -> bool {
        // Text or blob: a key is one or the other.
        <[u8] as Type<Sqlite>>::compatible(ty)
    }
}

impl Encode<'_, Sqlite> for IdKey<'_> {
    fn encode_by_ref(&self, args: &mut SqliteArgumentsBuffer) -> Result<IsNull, BoxDynError> {
        match self {
            Self::Uuid(uuid) => {
                <Vec<u8> as Encode<'_, Sqlite>>::encode(uuid.as_bytes().to_vec(), args)
            }
            Self::Text(text) => <String as Encode<'_, Sqlite>>::encode((*text).to_owned(), args),
        }
    }
}

impl rusqlite::ToSql for IdKey<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match self {
            Self::Uuid(uuid) => ValueRef::Blob(uuid.as_bytes()),
            Self::Text(text) => ValueRef::Text(text.as_bytes()),
        }))
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::IdKey;

    #[rstest]
    #[case::uuid("0191d3c5-8a3e-7d1c-9f00-1a2b3c4d5e6f", true)]
    #[case::uppercase("0191D3C5-8A3E-7D1C-9F00-1A2B3C4D5E6F", false)]
    #[case::simple("0191d3c58a3e7d1c9f001a2b3c4d5e6f", false)]
    #[case::braced("{0191d3c5-8a3e-7d1c-9f00-1a2b3c4d5e6f}", false)]
    #[case::urn("urn:uuid:0191d3c5-8a3e-7d1c-9f00-1a2b3c4d5e6f", false)]
    #[case::synthetic("syn-0191d3c5-8a3e-7d1c-9f00-1a2b3c4d5e6f", false)]
    #[case::empty("", false)]
    fn packs_only_a_uuid_that_reads_back_as_the_same_text(#[case] id: &str, #[case] packed: bool) {
        assert_eq!(matches!(IdKey::new(id), IdKey::Uuid(_)), packed);
    }

    #[rstest]
    #[case::uuid(
        "0191d3c5-8a3e-7d1c-9f00-1a2b3c4d5e6f",
        json!({"uuid": "0191d3c58a3e7d1c9f001a2b3c4d5e6f"})
    )]
    #[case::text("syn-1", json!({"text": "syn-1"}))]
    fn serializes_as_its_bytes_in_hex_or_its_text(
        #[case] id: &str,
        #[case] expected: serde_json::Value,
    ) {
        assert_eq!(serde_json::to_value(IdKey::new(id)).unwrap(), expected);
    }
}
