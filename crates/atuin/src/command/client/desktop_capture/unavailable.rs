//! The desktop capture command of a build without desktop capture, of which only the report that
//! `atuin doctor` asks for remains.

use std::marker::PhantomData;

use atuin_client::settings::Settings;
use serde::Serialize;

/// What `atuin doctor` reports about desktop capture, which this build never makes.
#[derive(Debug, Serialize)]
pub struct Report<'a>(#[serde(skip)] PhantomData<&'a Settings>);

/// Returns `None`, because this build doesn't capture the desktop.
#[expect(clippy::unused_async, reason = "matches the desktop capture build's signature")]
pub async fn report(_settings: &Settings) -> Option<Report<'_>> {
    None
}

impl Report<'_> {
    /// Returns `None`, because nothing captures.
    #[expect(clippy::unused_self, reason = "matches the desktop capture build's signature")]
    pub const fn conflict(&self) -> Option<String> {
        None
    }
}
