//! The desktop capture tools of a build without desktop capture, which lists and runs none.

use atuin_client::settings::Settings;
use rmcp::model::{JsonObject, Tool};

use crate::tools::ToolOutcome;

/// The desktop capture tools, of which this build has none.
#[derive(Default)]
pub struct DesktopTools(());

impl DesktopTools {
    /// Returns `None`, because no tool is a desktop capture tool.
    #[expect(clippy::unused_async, reason = "matches the desktop capture build's signature")]
    pub async fn call(
        &self,
        _name: &str,
        _arguments: JsonObject,
        _settings: &Settings,
    ) -> Option<ToolOutcome> {
        None
    }

    /// Returns no tools.
    #[must_use]
    pub const fn listed(_settings: &Settings) -> &'static [Tool] {
        Self::definitions()
    }

    /// Returns no tools.
    #[must_use]
    pub const fn definitions() -> &'static [Tool] {
        &[]
    }
}
