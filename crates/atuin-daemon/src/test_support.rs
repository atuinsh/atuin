//! Helpers for the daemon's unit tests.

use std::path::Path;

use atuin_client::settings::Settings;

/// Returns settings that keep every database, the key and the data directory of Atuin in `dir`.
pub fn settings_in(dir: &Path) -> Settings {
    let path = |name: &str| dir.join(name).to_str().unwrap().to_owned();
    Settings::builder()
        .expect("could not build settings builder")
        .set_override("db_path", path("history.db"))
        .unwrap()
        .set_override("record_store_path", path("records.db"))
        .unwrap()
        .set_override("key_path", path("key"))
        .unwrap()
        .set_override("meta.db_path", path("meta.db"))
        .unwrap()
        .set_override("kv.db_path", path("kv.db"))
        .unwrap()
        .set_override("scripts.db_path", path("scripts.db"))
        .unwrap()
        .set_override("data_dir", dir.to_str().unwrap())
        .unwrap()
        .build()
        .expect("could not build settings")
        .try_deserialize()
        .expect("could not deserialize settings")
}

/// Makes every later legacy migration of the `store.db` at `path` fail when it marks a record
/// skipped. The step for unrecognized tags marks records skipped after the history step.
pub async fn fail_marking_skipped(path: &Path) {
    let raw = atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
    atuin_common::db::query(
        "create trigger fail_marking_skipped before update of skipped on store begin select \
         raise(abort, 'injected failure'); end",
    )
    .execute(raw.pool())
    .await
    .unwrap();
}
