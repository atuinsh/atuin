//! Platform-specific desktop capture setup actions behind a platform-neutral facade.
//!
//! On Linux, setup manages login files and the `toolkit-accessibility` setting. On macOS, setup
//! manages the helper's signing certificate and asks for the Accessibility permission.

use atuin_client::settings::Settings;
use atuin_daemon::{Signing, SigningError, SigningFiles};
use eyre::Result;
use ratatui::DefaultTerminal;

use super::permission::{self, PermissionOutcome};
use super::{DesktopChange, Phrases};
use crate::command::client::desktop_capture::{
    Autostart, HelperAccess, Logins, Notes, helper_access,
};

/// Whether the user is logged in away from the console screen on a platform that requires console
/// presence to turn desktop capture on.
pub(super) fn is_away_from_screen() -> bool {
    #[cfg(target_os = "macos")]
    {
        !atuin_common::os::macos::console::is_at_screen()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Applies platform-specific setup changes for `change`, appending summary phrases to `phrases`.
pub(super) async fn apply(change: DesktopChange, phrases: &mut Phrases) {
    let signing = Signing::for_platform();
    let logins = Logins::for_platform();
    let notes = if change.flips() {
        Notes::Always
    } else {
        Notes::WhenDone
    };
    if change.is_on() {
        if let Some(signing) = &signing {
            ensure_signing(signing, phrases).await;
        }
        if let Some(logins) = &logins {
            let autostart = if change == DesktopChange::TurnOn {
                Autostart::TurnBackOn
            } else {
                Autostart::KeepDesktopsChoice
            };
            logins.start(autostart).await.add_to(&mut phrases.done, &mut phrases.failed, notes);
        }
    } else {
        if let Some(logins) = &logins {
            logins.stop().await.add_to(&mut phrases.done, &mut phrases.failed, notes);
        }
        if let Some(signing) = &signing {
            remove_signing(signing, phrases).await;
        }
    }
}

/// Checks whether the helper holds the Accessibility permission on platforms that require it.
///
/// Returns `None` on platforms without a permission check.
pub(super) async fn check_permission(settings: &Settings) -> Option<Result<HelperAccess>> {
    let signing = Signing::for_platform()?;
    Some(helper_access(settings, &signing).await)
}

/// Checks the helper's Accessibility permission and opens the permission page when denied.
///
/// Returns `None` when the platform does not require permission or when permission is already
/// granted. If checking permission fails, calls `on_check_error` with the error and returns
/// `None`.
pub(super) async fn ask_permission_if_denied(
    terminal: &mut DefaultTerminal,
    settings: &Settings,
    on_check_error: impl FnOnce(eyre::Report),
) -> Result<Option<Result<PermissionOutcome>>> {
    let Some(signing) = Signing::for_platform() else {
        return Ok(None);
    };
    match helper_access(settings, &signing).await {
        Ok(HelperAccess::Denied) => {}
        Ok(HelperAccess::Granted) => return Ok(None),
        Err(err) => {
            on_check_error(err);
            return Ok(None);
        }
    }
    terminal.clear()?;
    Ok(Some(permission::ask(terminal, settings, &signing).await))
}

/// Whether [`ensure_certificate`] created a new signing certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CertificateOutcome {
    Present,
    Created,
}

/// Creates the certificate that signs the helper, unless it already exists.
async fn ensure_certificate(signing: &Signing) -> Result<CertificateOutcome, SigningError> {
    if signing.has_certificate().await {
        return Ok(CertificateOutcome::Present);
    }
    signing.create_certificate().await?;
    Ok(CertificateOutcome::Created)
}

/// Creates the certificate that signs the helper, unless it exists.
async fn ensure_signing(signing: &Signing, phrases: &mut Phrases) {
    match ensure_certificate(signing).await {
        Ok(CertificateOutcome::Created) => phrases.done.push(
            "created a certificate so that the Accessibility permission lasts across updates"
                .to_owned(),
        ),
        Ok(CertificateOutcome::Present) => {}
        Err(e) => phrases.failed.push(format!(
            "couldn't create the certificate that keeps the Accessibility permission across \
             updates ({e})"
        )),
    }
}

/// Removes the certificate that signs the helper, with its keychain and the signed copy.
async fn remove_signing(signing: &Signing, phrases: &mut Phrases) {
    match signing.remove().await {
        Ok(SigningFiles::Removed) => phrases.done.push(
            "removed the certificate that signed desktop capture's helper, with its keychain"
                .to_owned(),
        ),
        Ok(SigningFiles::Absent) => {}
        Err(e) => phrases.failed.push(format!(
            "couldn't remove the certificate that signed desktop capture's helper ({e})"
        )),
    }
}
