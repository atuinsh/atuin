//! Starting an account's synced data over with this machine's key, for an account whose key is
//! lost.

use std::sync::Arc;

use atuin_client::api_client::{delete_remote_store, logged_in_username};
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::record::sync::{SyncError, SyncOutcome, SyncSession};
use atuin_client::settings::{Settings, SyncMode};
use atuin_common::encryption::paseto_v4;
use atuin_common::userio;
use eyre::{Result, bail};

use super::login::read_user_input;
use crate::i18n::fl;

/// What [`reset_remote_store`] did.
#[derive(Clone, Copy, Debug)]
pub enum Outcome {
    /// The synced data was deleted, and this machine's key is now the account's key.
    Reset,
    /// The user declined, and the synced data is untouched.
    Declined,
}

/// After the user types `delete` and the account's username, delete the synced data and upload the records of `store` with
/// `key`, which then becomes the account's key.
///
/// The reset fails before it deletes anything if the sync mode can't upload or if `store` holds a
/// record that this machine couldn't read. A user who declines gets [`Outcome::Declined`], and nothing is deleted.
///
/// An upload that fails still counts as a reset, because the remote is empty and a later sync will
/// upload the records.
pub async fn reset_remote_store(
    settings: &Arc<Settings>,
    store: &SqliteStore,
    session: &SyncSession,
    key: &paseto_v4::Key,
) -> Result<Outcome> {
    // A reset in a mode that can't upload would leave the remote empty.
    if !matches!(settings.sync.mode, SyncMode::Full | SyncMode::Upload) {
        bail!(fl!("login-reset-cannot-upload"));
    }
    let status = session.record_status().await?;
    userio::log::warn!(
        "login-reset-summary",
        records = status.record_count(),
        machines = status.host_count()
    );
    userio::log::info!("login-reset-offer");

    let username = logged_in_username(settings).await?;
    let answer = read_user_input::<String>(&fl!("prompt-reset-confirm", username = &*username));
    if confirmed(answer.as_deref(), &username).is_err() {
        return Ok(Outcome::Declined);
    }

    // The sync after the delete leaves out the records that this machine couldn't read, and it
    // refuses to upload if records of an earlier Atuin version aren't migrated yet. Either kind of
    // record would leave the new remote incomplete. The check runs right before the delete so that
    // a daemon that writes records meanwhile has as little time as possible to slip one in.
    if store.verify().await.is_err() {
        bail!(fl!("login-reset-unreadable-local"));
    }

    userio::log::info!("login-reset-deleting");
    delete_remote_store(settings).await?;

    userio::log::info!("login-reset-uploading");
    let mut outcome = SyncOutcome::default();
    // Boxing keeps the sync future out of the future of every command that can log in, whose
    // layout would otherwise overflow the compiler's query depth limit.
    match Box::pin(session.keyed(key).sync_into(&mut outcome)).await {
        Ok(()) => {}
        // The server was empty after the delete, so only another machine can have uploaded the
        // records that `key` can't read.
        Err(SyncError::WrongKey) => bail!(fl!("login-reset-overwritten")),
        Err(err) => userio::log::warn!("login-reset-upload-failed", error = err.to_string()),
    }

    userio::log::info!("login-reset-done");
    userio::log::info!("login-reset-other-machines");
    Ok(Outcome::Reset)
}

/// Whether `answer`, a line that the user typed without its line ending, confirms the deletion of
/// the synced data of the account named `username`.
fn confirmed(answer: Option<&str>, username: &str) -> Result<(), ()> {
    match answer.and_then(|answer| answer.strip_prefix("delete ")) {
        Some(typed) if typed == username => Ok(()),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::confirmed;

    #[rstest]
    #[case::exact(Some("delete alice"), Ok(()))]
    #[case::without_username(Some("delete"), Err(()))]
    #[case::other_username(Some("delete bob"), Err(()))]
    #[case::username_prefix(Some("delete ali"), Err(()))]
    #[case::username_extended(Some("delete alice2"), Err(()))]
    #[case::two_spaces(Some("delete  alice"), Err(()))]
    #[case::capitalized(Some("Delete alice"), Err(()))]
    #[case::padded(Some(" delete alice "), Err(()))]
    #[case::yes(Some("yes"), Err(()))]
    #[case::blank(Some(""), Err(()))]
    #[case::end_of_input(None, Err(()))]
    fn confirmation_accepts_only_delete_and_the_username(
        #[case] answer: Option<&str>,
        #[case] expected: Result<(), ()>,
    ) {
        assert_eq!(confirmed(answer, "alice"), expected);
    }
}
