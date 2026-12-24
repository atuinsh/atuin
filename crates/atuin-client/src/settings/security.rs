//! The `[security]` section of `config.toml`: what Atuin keeps out of what it stores, on top of
//! its built-in rules.

use atuin_common::secrets::files::SensitiveFiles;
use atuin_common::secrets::{BuiltinSecrets, Redactor};
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Security {
    /// Regular expressions for credentials of your own, redacted wherever Atuin redacts: in
    /// captured command output, in AI sessions, and in desktop capture.
    ///
    /// When a pattern names a `secret` capture group, only that group is redacted; otherwise the
    /// whole match is redacted. For example, `api-key: (?<secret>\w+)` redacts only the key
    /// value.
    #[serde(with = "serde_regex", default, skip_serializing)]
    #[schemars(with = "Vec<String>")]
    pub redact_patterns: Vec<Regex>,

    /// Files of your own whose contents are credentials, on top of the built-in ones (`.env`,
    /// `~/.ssh/id_*`, `~/.aws/credentials`, ...): what an AI agent reads out of them or writes to
    /// them is not captured, nor the output of a command naming one. A glob without a `/` is
    /// matched against a file's name (`*.secret`); one with a `/` against its path
    /// (`~/work/creds/**`).
    #[serde(default)]
    pub sensitive_files: Vec<String>,
}

impl Security {
    /// Redaction with [`Self::redact_patterns`], and with the built-in patterns as `builtin`
    /// says.
    #[must_use]
    pub fn redactor(&self, builtin: BuiltinSecrets) -> Redactor {
        Redactor::new(self.redact_patterns.clone(), builtin)
    }

    /// The files whose contents are credentials: the built-in ones, `key_path` (Atuin's own
    /// encryption key) and [`Self::sensitive_files`].
    #[must_use]
    pub fn sensitive_files(&self, key_path: &std::path::Path) -> SensitiveFiles {
        SensitiveFiles::new(&self.sensitive_files, &[key_path.to_path_buf()], dirs::home_dir())
    }
}
