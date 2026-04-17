use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::sync::Arc;

use atuin_client::api_client::Client;
use atuin_client::history::store::HistoryRecord;
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::settings::Settings;
use atuin_common::encryption::paseto_v4;
use atuin_common::range::RangeExt;
use atuin_domain::record::{EncryptedData, HostId, Record, RecordIdx, RecordSeriesKey, RecordTag};
use clap::Args;
use eyre::{Result, bail, eyre};
use futures_util::StreamExt;
use indicatif::{ProgressBar, ProgressState, ProgressStyle};

/// Repair the record store after a botched encryption key change.
///
/// When a client logs in with a correct password but wrong encryption key, it
/// writes records that nobody — including itself — can ever decrypt. Those
/// records then propagate via sync to every other host and to the server,
/// blocking history rebuild on every machine.
///
/// `atuin store repair` surgically replaces the encrypted payload of each
/// undecryptable record with a decryptable no-op (a `HistoryRecord::Delete`
/// pointing at a freshly-minted UUID that does not correspond to any real
/// history entry), preserving the record's `(id, host, idx, version, tag,
/// timestamp)` metadata. The idx chain stays intact, so sync remains healthy.
///
/// Run this on every host that holds bad records. The first host repairs the
/// server; subsequent hosts just pull the already-fixed version down and
/// overwrite their local copy.
#[derive(Args, Debug)]
pub struct Repair {
    /// Do not contact the sync server. Only rebuild the local store.
    ///
    /// Useful if the server is unreachable and you just want to unblock sync
    /// locally. Note that local-only repairs do not propagate to other hosts,
    /// and the server will still hold the bad records until someone runs a
    /// full repair.
    #[arg(long)]
    pub local_only: bool,

    /// How many records to send to (or fetch from) the sync server per request.
    /// Keep this relatively small on slow links; bump it up on fast links to
    /// reduce round-trip overhead.
    #[arg(long, default_value = "100")]
    pub page: u64,
}

impl Repair {
    pub async fn run(&self, settings: &Arc<Settings>, store: SqliteStore) -> Result<()> {
        let key = paseto_v4::Key::try_load_from_path(&settings.key_path)?;

        println!("Scanning local record store for undecryptable entries...");

        let bad = undecryptable(store.load_all().await?, &key);

        if bad.is_empty() {
            println!("No undecryptable records found. Nothing to repair.");
            return Ok(());
        }

        println!("Found {} undecryptable record(s).", bad.len());

        let client = if self.local_only {
            None
        } else {
            Some(
                Client::new(
                    settings.sync_address.clone(),
                    &settings.sync_auth_token().await?,
                    settings.network_connect_timeout,
                    settings.network_timeout,
                    &settings.extra_headers,
                    atuin_client::api_client::caps_client(settings)?,
                )
                .map_err(|e| eyre!("failed to create sync client: {e}"))?,
            )
        };

        // Phase 1: fetch each affected (host, tag) chain's server-side range.
        // Progress is measured in pages fetched against the total number of
        // pages we need based on the idx ranges.
        let server_view = if let Some(client) = client.as_ref() {
            fetch_server_view(client, &bad, self.page).await?
        } else {
            HashMap::new()
        };

        // Phase 2: decide push-vs-pull for each record. Pure in-memory work,
        // very fast, so we don't show a progress bar — just a summary line.
        let mut pulled_from_server = 0usize;
        let mut to_push: Vec<Record<EncryptedData>> = Vec::new();
        let mut to_overwrite_locally: Vec<Record<EncryptedData>> = Vec::new();

        // Records we have no way to replace. They are left exactly as they are.
        let mut skipped: BTreeMap<String, usize> = BTreeMap::new();

        for bad_record in &bad {
            let Some(replacement) = resolve_replacement(bad_record, &key, &server_view)? else {
                *skipped.entry(bad_record.tag.to_string()).or_default() += 1;
                continue;
            };
            match replacement.source {
                ReplacementSource::ServerHadClean => pulled_from_server += 1,
                ReplacementSource::WeGenerated => {
                    if client.is_some() {
                        to_push.push(replacement.record.clone());
                    }
                }
            }
            to_overwrite_locally.push(replacement.record);
        }

        let to_generate_count = to_overwrite_locally.len() - pulled_from_server;
        println!(
            "Resolved {} replacements: {} already fixed on server, {} to generate{}.",
            to_overwrite_locally.len(),
            pulled_from_server,
            to_generate_count,
            if client.is_some() && to_generate_count > 0 {
                " and push"
            } else {
                ""
            },
        );

        // Phase 3: push generated replacements to the server in page-sized batches.
        let mut pushed_to_server = 0usize;
        if let Some(client) = client.as_ref()
            && !to_push.is_empty()
        {
            let push_pb = record_progress_bar(to_push.len() as u64, "pushing");
            let chunk_size = usize::try_from(self.page).unwrap_or(usize::MAX);
            for chunk in to_push.chunks(chunk_size) {
                client.repair_records(chunk).await?;
                pushed_to_server += chunk.len();
                push_pb.inc(chunk.len() as u64);
            }
            push_pb.finish_with_message("pushed");
        }

        // Phase 4: overwrite local copies. The store's push path ignores
        // conflicts on the primary key, so we must delete first to replace
        // in-place. Delete + insert per record is slow on sqlite, so show
        // a progress bar: with 10k+ records this takes long enough to matter.
        let local_pb = record_progress_bar(to_overwrite_locally.len() as u64, "rewriting local");
        for record in &to_overwrite_locally {
            store.delete(record.id).await?;
            store.push_batch(std::iter::once(record)).await?;
            local_pb.inc(1);
        }
        local_pb.finish_with_message("local store updated");

        println!(
            "Repair complete: {pulled_from_server} pulled from server, {pushed_to_server} pushed \
             to server."
        );

        // Verifying would only fail on the records we left behind, with a less helpful error.
        fail_if_skipped(&skipped)?;

        println!("Verifying local store decrypts with current key...");
        store.verify(&key).await?;
        println!("Local store encryption verified OK.");

        Ok(())
    }
}

#[derive(Debug)]
enum ReplacementSource {
    /// Someone else already fixed this record on the server; we pulled their fix.
    ServerHadClean,
    /// We generated a replacement. For the normal flow it will be pushed to the
    /// server in a later batch; for --local-only it will only update the local store.
    WeGenerated,
}

struct Replacement {
    record: Record<EncryptedData>,
    source: ReplacementSource,
}

/// The records that are meant to decrypt with `key` but do not.
fn undecryptable(
    records: Vec<Record<EncryptedData>>,
    key: &paseto_v4::Key,
) -> Vec<Record<EncryptedData>> {
    records
        .into_iter()
        .filter(|record| !record.tag.is_plaintext() && record.decrypt(key).is_err())
        .collect()
}

/// Fail when undecryptable records were left in place, listing how many of each tag.
fn fail_if_skipped(skipped: &BTreeMap<String, usize>) -> Result<()> {
    if skipped.is_empty() {
        return Ok(());
    }

    let mut counts = String::new();
    for (tag, count) in skipped {
        write!(counts, "\n  {tag}: {count}")?;
    }

    bail!(
        "skipped undecryptable records that cannot be repaired, because only history records have \
         a known no-op. They are unchanged, so the local store still does not verify:{counts}"
    );
}

/// Decide what should replace a bad record using a pre-fetched view of the server.
///
/// `None` means there is nothing to replace it with, and the record should be left alone.
fn resolve_replacement(
    bad: &Record<EncryptedData>,
    key: &paseto_v4::Key,
    server_view: &HashMap<(HostId, RecordTag, RecordIdx), Record<EncryptedData>>,
) -> Result<Option<Replacement>> {
    if let Some(remote) = server_view.get(&(bad.host.id, bad.tag.clone(), bad.idx))
        && remote.decrypt(key).is_ok()
    {
        return Ok(Some(Replacement {
            record: remote.clone(),
            source: ReplacementSource::ServerHadClean,
        }));
    }

    Ok(nop_replacement(bad, key)?.map(|record| Replacement {
        record,
        source: ReplacementSource::WeGenerated,
    }))
}

/// Build a decryptable no-op that carries the metadata of `bad`.
///
/// `None` when the record's tag has no known no-op, which is every tag but history.
fn nop_replacement(
    bad: &Record<EncryptedData>,
    key: &paseto_v4::Key,
) -> Result<Option<Record<EncryptedData>>> {
    if bad.tag != RecordTag::History {
        return Ok(None);
    }

    let payload = HistoryRecord::nop().serialize()?;

    Ok(Some(bad.with_data_clone(payload).encrypt(key)))
}

/// Fetch the server's current version of every bad record, in batches.
///
/// Groups bad records by (host, tag) and, for each group, pages through
/// `next_records` starting at `min(idx)` until we've seen every idx in the
/// bad set or the server runs out of records. Returns a flat lookup map.
///
/// Shows a progress bar keyed on total records we need to fetch so that long
/// discovery phases — think 150k+ records on an active host — don't look like
/// a hang.
async fn fetch_server_view(
    client: &Client,
    bad: &[Record<EncryptedData>],
    page_size: u64,
) -> Result<HashMap<(HostId, RecordTag, RecordIdx), Record<EncryptedData>>> {
    use std::collections::BTreeSet;

    // (host, tag) -> sorted set of bad idxs we want to resolve.
    let mut groups: HashMap<(HostId, RecordTag), BTreeSet<RecordIdx>> = HashMap::new();
    for b in bad {
        groups.entry((b.host.id, b.tag.clone())).or_default().insert(b.idx);
    }

    // Total records we expect to scan across all groups, used to size the bar.
    // Use the range (max - min + 1) per group since we page through the range,
    // not just the exact set of bad idxs.
    let total_range: u64 = groups
        .values()
        .map(|idxs| {
            let min = *idxs.iter().next().unwrap();
            let max = *idxs.iter().next_back().unwrap();
            max - min + 1
        })
        .sum();

    let pb = record_progress_bar(total_range, "fetching from server");

    let mut view: HashMap<(HostId, RecordTag, RecordIdx), Record<EncryptedData>> = HashMap::new();

    for ((host, tag), idxs) in groups {
        let min = *idxs.iter().next().expect("group is non-empty");
        let max = *idxs.iter().next_back().expect("group is non-empty");

        let range = max - min + 1;
        let mut scanned_total = 0u64;
        let series = RecordSeriesKey::new(host, tag.clone());
        let pages = client.records(&series).stream((min..max + 1).chunks(page_size));
        futures_util::pin_mut!(pages);
        while let Some(page) = pages.next().await {
            let page = page?;
            let scanned = page.len() as u64;
            for r in page {
                if idxs.contains(&r.idx) {
                    view.insert((host, tag.clone(), r.idx), r);
                }
            }
            scanned_total += scanned;
            pb.inc(scanned);
        }
        // Credit the progress bar for any part of the range the server never
        // had (the stream ends early when the series runs dry).
        pb.inc(range.saturating_sub(scanned_total));
    }

    pb.finish_with_message("server view fetched");

    Ok(view)
}

/// Progress bar styled to match the project's existing sync progress bars
/// (see `crates/atuin-client/src/record/sync.rs`).
fn record_progress_bar(total: u64, msg: &'static str) -> ProgressBar {
    let pb = ProgressBar::new(total);
    pb.set_style(
        ProgressStyle::with_template(
            "{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {human_pos}/{human_len} \
             ({eta}) {msg}",
        )
        .unwrap()
        .with_key("eta", |state: &ProgressState, w: &mut dyn Write| {
            write!(w, "{:.1}s", state.eta().as_secs_f64()).unwrap();
        })
        .progress_chars("#>-"),
    );
    pb.set_message(msg);
    pb
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use atuin_client::history::Version;
    use atuin_client::history::store::HistoryRecord;
    use atuin_common::encryption::paseto_v4;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::{
        DecryptedData, EncryptedData, Host, HostId, Record, RecordId, RecordIdx, RecordTag,
        RecordVersion,
    };
    use rstest::*;

    use super::{
        ReplacementSource, fail_if_skipped, nop_replacement, resolve_replacement, undecryptable,
    };

    /// The key the store is supposed to be encrypted with.
    #[fixture]
    fn key() -> paseto_v4::Key {
        paseto_v4::Key::from([0x99; 32])
    }

    /// A record of the given tag, not yet encrypted.
    fn record(tag: RecordTag) -> Record<DecryptedData> {
        Record::builder()
            .id(RecordId(uuid_v7()))
            .idx(42)
            .host(Host::new(HostId(uuid_v7())))
            .tag(tag)
            .version(RecordVersion::from(Version::LATEST.name()))
            .timestamp(1_234_567_890_000_000)
            .data(DecryptedData(b"some original payload".to_vec()))
            .build()
    }

    /// A record of the given tag, encrypted with a key other than [`key`].
    fn bad_record(tag: RecordTag) -> Record<EncryptedData> {
        record(tag).encrypt(&paseto_v4::Key::from([0x42; 32]))
    }

    /// A server that holds exactly `record`.
    fn server_holding(
        record: &Record<EncryptedData>,
    ) -> HashMap<(HostId, RecordTag, RecordIdx), Record<EncryptedData>> {
        HashMap::from([((record.host.id, record.tag.clone(), record.idx), record.clone())])
    }

    /// Only encrypted records that fail to decrypt are in need of repair.
    #[rstest]
    fn scan_finds_only_encrypted_records_that_fail_to_decrypt(key: paseto_v4::Key) {
        let good = record(RecordTag::History).encrypt(&key);
        let bad = bad_record(RecordTag::History);
        let plaintext = bad_record(RecordTag::Packfile);

        let found = undecryptable(vec![good, bad.clone(), plaintext], &key);

        assert_eq!(found, vec![bad]);
    }

    /// The metadata must survive untouched: it is what the PASETO implicit assertions cover, what
    /// keeps the idx chain intact, and what the server uses to find the row to overwrite.
    #[rstest]
    fn replacement_keeps_metadata_and_decrypts_to_a_delete(key: paseto_v4::Key) {
        let bad = bad_record(RecordTag::History);
        assert!(bad.decrypt(&key).is_err(), "precondition: the record must be undecryptable");

        let replacement = nop_replacement(&bad, &key).unwrap().expect("history has a no-op");

        assert_eq!(replacement.with_data_clone(()), bad.with_data_clone(()));

        let decrypted = replacement.decrypt(&key).unwrap();
        let payload = HistoryRecord::deserialize(&decrypted.data, Version::LATEST.name()).unwrap();
        assert!(matches!(payload, HistoryRecord::Delete(_)));
    }

    /// With nothing usable on the server, a history record is replaced by a generated no-op.
    #[rstest]
    fn history_resolves_to_a_generated_replacement(key: paseto_v4::Key) {
        let bad = bad_record(RecordTag::History);

        let resolved = resolve_replacement(&bad, &key, &server_holding(&bad)).unwrap().unwrap();

        assert!(matches!(resolved.source, ReplacementSource::WeGenerated));
        assert!(resolved.record.decrypt(&key).is_ok());
    }

    /// Only history has a known no-op payload, so every other tag is left alone.
    #[rstest]
    fn tags_without_a_known_nop_are_skipped(
        key: paseto_v4::Key,
        #[values(
            RecordTag::Kv,
            RecordTag::Script,
            RecordTag::DotfilesVar,
            RecordTag::ConfigShellAlias,
            RecordTag::AiSession
        )]
        tag: RecordTag,
    ) {
        let bad = bad_record(tag);

        assert!(nop_replacement(&bad, &key).unwrap().is_none());
        assert!(resolve_replacement(&bad, &key, &HashMap::new()).unwrap().is_none());
    }

    /// A repair that replaced everything it found has nothing to complain about.
    #[rstest]
    fn nothing_skipped_is_a_success() {
        assert!(fail_if_skipped(&BTreeMap::new()).is_ok());
    }

    /// Skipped records leave the store broken, so the run fails and says what it left behind.
    #[rstest]
    fn skipped_records_fail_the_run_and_are_listed_by_tag() {
        let skipped = BTreeMap::from([("kv".to_owned(), 3), ("script".to_owned(), 1)]);

        let err = fail_if_skipped(&skipped).unwrap_err().to_string();

        assert!(err.contains("kv: 3"), "missing kv count: {err}");
        assert!(err.contains("script: 1"), "missing script count: {err}");
    }

    /// A copy the server can already decrypt wins, whatever the tag.
    #[rstest]
    fn a_clean_copy_on_the_server_is_pulled(
        key: paseto_v4::Key,
        #[values(RecordTag::History, RecordTag::Kv)] tag: RecordTag,
    ) {
        let bad = bad_record(tag);
        let clean = bad.with_data_clone(DecryptedData(b"fixed elsewhere".to_vec())).encrypt(&key);

        let resolved = resolve_replacement(&bad, &key, &server_holding(&clean)).unwrap().unwrap();

        assert!(matches!(resolved.source, ReplacementSource::ServerHadClean));
        assert_eq!(resolved.record, clean);
    }
}
