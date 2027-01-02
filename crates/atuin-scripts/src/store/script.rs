use atuin_domain::record::DecryptedData;
use easy_cast::Conv;
use eyre::{Result, bail, ensure, eyre};
use rmp::decode::{self, Bytes};
use rmp::encode;
use typed_builder::TypedBuilder;
use uuid::Uuid;

pub const SCRIPT_LEN: usize = 20000; // 20kb max total len

#[derive(Debug, Clone, PartialEq, Eq, TypedBuilder, sqlx::FromRow)]
/// A script is a set of commands that can be run, with the specified shebang
pub struct Script {
    /// The id of the script
    #[builder(default = uuid::Uuid::new_v4())]
    #[sqlx(try_from = "String")]
    pub id: Uuid,

    /// The name of the script
    pub name: String,

    /// The description of the script
    #[builder(default = String::new())]
    pub description: String,

    /// The interpreter of the script
    #[builder(default = String::new())]
    pub shebang: String,

    /// The tags of the script
    ///
    /// Not a column on `scripts`; populated from a separate `script_tags` query.
    #[builder(default = Vec::new())]
    #[sqlx(skip)]
    pub tags: Vec<String>,

    /// The script content
    pub script: String,
}

impl Script {
    pub fn serialize(&self) -> Result<DecryptedData> {
        // sort the tags first, to ensure consistent ordering
        let mut tags = self.tags.clone();
        tags.sort();

        let mut output = vec![];

        encode::write_array_len(&mut output, 6)?;
        encode::write_str(&mut output, &self.id.to_string())?;
        encode::write_str(&mut output, &self.name)?;
        encode::write_str(&mut output, &self.description)?;
        encode::write_str(&mut output, &self.shebang)?;
        encode::write_array_len(&mut output, u32::conv(self.tags.len()))?;

        for tag in &tags {
            encode::write_str(&mut output, tag)?;
        }

        encode::write_str(&mut output, &self.script)?;

        Ok(DecryptedData(output))
    }

    pub fn deserialize(bytes: &[u8]) -> Result<Self> {
        fn error_report<E: std::fmt::Debug>(err: E) -> eyre::Report {
            eyre!("{err:?}")
        }

        let mut bytes = decode::Bytes::new(bytes);
        let nfields = decode::read_array_len(&mut bytes).map_err(error_report)?;

        ensure!(nfields == 6, "too many entries in v0 script record");

        let bytes = bytes.remaining_slice();

        let (id, bytes) = decode::read_str_from_slice(bytes).map_err(error_report)?;
        let (name, bytes) = decode::read_str_from_slice(bytes).map_err(error_report)?;
        let (description, bytes) = decode::read_str_from_slice(bytes).map_err(error_report)?;
        let (shebang, bytes) = decode::read_str_from_slice(bytes).map_err(error_report)?;

        let mut bytes = Bytes::new(bytes);
        let tags_len = decode::read_array_len(&mut bytes).map_err(error_report)?;

        let mut bytes = bytes.remaining_slice();

        let mut tags = Vec::new();
        for _ in 0..tags_len {
            let (tag, remaining) = decode::read_str_from_slice(bytes).map_err(error_report)?;
            tags.push(tag.to_owned());
            bytes = remaining;
        }

        let (script, bytes) = decode::read_str_from_slice(bytes).map_err(error_report)?;

        if !bytes.is_empty() {
            bail!("trailing bytes in encoded script record. malformed");
        }

        Ok(Self {
            id: Uuid::parse_str(id)?,
            name: name.to_owned(),
            description: description.to_owned(),
            shebang: shebang.to_owned(),
            tags,
            script: script.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use atuin_domain::record::RecordVersion;
    use rstest::rstest;

    use super::*;
    use crate::store::record::ScriptRecord;

    #[rstest]
    fn deserialize_rejects_empty_and_truncated_payloads_without_panicking() {
        assert!(Script::deserialize(&[]).is_err());

        let valid = Script::builder()
            .name("hello".to_owned())
            .description("desc".to_owned())
            .shebang("#!/bin/sh".to_owned())
            .tags(vec!["tag1".to_owned(), "tag2".to_owned()])
            .script("echo hi".to_owned())
            .build()
            .serialize()
            .unwrap();

        for len in 0..valid.0.len() {
            assert!(
                Script::deserialize(&valid.0[..len]).is_err(),
                "expected error for truncated script payload of length {len}"
            );
        }
    }

    #[rstest]
    fn deserialize_rejects_wrong_types_invalid_utf8_and_invalid_uuid() {
        // Non-array top-level value
        let mut non_array = Vec::new();
        encode::write_u8(&mut non_array, 42).unwrap();
        assert!(Script::deserialize(&non_array).is_err());

        // Valid 6-element array with invalid UTF-8 in name field
        let mut bad_utf8 = Vec::new();
        encode::write_array_len(&mut bad_utf8, 6).unwrap();
        encode::write_str(&mut bad_utf8, &Uuid::new_v4().to_string()).unwrap();
        encode::write_str_len(&mut bad_utf8, 2).unwrap();
        bad_utf8.extend_from_slice(&[0xff, 0xfe]);
        assert!(Script::deserialize(&bad_utf8).is_err());

        // Valid 6-element array with non-UUID id string
        let mut bad_uuid = Vec::new();
        encode::write_array_len(&mut bad_uuid, 6).unwrap();
        encode::write_str(&mut bad_uuid, "not-a-uuid").unwrap();
        encode::write_str(&mut bad_uuid, "name").unwrap();
        encode::write_str(&mut bad_uuid, "desc").unwrap();
        encode::write_str(&mut bad_uuid, "").unwrap();
        encode::write_array_len(&mut bad_uuid, 0).unwrap();
        encode::write_str(&mut bad_uuid, "echo ok").unwrap();
        assert!(Script::deserialize(&bad_uuid).is_err());

        // Malicious huge tags_len with truncated remainder fails immediately without OOM/panic
        let mut huge_tags = Vec::new();
        encode::write_array_len(&mut huge_tags, 6).unwrap();
        encode::write_str(&mut huge_tags, &Uuid::new_v4().to_string()).unwrap();
        encode::write_str(&mut huge_tags, "name").unwrap();
        encode::write_str(&mut huge_tags, "desc").unwrap();
        encode::write_str(&mut huge_tags, "").unwrap();
        encode::write_array_len(&mut huge_tags, u32::MAX).unwrap();
        assert!(Script::deserialize(&huge_tags).is_err());

        // Through ScriptRecord::deserialize (Create and Update)
        let truncated_create = DecryptedData(vec![0xcc, 0x00, 0xc4, 0x00]);
        assert!(ScriptRecord::deserialize(&truncated_create, &RecordVersion::V0).is_err());

        let mut bad_update = Vec::new();
        encode::write_u8(&mut bad_update, 2).unwrap();
        encode::write_bin(&mut bad_update, &bad_uuid).unwrap();
        assert!(ScriptRecord::deserialize(&DecryptedData(bad_update), &RecordVersion::V0).is_err());
    }
}
