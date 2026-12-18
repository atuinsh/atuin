//! Tests for the history record formats and their decoding.

use super::*;

fn assert_record_roundtrip(record: &HistoryRecord, expected_bytes: &[u8]) {
    let serialized = record.serialize().expect("failed to serialize history");
    assert_eq!(serialized.0, expected_bytes);

    let deserialized = HistoryRecord::deserialize(&serialized, &Version::LATEST.record_version())
        .expect("failed to deserialize HistoryRecord");
    assert_eq!(&deserialized, record);

    let deserialized = HistoryRecord::deserialize(
        &DecryptedData(Vec::from(expected_bytes)),
        &Version::LATEST.record_version(),
    )
    .expect("failed to deserialize HistoryRecord");
    assert_eq!(&deserialized, record);
}

#[rstest]
#[case::create(
    HistoryRecord::Create(History {
        id: "018cd4fe81757cd2aee65cd7861f9c81".parse().unwrap(),
        timestamp: "2024-01-04T00:00:00.000000+00:00".parse::<jiff::Timestamp>().unwrap(),
        duration: 100,
        exit: 0,
        command: "ls".to_owned(),
        cwd: "/Users/ellie/src/github.com/atuinsh/atuin".to_owned(),
        session: "018cd4fead897597852527a31c998059".to_owned(),
        cmd_origin: CmdOrigin::try_from("boop:ellie").unwrap(),
        author: "ellie".to_owned(),
        intent: None,
        deleted_at: None,
        shell: Some("bash".to_owned()),
        author_kind: None,
    }),
    vec![
        204, 0, 196, 154, 205, 0, 2, 157, 217, 32, 48, 49, 56, 99, 100, 52, 102, 101, 56, 49,
        55, 53, 55, 99, 100, 50, 97, 101, 101, 54, 53, 99, 100, 55, 56, 54, 49, 102, 57, 99,
        56, 49, 207, 23, 166, 251, 212, 181, 82, 0, 0, 100, 0, 162, 108, 115, 217, 41, 47, 85,
        115, 101, 114, 115, 47, 101, 108, 108, 105, 101, 47, 115, 114, 99, 47, 103, 105, 116,
        104, 117, 98, 46, 99, 111, 109, 47, 97, 116, 117, 105, 110, 115, 104, 47, 97, 116, 117,
        105, 110, 217, 32, 48, 49, 56, 99, 100, 52, 102, 101, 97, 100, 56, 57, 55, 53, 57, 55,
        56, 53, 50, 53, 50, 55, 97, 51, 49, 99, 57, 57, 56, 48, 53, 57, 170, 98, 111, 111, 112,
        58, 101, 108, 108, 105, 101, 192, 165, 101, 108, 108, 105, 101, 192, 164, 98, 97, 115,
        104, 192,
    ]
)]
#[case::delete(
    HistoryRecord::Delete("018cd4fe81757cd2aee65cd7861f9c81".parse().unwrap()),
    vec![
        204, 1, 217, 32, 48, 49, 56, 99, 100, 52, 102, 101, 56, 49, 55, 53, 55, 99, 100, 50,
        97, 101, 101, 54, 53, 99, 100, 55, 56, 54, 49, 102, 57, 99, 56, 49,
    ]
)]
fn test_serialize_deserialize(#[case] record: HistoryRecord, #[case] expected_bytes: Vec<u8>) {
    assert_record_roundtrip(&record, &expected_bytes);
}

#[rstest]
#[case::v0(RecordVersion::V0)]
#[case::v1(RecordVersion::V1)]
#[case::v2(RecordVersion::V2)]
fn history_record_serialize_for_version_round_trips(
    #[from(sample_history)] mut history: History,
    #[case] version: RecordVersion,
) {
    history.author = "claude-code".to_owned();
    history.intent = Some("check status".to_owned());
    history.shell = Some("zsh".to_owned());
    history.author_kind = Some(AuthorKind::Agent);

    let id = history.id;
    let create = HistoryRecord::Create(history);
    let encoded_create = create.serialize_for_version(&version).unwrap();
    let decoded_create = HistoryRecord::deserialize(&encoded_create, &version).unwrap();
    let HistoryRecord::Create(history) = create else {
        unreachable!();
    };
    let expected_history = match version {
        RecordVersion::V0 => History {
            author: history.cmd_origin.user().to_string(),
            intent: None,
            shell: None,
            author_kind: None,
            ..history
        },
        RecordVersion::V1 => History {
            shell: None,
            author_kind: None,
            ..history
        },
        RecordVersion::V2 => history,
        _ => unreachable!(),
    };
    assert_eq!(decoded_create, HistoryRecord::Create(expected_history));

    let delete = HistoryRecord::Delete(id);
    let encoded_delete = delete.serialize_for_version(&version).unwrap();
    assert_eq!(encoded_delete, delete.serialize().unwrap());
    let decoded_delete = HistoryRecord::deserialize(&encoded_delete, &version).unwrap();
    assert_eq!(decoded_delete, delete);
}

#[rstest]
#[case::v3(RecordVersion::V3)]
#[case::other(RecordVersion::Other("v99".to_owned()))]
fn history_record_serialize_for_version_rejects_unknown_version(
    #[from(sample_history)] history: History,
    #[case] version: RecordVersion,
) {
    let id = history.id;
    let create = HistoryRecord::Create(history);
    assert!(create.serialize_for_version(&version).is_err());

    let delete = HistoryRecord::Delete(id);
    assert!(delete.serialize_for_version(&version).is_err());
}

#[rstest]
#[tokio::test]
async fn decode_synced_history_record_classifies_skips() {
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let key = paseto_v4::Key::from([0x33u8; 32]);
    let other_key = paseto_v4::Key::from([0x44u8; 32]);

    let wrong_key = Record::builder()
        .host(Host::new(host_id))
        .idx(0)
        .tag(RecordTag::History)
        .version(RecordVersion::V2)
        .data(HistoryRecord::Create(history_n(1)).serialize().unwrap())
        .build()
        .encrypt(&other_key);
    let corrupt = Record::builder()
        .host(Host::new(host_id))
        .idx(1)
        .tag(RecordTag::History)
        .version(RecordVersion::V2)
        .data(DecryptedData(vec![0xff]))
        .build()
        .encrypt(&key);
    let unknown = Record::builder()
        .host(Host::new(host_id))
        .idx(2)
        .tag(RecordTag::History)
        .version(RecordVersion::V3)
        .data(DecryptedData(b"future".to_vec()))
        .build()
        .encrypt(&key);
    let key = DecryptionKey::new(key);

    assert_eq!(
        decode_synced_history_record(wrong_key, &key).skip_reason(),
        Some(SkipReason::WrongKey)
    );
    assert_eq!(
        decode_synced_history_record(corrupt, &key).skip_reason(),
        Some(SkipReason::Corrupt)
    );
    assert_eq!(
        decode_synced_history_record(unknown, &key).skip_reason(),
        Some(SkipReason::UnknownVersion)
    );
}

/// Raw fields of a history create payload. It covers encodings that [`History::encode_record`]
/// never writes, such as a nil author or a V1 intent field that holds nil.
#[derive(Debug, Clone)]
struct WireHistory {
    version: Version,
    id: [u8; 16],
    timestamp: u64,
    duration: i64,
    exit: i64,
    command: String,
    cwd: String,
    session: String,
    origin: String,
    deleted_at: Option<u64>,
    author: Option<String>,
    /// `None` leaves the field out of a V1 record.
    intent: Option<Option<String>>,
    shell: Option<String>,
    /// `None` leaves the field out of a V2 record.
    author_kind: Option<Option<u8>>,
    /// Nil fields that are appended after every field that this build knows.
    extra_fields: u32,
}

impl WireHistory {
    fn record_version(&self) -> RecordVersion {
        self.version.record_version()
    }

    fn encode(&self) -> DecryptedData {
        use atuin_common::rmp::encode;

        let known_fields = match self.version {
            Version::Zero => unreachable!("V0 records have no optional fields to test"),
            Version::One => 10 + u32::from(self.intent.is_some()),
            Version::Two => 12 + u32::from(self.author_kind.is_some()),
        };
        let mut inner = Vec::new();
        let mut id_buf = [0u8; uuid::fmt::Simple::LENGTH];
        encode::write_u16(&mut inner, self.version.as_int()).unwrap();
        encode::write_array_len(&mut inner, known_fields + self.extra_fields).unwrap();
        encode::write_str(
            &mut inner,
            uuid::Uuid::from_bytes(self.id).as_simple().encode_lower(&mut id_buf),
        )
        .unwrap();
        encode::write_u64(&mut inner, self.timestamp).unwrap();
        encode::write_sint(&mut inner, self.duration).unwrap();
        encode::write_sint(&mut inner, self.exit).unwrap();
        encode::write_str(&mut inner, &self.command).unwrap();
        encode::write_str(&mut inner, &self.cwd).unwrap();
        encode::write_str(&mut inner, &self.session).unwrap();
        encode::write_str(&mut inner, &self.origin).unwrap();
        encode::write_optional(&mut inner, self.deleted_at, encode::write_u64).unwrap();
        encode::write_optional(&mut inner, self.author.as_deref(), encode::write_str).unwrap();
        match self.version {
            Version::Zero => unreachable!(),
            Version::One => {
                if let Some(intent) = &self.intent {
                    encode::write_optional(&mut inner, intent.as_deref(), encode::write_str)
                        .unwrap();
                }
            }
            Version::Two => {
                let intent = self.intent.as_ref().and_then(Option::as_deref);
                encode::write_optional(&mut inner, intent, encode::write_str).unwrap();
                encode::write_optional(&mut inner, self.shell.as_deref(), encode::write_str)
                    .unwrap();
                if let Some(kind) = self.author_kind {
                    encode::write_optional(&mut inner, kind, |out, kind| {
                        encode::write_uint8(out, kind).map(|_marker| ())
                    })
                    .unwrap();
                }
            }
        }
        for _ in 0..self.extra_fields {
            encode::write_nil(&mut inner).unwrap();
        }

        let mut outer = Vec::with_capacity(inner.len() + 7);
        encode::write_u8(&mut outer, 0).unwrap();
        encode::write_bin(&mut outer, &inner).unwrap();
        DecryptedData(outer)
    }
}

#[fixture]
fn wire_v2() -> WireHistory {
    WireHistory {
        version: Version::Two,
        id: [7; 16],
        timestamp: 1_700_000_000_000_000_000,
        duration: 100,
        exit: 0,
        command: "ls".to_owned(),
        cwd: "/".to_owned(),
        session: "session".to_owned(),
        origin: "host:user".to_owned(),
        deleted_at: None,
        author: Some("user".to_owned()),
        intent: Some(None),
        shell: Some("zsh".to_owned()),
        author_kind: Some(Some(AuthorKind::User.as_u8())),
        extra_fields: 0,
    }
}

/// A V2 record that a newer build wrote with fields or values that this build doesn't know is
/// skipped as `unknown_version`, because storing only the known fields would drop the rest. A
/// record with a timestamp that the store can't hold is skipped as `corrupt`.
#[rstest]
#[case::known_13_fields(wire_v2(), None)]
#[case::known_12_fields(WireHistory { author_kind: None, ..wire_v2() }, None)]
#[case::extra_14th_field(
    WireHistory { extra_fields: 1, ..wire_v2() },
    Some(SkipReason::UnknownVersion)
)]
#[case::unknown_author_kind(
    WireHistory { author_kind: Some(Some(9)), ..wire_v2() },
    Some(SkipReason::UnknownVersion)
)]
#[case::timestamp_beyond_storable_range(
    WireHistory { timestamp: u64::MAX, ..wire_v2() },
    Some(SkipReason::Corrupt)
)]
#[case::deleted_at_beyond_storable_range(
    WireHistory { deleted_at: Some(u64::conv(i64::MAX) + 1), ..wire_v2() },
    Some(SkipReason::Corrupt)
)]
fn decode_unpacked_history_record_skips_unstorable_records(
    #[case] wire: WireHistory,
    #[case] expected: Option<SkipReason>,
) {
    let record = Record::builder()
        .host(Host::new(HostId(atuin_common::utils::uuid_v7())))
        .idx(0)
        .tag(RecordTag::History)
        .version(wire.record_version())
        .data(wire.encode())
        .build();
    assert_eq!(decode_unpacked_history_record(record).skip_reason(), expected);
}

/// Every create payload that decodes is stored, read back for upload, and encoded again to a
/// payload that decodes to the same entry. Entries that carry `deleted_at` come back blanked.
#[rstest]
fn stored_history_round_trips_wire_encodings() {
    use proptest::prelude::*;

    fn arb_wire() -> impl Strategy<Value = WireHistory> {
        let core = (
            any::<[u8; 16]>(),
            0..=u64::conv(i64::MAX),
            any::<i64>(),
            any::<i64>(),
            any::<String>(),
            any::<String>(),
            any::<String>(),
            "[a-z:]{0,12}",
            prop::option::of(0..=u64::conv(i64::MAX)),
        );
        let optional = (
            prop_oneof![Just(Version::One), Just(Version::Two)],
            prop::option::of(any::<String>()),
            prop::option::of(prop::option::of(any::<String>())),
            prop::option::of(any::<String>()),
            prop::option::of(prop::option::of(prop_oneof![
                Just(AuthorKind::User.as_u8()),
                Just(AuthorKind::Agent.as_u8()),
            ])),
        );
        (core, optional).prop_map(
            |(
                (id, timestamp, duration, exit, command, cwd, session, origin, deleted_at),
                (version, author, intent, shell, author_kind),
            )| WireHistory {
                version,
                id,
                timestamp,
                duration,
                exit,
                command,
                cwd,
                session,
                origin,
                deleted_at,
                author,
                // A V2 record always has the intent field.
                intent: match version {
                    Version::Two => Some(intent.flatten()),
                    _ => intent,
                },
                shell,
                author_kind,
                extra_fields: 0,
            },
        )
    }

    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let store = runtime.block_on(SqliteStore::in_memory(test_local_timeout())).unwrap();
    let host_id = HostId(atuin_common::utils::uuid_v7());
    let series = RecordSeriesKey::new(host_id, RecordTag::History);
    let next_idx = std::cell::Cell::new(0);

    proptest!(ProptestConfig::with_cases(64), |(wire in arb_wire())| {
        let version = wire.record_version();
        let data = wire.encode();
        let HistoryRecord::Create(decoded) =
            HistoryRecord::deserialize(&data, &version).unwrap()
        else {
            unreachable!("a create payload decodes as a create");
        };

        let idx = next_idx.get();
        next_idx.set(idx + 1);
        let record = Record::builder()
            .host(Host::new(host_id))
            .idx(idx)
            .tag(RecordTag::History)
            .version(version.clone())
            .data(data)
            .build();
        let entry = decode_unpacked_history_record(record);
        prop_assert_eq!(entry.skip_reason(), None);

        let reencoded = runtime.block_on(async {
            apply_synced_history_page(&store, [entry]).await.unwrap();
            let page =
                page_history_records_for_upload(&store, &series, idx..=idx, 1).await.unwrap();
            let [stored] = <[_; 1]>::try_from(page).unwrap();
            stored.into_decrypted_record().unwrap().unwrap()
        });
        prop_assert_eq!(&reencoded.version, &version);

        let expected = if decoded.deleted_at.is_some() {
            History {
                command: String::new(),
                cwd: String::new(),
                session: String::new(),
                intent: None,
                ..decoded
            }
        } else {
            decoded
        };
        prop_assert_eq!(
            HistoryRecord::deserialize(&reencoded.data, &version).unwrap(),
            HistoryRecord::Create(expected)
        );
    });
}
