//! Embedded files that build.rs deflated into `OUT_DIR`, inflated where they are read.

use std::io::Read as _;

use flate2::bufread::DeflateDecoder;

/// `deflated!("assets/logo/logo.svg")`: `OUT_DIR`'s `assets/logo/logo.svg.deflate`, embedded.
macro_rules! deflated {
    ($path:expr) => {
        $crate::deflated::Deflated {
            path: $path,
            deflated: include_bytes!(concat!(env!("OUT_DIR"), "/", $path, ".deflate")),
        }
    };
}
pub(crate) use deflated;

/// A file build.rs deflated, as `deflated!` embeds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Deflated {
    /// Its path in `OUT_DIR` without `.deflate`.
    pub path: &'static str,
    pub deflated: &'static [u8],
}

#[derive(Debug, thiserror::Error)]
#[error("the embedded {path} does not inflate: {source}")]
pub(crate) struct InflateError {
    path: &'static str,
    #[source]
    source: std::io::Error,
}

impl Deflated {
    /// # Errors
    /// The bytes are not deflate data.
    pub(crate) fn inflate(self) -> Result<Vec<u8>, InflateError> {
        let mut bytes = Vec::new();
        let read = DeflateDecoder::new(self.deflated).read_to_end(&mut bytes);
        read.map_err(|source| self.error(source))?;
        Ok(bytes)
    }

    /// # Errors
    /// The bytes are not deflate data, or not UTF-8 once inflated.
    pub(crate) fn text(self) -> Result<String, InflateError> {
        let mut text = String::new();
        let read = DeflateDecoder::new(self.deflated).read_to_string(&mut text);
        read.map_err(|source| self.error(source))?;
        Ok(text)
    }

    const fn error(self, source: std::io::Error) -> InflateError {
        InflateError {
            path: self.path,
            source,
        }
    }
}
