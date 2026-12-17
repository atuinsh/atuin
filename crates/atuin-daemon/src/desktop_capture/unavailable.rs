//! The desktop capture of a build without desktop capture, which never captures anything.

use atuin_client::settings::Settings;

/// Desktop capture, which this build lacks.
pub struct DesktopCapture(());

impl DesktopCapture {
    /// Returns a capture that never starts.
    #[expect(clippy::unused_async, reason = "matches the desktop capture build's signature")]
    pub async fn open(_settings: &Settings) -> Self {
        Self(())
    }

    /// Does nothing, because nothing is capturing.
    #[expect(clippy::unused_self, reason = "matches the desktop capture build's signature")]
    pub const fn apply_settings(&self, _settings: &Settings) {}

    /// Does nothing, because nothing is capturing.
    #[expect(clippy::unused_async, reason = "matches the desktop capture build's signature")]
    pub async fn shutdown(&self) {}
}
