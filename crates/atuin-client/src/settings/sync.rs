//! `[sync]`: how this machine syncs encrypted records.

use clap::ValueEnum;
use derive_more::Display;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How this machine syncs encrypted records with the sync server.
#[derive(
    Copy,
    Clone,
    Debug,
    Default,
    Display,
    PartialEq,
    Eq,
    Hash,
    Deserialize,
    Serialize,
    ValueEnum,
    JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum SyncMode {
    /// Upload this machine's records and download records from other machines.
    #[default]
    #[display("full")]
    Full,
    /// Upload this machine's records without downloading records from other machines.
    #[display("upload")]
    Upload,
    /// Download records from other machines without uploading this machine's records.
    #[display("download")]
    Download,
    /// Do not sync encrypted records.
    #[display("off")]
    Off,
}

impl SyncMode {
    /// Every sync mode, in the order shown to the user.
    pub const EACH: [Self; 4] = [Self::Full, Self::Upload, Self::Download, Self::Off];

    /// The config and flag spelling of this mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Upload => "upload",
            Self::Download => "download",
            Self::Off => "off",
        }
    }

    /// Whether this mode uploads local encrypted records during sync.
    #[must_use]
    pub const fn uploads(self) -> bool {
        matches!(self, Self::Full | Self::Upload)
    }

    /// Whether this mode downloads remote encrypted records during sync.
    #[must_use]
    pub const fn downloads(self) -> bool {
        matches!(self, Self::Full | Self::Download)
    }
}

/// The `[sync]` section of `config.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(default)]
pub struct Settings {
    /// How this machine syncs encrypted records: `full` uploads and downloads, `upload` only
    /// uploads this machine's records, `download` only downloads records from other machines, and
    /// `off` disables encrypted record sync.
    pub mode: SyncMode,
}
