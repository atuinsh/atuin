//! JSON utilities: framed lists, streaming, and the schemas of config files.

pub mod framed;
mod framing;
pub mod js;
#[cfg(feature = "jsonl")]
pub mod jsonl;
pub mod schema;

pub use framing::{JsonFramer, JsonFraming};
