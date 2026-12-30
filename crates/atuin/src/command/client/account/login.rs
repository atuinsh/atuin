use std::io::{self, IsTerminal};
use std::path::Path;
use std::sync::Arc;

use atuin_client::auth::{self, AuthClient, AuthResponse};
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::record::sync::{ClientSource, SyncError, SyncSession};
use atuin_client::settings::{Settings, SyncAuth};
use atuin_common::encryption::paseto_v4;
use atuin_common::env::{var_nonempty, var_os};
use atuin_common::userio;
#[cfg(feature = "daemon")]
use atuin_daemon::service::ActiveService;
use clap::Parser;
use eyre::{Context, Result, bail};
use rpassword::prompt_password;
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};

use super::SecretArg;
use super::reset_store::{self, Outcome};
use crate::error::CliError;
use crate::i18n::fl;

const KEY_ENV: &str = "ATUIN_ENCRYPTION_KEY";
const TOKEN_ENV: &str = "ATUIN_API_TOKEN";

#[derive(Parser, Debug)]
pub struct Cmd {
    #[clap(long, short)]
    pub username: Option<String>,

    #[clap(long, short, help = fl!("arg-password"))]
    pub password: Option<SecretArg>,

    #[clap(long, short, help = fl!("arg-account-login-key"))]
    pub key: Option<SecretString>,

    #[clap(long, short, help = fl!("arg-totp-code"))]
    pub totp_code: Option<SecretString>,

    #[clap(
        long,
        env = Cmd::token_env(),
        hide_env_values = true,
        help = fl!("arg-account-login-token"),
        conflicts_with_all = ["username", "password", "totp_code"]
    )]
    pub token: Option<SecretArg>,

    #[clap(long, help = fl!("arg-account-login-reset-store"))]
    pub reset_store: bool,

    #[clap(long, hide = true)]
    pub from_registration: bool,
}

/// When `atuin login` offers to delete the synced data and start over with this machine's key.
#[derive(Clone, Copy, Debug)]
enum ResetStore {
    /// Offer the reset as soon as the server rejects the key.
    Allowed,
    /// Log out if the server rejects every key that the user gives.
    NotAllowed,
}

/// Whether `atuin login` can ask for another key after the server rejects one.
#[derive(Clone, Copy, Debug)]
enum KeyRetry {
    Prompt,
    Never,
}

/// Read a line from stdin, returning `None` at end of input. The distinction
/// matters for the key prompts, which re-prompt on a blank line but must not
/// spin forever once stdin is exhausted.
fn get_input<T: for<'a> From<&'a str>>() -> Result<Option<T>> {
    let mut input = Zeroizing::new(String::new());
    if io::stdin().read_line(&mut input)? == 0 {
        return Ok(None);
    }
    Ok(Some(input.trim_end_matches(&['\r', '\n'][..]).into()))
}

impl Cmd {
    /// The variable that `--token` reads, unless the variable is empty.
    ///
    /// Clap counts an empty variable as a value, which would conflict with `--username`.
    fn token_env() -> Option<&'static str> {
        let empty = var_os(TOKEN_ENV).is_some_and(|token| token.is_empty());
        (!empty).then_some(TOKEN_ENV)
    }

    pub async fn run(&self, settings: &Arc<Settings>, store: &SqliteStore) -> Result<()> {
        // Deleting the synced data can't be undone, so only a user at a terminal who types
        // `delete` and the account's username can confirm it.
        if self.reset_store && !io::stdin().is_terminal() {
            bail!(fl!("login-reset-needs-terminal"));
        }

        if self.token.is_some() && !settings.is_hub_sync() {
            bail!(fl!("login-token-needs-hub", address = settings.sync_address.to_string()));
        }

        match settings.resolve_sync_auth().await {
            SyncAuth::Hub { .. } => {
                userio::log::info!("account-hub-authenticated");
                userio::log::info!("account-run-logout");
                return Ok(());
            }
            SyncAuth::Legacy { .. } => {
                userio::log::info!("login-legacy-logged-in");
                userio::log::info!("account-run-logout");
                return Ok(());
            }
            SyncAuth::HubViaCli { .. } => {
                userio::log::info!("login-upgrading-legacy");
            }
            SyncAuth::NotLoggedIn { .. } => {}
        }

        if settings.is_hub_sync() {
            self.run_hub_login(settings, store).await?;
        } else {
            self.run_legacy_login(settings, store).await?;
        }
        #[cfg(feature = "daemon")]
        tell_daemon_logged_in(settings).await;

        let reset = if self.reset_store {
            ResetStore::Allowed
        } else {
            ResetStore::NotAllowed
        };
        verify_key_against_remote(settings, store, self.key_retry(), reset).await
    }

    fn key_retry(&self) -> KeyRetry {
        if self.scripted_key().is_none() && io::stdin().is_terminal() {
            KeyRetry::Prompt
        } else {
            KeyRetry::Never
        }
    }

    fn scripted_key(&self) -> Option<SecretString> {
        self.key
            .clone()
            .or_else(|| var_nonempty(KEY_ENV)?.into_string().ok().map(SecretString::from))
    }

    /// Hub login: use the browser flow unless a token or username was provided for headless use.
    async fn run_hub_login(&self, settings: &Settings, store: &SqliteStore) -> Result<()> {
        let endpoint = settings.hub_endpoint();

        if let Some(token) = &self.token {
            let token = token.read(io::stdin().lock()).context(fl!("login-token-stdin-failed"))?;
            atuin_client::hub::verify_token(settings, &token).await?;

            self.prompt_and_store_key(settings, store).await?;
            settings.meta_store().await?.save_hub_session(&token, None).await?;
        } else if let Some(username) = &self.username {
            // Headless login via v0 API (for CI / scripting).
            let client = auth::auth_client(settings).await;

            let password = SecretArg::resolve_password(self.password.as_ref(), io::stdin().lock())?
                .unwrap_or_else(read_user_password);

            self.prompt_and_store_key(settings, store).await?;

            let mut totp_code = self.totp_code.clone();

            let (session, auth_type, user_id) = loop {
                let response = client.login(username, &password, totp_code.as_ref()).await?;

                match response {
                    AuthResponse::Success {
                        session,
                        auth_type,
                        user_id,
                    } => break (session, auth_type, user_id),
                    AuthResponse::TwoFactorRequired => {
                        let Some(code) = read_user_input(&fl!("prompt-two-factor-code")) else {
                            bail!(fl!("login-totp-required"));
                        };
                        totp_code = Some(code);
                    }
                }
            };

            let meta = settings.meta_store().await?;
            let is_hub_token =
                auth_type.as_deref() == Some("hub") || atuin_client::meta::is_hub_token(&session);

            if is_hub_token {
                meta.save_hub_session(&session, user_id.as_deref()).await?;
            } else {
                meta.save_session(&session).await?;
                userio::log::info!("account-not-migrated-note");
                userio::log::info!("account-not-migrated-hint");
            }
        } else {
            // Interactive login via browser OAuth flow.
            if self.from_registration {
                paseto_v4::Key::try_load_or_generate(&settings.key_path)
                    .context(fl!("login-key-generate-failed"))?;
            } else {
                self.prompt_and_store_key(settings, store).await?;
            }

            self.ensure_hub_session(settings, &endpoint).await?;
        }

        // Silently attempt to link CLI account to Hub if one exists
        if let Ok(cli_token) = settings.session_token().await
            && let Err(e) = atuin_client::hub::link_account(&endpoint, &cli_token, settings).await
        {
            tracing::debug!("Could not link CLI account to Hub: {}", e);
        }

        userio::log::info!("login-success");
        Ok(())
    }

    /// Legacy login: always prompt for username/password interactively
    /// (or accept them via flags).
    async fn run_legacy_login(&self, settings: &Settings, store: &SqliteStore) -> Result<()> {
        let username = or_user_input(self.username.clone(), &fl!("prompt-username"));
        let password = SecretArg::resolve_password(self.password.as_ref(), io::stdin().lock())?
            .unwrap_or_else(read_user_password);

        self.prompt_and_store_key(settings, store).await?;

        let client = auth::auth_client(settings).await;
        let response = client.login(&username, &password, None).await?;

        match response {
            AuthResponse::Success { session, .. } => {
                settings.meta_store().await?.save_session(&session).await?;
            }
            AuthResponse::TwoFactorRequired => {
                // Legacy server doesn't support 2FA, so this shouldn't happen.
                bail!(fl!("login-legacy-unexpected-2fa"));
            }
        }

        userio::log::info!("login-legacy-success");
        Ok(())
    }

    async fn ensure_hub_session(&self, settings: &Settings, hub_address: &url::Url) -> Result<()> {
        userio::log::info!("login-hub-authenticating");

        let mut session = atuin_client::hub::HubAuthSession::start(hub_address).await?;

        // Asks the Hub to show signed-out users its signup page rather than its login page.
        if self.from_registration {
            session.auth_url.query_pairs_mut().append_pair("signup", "1");
        }

        if session.open_in_browser() {
            println!("{}", fl!("account-hub-browser-opened"));
        } else {
            println!("{}", fl!("account-hub-open-url"));
        }
        println!("{}", session.auth_url);
        println!("{}", fl!("account-hub-check-code", code = session.short_code()));

        let new_session = session
            .wait_for_completion(
                atuin_client::hub::DEFAULT_AUTH_TIMEOUT,
                atuin_client::hub::DEFAULT_POLL_INTERVAL,
                &fl!("account-hub-waiting"),
            )
            .await?;

        userio::log::info!("login-hub-saving-session");

        atuin_client::hub::save_session(&new_session, settings).await?;

        Ok(())
    }

    async fn prompt_and_store_key(&self, settings: &Settings, store: &SqliteStore) -> Result<()> {
        let key_path = &settings.key_path;

        userio::log::info!("login-key-important");
        userio::log::info!("login-key-same-everywhere");
        userio::log::info!("login-key-find");
        userio::log::info!("login-key-secret");
        userio::log::info!(
            "login-key-read-more",
            url = atuin_common::docs::url("guide/sync/#login")
        );

        let retry = self.key_retry();
        let mut flag_key = self.scripted_key();

        loop {
            let key = match flag_key.take() {
                Some(key) => key,
                None => match read_key(&key_prompt(key_path)) {
                    Some(key) => key,
                    // Stdin is exhausted, so re-prompting would spin forever.
                    None => bail!(fl!("login-no-key-provided")),
                },
            };

            if key.expose_secret().is_empty() {
                if !key_path.exists() {
                    let key = paseto_v4::Key::try_load_or_generate(key_path)
                        .context(fl!("login-key-generate-failed"))?;
                    userio::log::info!("login-key-generated");
                    // A running daemon may still hold the key that the missing key file held.
                    #[cfg(feature = "daemon")]
                    restart_daemon_after_key_change(settings, DaemonBeforeKeyChange::Untouched)
                        .await;
                    // A sync would upload the local records as they are, so records that the new
                    // key can't read would end up on the server, where no key can read them.
                    if store.verify(&key).await.is_err() {
                        delete_sessions(settings).await;
                        bail!(fl!("login-key-generated-unreadable-local"));
                    }
                    return Ok(());
                }

                paseto_v4::Key::try_load_from_path(key_path).context(fl!(
                    "login-key-file-invalid",
                    path = key_path.to_string_lossy().into_owned()
                ))?;

                return Ok(());
            }

            // The key may be EITHER base64 or a bip39 mnemonic.
            match paseto_v4::Key::try_from_mnemonic(key.expose_secret()) {
                Ok(key) => return store_key(settings, store, &key).await,
                Err(err) if matches!(retry, KeyRetry::Prompt) => {
                    userio::log::warn!("login-key-try-again", error = err.to_string());
                }
                Err(err) => return Err(err.into()),
            }
        }
    }
}

/// The prompt for a key, which says what a blank answer will do with the key file at `key_path`.
fn key_prompt(key_path: &Path) -> String {
    if key_path.exists() {
        fl!("prompt-key-or-existing")
    } else {
        fl!("prompt-key-or-generate")
    }
}

/// Write the key to the key file, re-encrypting the local store first if it was
/// previously encrypted with a different key.
pub async fn store_key(
    settings: &Settings,
    store: &SqliteStore,
    key: &paseto_v4::Key,
) -> Result<()> {
    let key_path = &settings.key_path;

    if !key_path.exists() {
        key.try_write_path(key_path)?;
        return Ok(());
    }

    let current_key = paseto_v4::Key::try_load_from_path(key_path)?;
    if *key == current_key {
        return Ok(());
    }

    // The daemon holds the key in memory, so stop it before it writes records under the old one
    // while the store is rewritten, and start it again once the new key is written. A daemon systemd
    // or launchd runs can't be stopped from here, only restarted after. One can be running without
    // `daemon.enabled`, started by `atuin threads`.
    #[cfg(feature = "daemon")]
    let before = match ActiveService::find(settings).await {
        Ok(Some(daemon)) => match daemon.stop().await {
            Ok(()) => DaemonBeforeKeyChange::Stopped,
            Err(_) => DaemonBeforeKeyChange::Untouched,
        },
        _ => DaemonBeforeKeyChange::Untouched,
    };

    userio::log::info!("login-reencrypting");
    store.re_encrypt(&current_key, key).await?;
    crate::command::client::store::invalidate_ai_sessions(settings).await;

    userio::log::info!("login-writing-key");
    key.overwrite_path(key_path)?;

    #[cfg(feature = "daemon")]
    restart_daemon_after_key_change(settings, before).await;

    Ok(())
}

/// What `atuin login` did to the daemon before it changed the key file.
#[cfg(feature = "daemon")]
#[derive(Clone, Copy, Debug)]
enum DaemonBeforeKeyChange {
    /// `atuin login` stopped a running daemon.
    Stopped,
    /// `atuin login` left the daemon as it was.
    Untouched,
}

/// Start the daemon if `atuin login` stopped it, or restart a running daemon so that it loads the
/// new key, and tell the user if the start or restart fails.
#[cfg(feature = "daemon")]
async fn restart_daemon_after_key_change(settings: &Settings, before: DaemonBeforeKeyChange) {
    if let Err(e) = start_daemon(settings, before).await {
        eprintln!("{}", fl!("login-daemon-start-failed", error = format!("{e:#}")));
    }
}

/// Tells a running daemon of the session just saved, so the uploads it holds back for one go now.
/// Starts none itself.
#[cfg(feature = "daemon")]
pub async fn tell_daemon_logged_in(settings: &Settings) {
    let daemon = match ActiveService::find(settings).await {
        Ok(Some(daemon)) => daemon,
        Ok(None) => return,
        Err(err) => {
            tracing::debug!(?err, "not telling the daemon of the login");
            return;
        }
    };
    if let Err(status) = daemon.history_client().logged_in().await {
        tracing::debug!(?status, "the daemon didn't hear of the login");
    }
}

/// Start the daemon on the new key if it was stopped, and restart one running on the old key, such
/// as one a shell hook started while it was stopped.
#[cfg(feature = "daemon")]
async fn start_daemon(settings: &Settings, before: DaemonBeforeKeyChange) -> Result<()> {
    let running = ActiveService::find(settings).await?;
    if running.is_none() && matches!(before, DaemonBeforeKeyChange::Untouched) {
        return Ok(());
    }

    println!("{}", fl!("login-starting-daemon"));
    if let Some(daemon) = running {
        daemon.restart().await?;
    } else {
        ActiveService::find_or_spawn(settings).await?;
    }
    Ok(())
}

async fn verify_key_against_remote(
    settings: &Arc<Settings>,
    store: &SqliteStore,
    retry: KeyRetry,
    reset: ResetStore,
) -> Result<()> {
    let machine_key = paseto_v4::Key::try_load_from_path(&settings.key_path)
        .context(fl!("login-key-load-failed"))?;
    let mut typed_key = None;

    // Build the session once (this hits the network). The key can change between retries below, so
    // each iteration re-keys the shared session rather than reconnecting.
    let session = SyncSession::builder()
        .store(store.clone())
        .client_source(ClientSource::FromSettings {
            settings,
            caps: None,
        })
        .build()
        .connect()
        .await?;
    loop {
        let key = typed_key.as_ref().unwrap_or(&machine_key);
        match session.keyed(key).key_valid().await {
            // Only persist a key the server has confirmed can read the data, so
            // that cancelling out of a retry leaves the local store as it was.
            None => return store_key(settings, store, key).await,
            Some(SyncError::WrongKey) => {}
            Some(e) => {
                // Non-key error (e.g. transient network issue). Don't fail the
                // login — the user is authenticated and can sync later when the
                // network recovers.
                userio::log::warn!("login-key-verify-failed", error = e.to_string());
                return Ok(());
            }
        }

        match (reset, retry) {
            (ResetStore::Allowed, _) => {
                return reset_or_log_out(settings, store, &session, key).await;
            }
            (ResetStore::NotAllowed, KeyRetry::Never) => {
                return Err(logout_wrong_key(settings).await.into());
            }
            (ResetStore::NotAllowed, KeyRetry::Prompt) => {}
        }

        userio::log::warn!("login-key-mismatch");
        userio::log::info!("login-key-find-correct");

        match read_key(&fl!("prompt-key-or-logout")) {
            Some(input) if !input.expose_secret().is_empty() => {
                match paseto_v4::Key::try_from_mnemonic(input.expose_secret()) {
                    Ok(candidate) => typed_key = Some(candidate),
                    Err(err) => {
                        userio::log::warn!("login-key-try-again", error = err.to_string());
                    }
                }
            }
            // A blank line or exhausted stdin both mean that the user doesn't have the key.
            _ => return Err(logout_wrong_key(settings).await.into()),
        }
    }
}

/// Offer to start the synced data over with `key`, and log out if the user declines or the reset
/// fails.
async fn reset_or_log_out(
    settings: &Arc<Settings>,
    store: &SqliteStore,
    session: &SyncSession,
    key: &paseto_v4::Key,
) -> Result<()> {
    match reset_store::reset_remote_store(settings, store, session, key).await {
        Ok(Outcome::Reset) => Ok(()),
        Ok(Outcome::Declined) => {
            delete_sessions(settings).await;
            Err(CliError::LoginResetDeclined.into())
        }
        Err(err) => {
            delete_sessions(settings).await;
            Err(err)
        }
    }
}

/// Roll back the saved session so the user is not left in a half-authenticated
/// state with a key that can't read the data, and get the error that says so.
async fn logout_wrong_key(settings: &Settings) -> CliError {
    delete_sessions(settings).await;
    CliError::LoginWrongKey
}

/// Delete the saved sync sessions, which logs this machine out.
async fn delete_sessions(settings: &Settings) {
    if let Ok(meta) = settings.meta_store().await {
        let _ = meta.delete_session().await;
        let _ = meta.delete_hub_session().await;
    }
}

#[must_use]
pub(super) fn or_user_input(value: Option<String>, prompt: &str) -> String {
    value.unwrap_or_else(|| read_user_input(prompt).unwrap_or_default())
}

#[must_use]
pub(super) fn read_user_password() -> SecretString {
    read_secret(&fl!("prompt-password"))
}

/// Prompt on the tty without echo.
#[must_use]
pub(super) fn read_secret(prompt: &str) -> SecretString {
    let secret =
        Zeroizing::new(prompt_password(format!("{prompt}: ")).expect("Failed to read from input"));
    // `From<&str>` copies; `From<String>` would shrink the buffer and free the old one unwiped.
    SecretString::from(secret.as_str())
}

/// Read the key without echo at a terminal; piped stdin is read as is, for scripts.
fn read_key(prompt: &str) -> Option<SecretString> {
    if io::stdin().is_terminal() {
        // Ctrl-D on an empty line is an error here, not an empty key.
        let key = Zeroizing::new(prompt_password(format!("{prompt}: ")).ok()?);
        Some(SecretString::from(key.as_str()))
    } else {
        read_user_input(prompt)
    }
}

/// Returns `None` if stdin reached end of input before a line was read.
pub(super) fn read_user_input<T: for<'a> From<&'a str>>(prompt: &str) -> Option<T> {
    eprint!("{prompt}: ");
    get_input().expect("Failed to read from input")
}

#[cfg(test)]
mod tests {
    use atuin_common::encryption::paseto_v4;
    use rstest::rstest;

    #[rstest]
    fn mnemonic_round_trip() {
        let key = paseto_v4::Key::from([
            3, 1, 4, 1, 5, 9, 2, 6, 5, 3, 5, 8, 9, 7, 9, 3, 2, 3, 8, 4, 6, 2, 6, 4, 3, 3, 8, 3, 2,
            7, 9, 5,
        ]);
        let phrase = bip39::Mnemonic::from_entropy(key.as_bytes(), bip39::Language::English)
            .unwrap()
            .into_phrase();
        let mnemonic = bip39::Mnemonic::from_phrase(&phrase, bip39::Language::English).unwrap();
        assert_eq!(mnemonic.entropy(), key.as_bytes().as_slice());
        assert_eq!(
            phrase,
            "adapt amused able anxiety mother adapt beef gaze amount else seat alcohol cage \
             lottery avoid scare alcohol cactus school avoid coral adjust catch pink"
        );
    }
}
