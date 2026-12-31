mod client;
mod server;

use serde::{Deserialize, Serialize};

pub use self::client::{Client, ClientError};
pub use self::server::{Server, ServerError};

#[derive(Debug, Serialize, Deserialize)]
pub enum Answer {
    Copied,
    Failed(#[serde(with = "ErrorDef")] arboard::Error),
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "arboard::Error")]
#[non_exhaustive]
enum ErrorDef {
    ContentNotAvailable,
    ClipboardNotSupported,
    ClipboardOccupied,
    ConversionFailure,
    Unknown {
        description: String,
    },
}
