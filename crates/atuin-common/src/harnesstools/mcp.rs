//! Register atuin's MCP server (`atuin mcp`) with a harness, so its agent can search the user's
//! history, command output and agent sessions.

use std::path::{Path, PathBuf};

use enum_dispatch::enum_dispatch;
use serde_json::{Value, json};
use toml_edit::{DocumentMut, Item};

use super::Harness;
use super::amp::{self, Amp};
use super::antigravity::Antigravity;
use super::autolith::{self, Autolith};
use super::ccode::Ccode;
use super::cli::{self, CliError};
use super::codex::{self, Codex};
use super::copilot::{self, Copilot};
use super::grok::{self, Grok};
use super::hermes::cli::{HermesCliError, HermesCommand};
use super::hermes::{self, Hermes};
use super::kiro::{self, Kiro};
use super::opencode::{self, Opencode};
use super::pi::{Flavour, Pi};
use super::vibe::{self, Vibe};
use crate::atuin_exe;
use crate::dirs::home_dir;
use crate::env::var_nonempty;
use crate::path::{AbsPathBuf, PathBufExt as _};

#[derive(Debug, thiserror::Error)]
pub enum InstallMcpError {
    #[error("unexpected io error")]
    Io(
        #[from]
        #[source]
        std::io::Error,
    ),

    #[error(transparent)]
    Executable(#[from] crate::atuin_exe::LaunchPathError),

    #[error("could not parse {} as JSON", .0.display())]
    Json(PathBuf, #[source] serde_json::Error),

    #[error("{} has an unexpected shape: `{}` is not an object", .0.display(), .1)]
    Malformed(PathBuf, &'static str),

    #[error("could not save the config")]
    Replace(
        #[from]
        #[source]
        crate::fs::ReplaceError,
    ),

    #[error("`{0}` is not in your PATH; install it first")]
    NotFound(&'static str),

    #[error("`{0}` failed")]
    Failed(String),

    #[error("`{command}` failed: {said}")]
    FailedSaying {
        command: String,
        said: String,
    },

    #[error("the atuin executable path is not valid UTF-8: {}", .0.display())]
    NonUtf8Executable(PathBuf),

    #[error("could not parse {} as TOML", .0.display())]
    Toml(PathBuf, #[source] toml_edit::TomlError),

    #[error("could not parse {} as YAML", .0.display())]
    Yaml(PathBuf, #[source] yaml_rust2::ScanError),

    #[error("couldn't take `{key}` out of {} ({cause}): remove it yourself", .path.display())]
    RemoveByHand {
        path: PathBuf,
        key: &'static str,
        cause: HermesCliError,
    },

    #[error("{0}")]
    Unsupported(&'static str),
}

impl From<CliError> for InstallMcpError {
    fn from(err: CliError) -> Self {
        match err {
            CliError::NotFound(program) => Self::NotFound(program),
            CliError::Io { cause, .. } => Self::Io(cause),
            CliError::Failed {
                command,
                said: Some(said),
            } => Self::FailedSaying { command, said },
            CliError::Failed {
                command,
                said: None,
            } => Self::Failed(command),
        }
    }
}

impl From<HermesCliError> for InstallMcpError {
    fn from(err: HermesCliError) -> Self {
        match err {
            HermesCliError::NotFound => Self::NotFound("hermes"),
            HermesCliError::Failed(printed) => {
                Self::Failed(format!("hermes config set: {printed}"))
            }
            HermesCliError::TimedOut => Self::Failed(format!("hermes config set: {err}")),
            HermesCliError::Io(err) => Self::Io(err),
        }
    }
}

/// Registers atuin's MCP server (`atuin mcp`) with a harness at user scope.
#[enum_dispatch]
pub trait InstallMcp: Harness {
    /// The user config that registration writes. Either the harness's own `mcp add` writes it, or
    /// atuin does.
    fn mcp_config_path(&self) -> PathBuf;

    /// Whether [`Self::mcp_config_path`] exists. This detects agents that have a config without
    /// starting their executables. It does not check whether the atuin server is registered.
    fn has_mcp_config(&self) -> bool {
        self.mcp_config_path().is_file()
    }

    /// Whether Atuin can register its MCP server with this harness. Setup leaves a harness whose
    /// config it cannot write alone, keeping whatever registration the user made by hand.
    fn offers_mcp(&self) -> bool {
        true
    }

    /// The program that [`Self::install_mcp`] runs to register the server. That program has to be
    /// in `PATH`. By default, it is the harness's own [`Harness::program`]. It is `None` for a
    /// harness whose config atuin writes itself.
    fn mcp_program(&self) -> Option<&'static str> {
        Some(self.program())
    }

    /// Registers the server. Any `atuin` server that is already registered is replaced, so that a
    /// rerun picks up a binary that has moved.
    #[allow(async_fn_in_trait)]
    async fn install_mcp(&self) -> Result<(), InstallMcpError>;

    /// Whether an `atuin` server is registered in [`Self::mcp_config_path`].
    #[allow(async_fn_in_trait)]
    async fn has_mcp(&self) -> Result<bool, InstallMcpError>;

    /// Unregister the `atuin` server, leaving the rest of the config as it is. `false` when there
    /// was none.
    #[allow(async_fn_in_trait)]
    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError>;
}

impl InstallMcp for Amp {
    fn mcp_config_path(&self) -> PathBuf {
        amp::config_dir().joined("settings.json")
    }

    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        let atuin = executable().await?;
        // `amp mcp add` refuses a name that's taken.
        cli::run_ignoring_failure(self.program(), &["mcp", "remove", "atuin"]).await;
        run(self.program(), &["mcp", "add", "atuin", "--", atuin, "mcp"]).await
    }

    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        json_has_server(&self.mcp_config_path(), "amp.mcpServers").await
    }

    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        if !self.has_mcp().await? {
            return Ok(false);
        }
        run(self.program(), &["mcp", "remove", "atuin"]).await?;
        Ok(true)
    }
}

impl InstallMcp for Antigravity {
    /// agy keeps its MCP servers in `~/.gemini/config/mcp_config.json`, beside its app data.
    fn mcp_config_path(&self) -> PathBuf {
        home_dir().joined(".gemini").joined("config").joined("mcp_config.json")
    }

    /// `agy mcp add` replaces a server already there.
    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        let atuin = executable().await?;
        run(self.program(), &["mcp", "add", "atuin", atuin, "mcp"]).await
    }

    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        json_has_server(&self.mcp_config_path(), "mcpServers").await
    }

    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        remove_from_config(&self.mcp_config_path(), "mcpServers").await
    }
}

impl InstallMcp for Autolith {
    /// Autolith reads `${XDG_CONFIG_HOME:-~/.config}/autolith/mcp.sexp`, a Lisp S-expression
    /// manifest. This build does not write it yet.
    fn mcp_config_path(&self) -> PathBuf {
        autolith::config_dir().joined("mcp.sexp")
    }

    fn mcp_program(&self) -> Option<&'static str> {
        None
    }

    fn offers_mcp(&self) -> bool {
        false
    }

    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        Err(InstallMcpError::Unsupported("Autolith MCP configuration can't be written yet"))
    }

    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        Ok(false)
    }

    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        Ok(false)
    }
}

impl InstallMcp for Ccode {
    fn mcp_config_path(&self) -> PathBuf {
        var_nonempty("CLAUDE_CONFIG_DIR").map_or_else(
            || home_dir().joined(".claude.json"),
            |dir| PathBuf::from(dir).joined(".claude.json"),
        )
    }

    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        let atuin = executable().await?;
        // `claude mcp add` refuses a name that's taken.
        cli::run_ignoring_failure(self.program(), &["mcp", "remove", "--scope", "user", "atuin"])
            .await;
        run(self.program(), &["mcp", "add", "--scope", "user", "atuin", "--", atuin, "mcp"]).await
    }

    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        json_has_server(&self.mcp_config_path(), "mcpServers").await
    }

    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        if !self.has_mcp().await? {
            return Ok(false);
        }
        run(self.program(), &["mcp", "remove", "--scope", "user", "atuin"]).await?;
        Ok(true)
    }
}

impl InstallMcp for Codex {
    fn mcp_config_path(&self) -> PathBuf {
        codex::home().joined("config.toml")
    }

    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        let atuin = executable().await?;
        run(self.program(), &["mcp", "add", "atuin", "--", atuin, "mcp"]).await
    }

    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        toml_has_server(&self.mcp_config_path()).await
    }

    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        remove_toml_server(&self.mcp_config_path()).await
    }
}

impl InstallMcp for Copilot {
    fn mcp_config_path(&self) -> PathBuf {
        copilot::copilot_home().joined("mcp-config.json")
    }

    /// `copilot mcp add` writes `~/.copilot/mcp-config.json`. It replaces any server that has the
    /// same name.
    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        let atuin = executable().await?;
        run(self.program(), &["mcp", "add", "atuin", "--", atuin, "mcp"]).await
    }

    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        json_has_server(&self.mcp_config_path(), "mcpServers").await
    }

    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        remove_from_config(&self.mcp_config_path(), "mcpServers").await
    }
}

impl InstallMcp for Grok {
    fn mcp_config_path(&self) -> PathBuf {
        grok::home().joined("config.toml")
    }

    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        let atuin = executable().await?;
        run(self.program(), &["mcp", "add", "atuin", "--", atuin, "mcp"]).await
    }

    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        toml_has_server(&self.mcp_config_path()).await
    }

    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        remove_toml_server(&self.mcp_config_path()).await
    }
}

impl InstallMcp for Hermes {
    fn mcp_config_path(&self) -> PathBuf {
        hermes::mcp::config_path(hermes::install_home().path())
    }

    /// Through `hermes config set` (see [`hermes::mcp::install`]), so `mcp_program` stays the
    /// default, `hermes`, with where this shell's atuin keeps its config and data in the server's
    /// `env` ([`location_env`](crate::atuin_exe::location_env)).
    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        let hermes = HermesCommand::new(&hermes::install_home());
        let env = crate::atuin_exe::location_env(crate::env::vars_utf8());
        Ok(hermes::mcp::install(&hermes, executable().await?, &env).await?)
    }

    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        yaml_has_server(&self.mcp_config_path()).await
    }

    /// Through `hermes config unset` (see [`hermes::mcp::uninstall`]), as atuin can't write
    /// `config.yaml` itself without losing its comments. A Hermes that can't, as one not in
    /// `PATH`, or one from before `config unset`, leaves it to the user.
    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        if !self.has_mcp().await? {
            return Ok(false);
        }
        let hermes = HermesCommand::new(&hermes::install_home());
        let unset = hermes::mcp::uninstall(&hermes).await;
        unset.map_err(|cause| InstallMcpError::RemoveByHand {
            path: self.mcp_config_path(),
            key: "mcp_servers.atuin",
            cause,
        })?;
        Ok(true)
    }
}

impl InstallMcp for Kiro {
    fn mcp_config_path(&self) -> PathBuf {
        kiro_config_path(&kiro::kiro_home())
    }

    /// Atuin writes Kiro's config itself instead of running `kiro-cli`. The binary has a different
    /// name on each platform, and the config file is plain JSON.
    fn mcp_program(&self) -> Option<&'static str> {
        None
    }

    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        install_kiro(&self.mcp_config_path(), executable().await?).await
    }

    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        json_has_server(&self.mcp_config_path(), "mcpServers").await
    }

    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        remove_from_config(&self.mcp_config_path(), "mcpServers").await
    }
}

impl InstallMcp for Vibe {
    fn mcp_config_path(&self) -> PathBuf {
        vibe::home().joined("config.toml")
    }

    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        let atuin = executable().await?;
        // `vibe mcp add` keeps a server that is already there.
        cli::run_ignoring_failure(self.program(), &["mcp", "remove", "atuin"]).await;
        run(self.program(), &[
            "mcp",
            "add",
            "atuin",
            "--transport",
            "stdio",
            "--command",
            atuin,
            "--arg",
            "mcp",
        ])
        .await
    }

    /// Vibe lists its servers as an array of tables, `[[mcp_servers]]`, each named by `name`.
    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        let Some((_, _, doc)) = read_toml(&self.mcp_config_path()).await? else {
            return Ok(false);
        };
        Ok(doc.get("mcp_servers").is_some_and(vibe_has_atuin))
    }

    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        if !self.has_mcp().await? {
            return Ok(false);
        }
        run(self.program(), &["mcp", "remove", "atuin"]).await?;
        Ok(true)
    }
}

impl InstallMcp for Opencode {
    fn mcp_config_path(&self) -> PathBuf {
        opencode::config_dir().joined("opencode.json")
    }

    /// Atuin writes opencode's config itself instead of running `opencode mcp add`. In opencode
    /// 1.x, that command only prompts. In 2.0, it writes `mcp.servers`, which 2.0 doesn't load.
    /// Both versions load `mcp.<name>`.
    fn mcp_program(&self) -> Option<&'static str> {
        None
    }

    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        install_opencode(&self.mcp_config_path(), executable().await?).await
    }

    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        json_has_server(&self.mcp_config_path(), "mcp").await
    }

    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        remove_from_config(&self.mcp_config_path(), "mcp").await
    }
}

impl InstallMcp for Pi {
    fn mcp_config_path(&self) -> PathBuf {
        self.flavour().agent_dir().joined("mcp.json")
    }

    /// omp has no `mcp add` command, so atuin writes [`Self::mcp_config_path`] itself. omp's own
    /// `/mcp add` writes the same file.
    fn mcp_program(&self) -> Option<&'static str> {
        match self.flavour() {
            Flavour::Pi => Some(self.program()),
            Flavour::Omp => None,
        }
    }

    async fn install_mcp(&self) -> Result<(), InstallMcpError> {
        let atuin = executable().await?;
        match self.mcp_program() {
            Some(program) => run(program, &["mcp", "add", "atuin", "--", atuin, "mcp"]).await,
            None => {
                let server = json!({"command": atuin, "args": ["mcp"]});
                add_to_config(&self.mcp_config_path(), json!({}), "mcpServers", server).await
            }
        }
    }

    async fn has_mcp(&self) -> Result<bool, InstallMcpError> {
        json_has_server(&self.mcp_config_path(), "mcpServers").await
    }

    /// From the file, which `pi mcp add` writes too.
    async fn uninstall_mcp(&self) -> Result<bool, InstallMcpError> {
        remove_from_config(&self.mcp_config_path(), "mcpServers").await
    }
}

/// The config file at `path`, as it is and its path with its links resolved, so that a write goes
/// where it is. `None` when there's no file.
async fn read_config(path: &Path) -> Result<Option<(PathBuf, Vec<u8>)>, InstallMcpError> {
    // A config linked from a dotfiles repo is saved there, keeping the link.
    let path =
        AbsPathBuf::canonicalize_async(path).await.map_or_else(|_| path.to_owned(), PathBuf::from);
    match tokio::fs::read(&path).await {
        Ok(read) => Ok(Some((path, read))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Write `text` over the config at `path` that read `read`, unless it's changed since.
fn rewrite_config(path: &Path, read: &[u8], text: &str) -> Result<(), InstallMcpError> {
    match crate::fs::replace(path, text.as_bytes(), |now| now == read) {
        Err(err) if !err.replaced() => Err(err.into()),
        _ => Ok(()),
    }
}

/// Parse a JSON or JSONC config file.
///
/// Comments and trailing commas are stripped only when strict JSON parsing fails, so valid JSON
/// takes the direct path and malformed inputs keep their original error.
fn parse_json(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice(bytes).or_else(|err| {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Err(err);
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let stripped = strip_jsonc(text);
        serde_json::from_str(&stripped).map_err(|_| err)
    })
}

/// Remove line comments, block comments, and trailing commas outside string literals.
fn strip_jsonc(input: &str) -> String {
    let without_comments = strip_json_comments(input);
    strip_trailing_commas(&without_comments)
}

/// Remove `//` and `/* ... */` comments outside JSON string literals while keeping newlines.
fn strip_json_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            let ch = input[i..].chars().next().expect("index stays on a UTF-8 boundary");
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/'
            && bytes.get(i + 1) == Some(&b'*')
            && let Some(end) = input[i + 2..].find("*/")
        {
            for ch in input[i..i + 2 + end + 2].chars() {
                if ch == '\n' {
                    out.push('\n');
                }
            }
            i += 2 + end + 2;
            continue;
        }
        let ch = input[i..].chars().next().expect("index stays on a UTF-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Remove commas outside string literals that are followed only by whitespace before `}` or `]`.
fn strip_trailing_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            let ch = input[i..].chars().next().expect("index stays on a UTF-8 boundary");
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b',' {
            let next = bytes[i + 1..].iter().find(|byte| !byte.is_ascii_whitespace());
            if matches!(next, Some(b'}' | b']')) {
                i += 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().expect("index stays on a UTF-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Insert or replace `root[key]["atuin"] = server` in a JSONC document while preserving comments
/// and surrounding formatting. Returns `None` if the JSONC structure cannot be edited in place
/// with the same parsed result as `expected`.
fn jsonc_set_server(input: &str, key: &str, server: &Value, expected: &Value) -> Option<String> {
    let (bom, body) = match input.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", input),
    };
    let mut cursor = JsoncCursor::new(body);
    let root = cursor.parse_object()?;
    let edited = if let Some(section) = root.entries.iter().rfind(|e| e.key == key) {
        let mut sub = JsoncCursor::at(body, section.val_start);
        let servers = sub.parse_object()?;
        jsonc_upsert_entry(body, &servers, "atuin", server)
    } else {
        let wrapped = json!({ "atuin": server });
        jsonc_upsert_entry(body, &root, key, &wrapped)
    };
    let out = format!("{bom}{edited}");
    // Verify the edited document parses identically to `expected` (catches duplicate keys).
    (parse_json(out.as_bytes()).ok().as_ref() == Some(expected)).then_some(out)
}

/// Remove `root[key]["atuin"]` from a JSONC document while preserving comments and surrounding
/// formatting. Returns `None` if the entry was absent or the edit would not match `expected`.
fn jsonc_remove_server(input: &str, key: &str, expected: &Value) -> Option<String> {
    let (bom, body) = match input.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", input),
    };
    let mut cursor = JsoncCursor::new(body);
    let root = cursor.parse_object()?;
    let section = root.entries.iter().rfind(|e| e.key == key)?;
    let mut sub = JsoncCursor::at(body, section.val_start);
    let servers = sub.parse_object()?;
    let idx = servers.entries.iter().rposition(|e| e.key == "atuin")?;
    let entry = &servers.entries[idx];

    let line_start = body[..entry.key_start].rfind('\n').map_or(0, |n| n + 1);
    let del_start = if body[line_start..entry.key_start].bytes().all(|b| matches!(b, b' ' | b'\t'))
    {
        line_start
    } else {
        entry.key_start
    };
    let after = entry.comma_after.map_or(entry.val_end, |c| c + 1);
    let del_end = consume_blank_line_tail(body, after);

    // If this was the last entry without a trailing comma, also drop the previous entry's comma.
    let drop_prev_comma = entry
        .comma_after
        .is_none()
        .then(|| idx.checked_sub(1))
        .flatten()
        .and_then(|prev_idx| servers.entries[prev_idx].comma_after);

    let mut edited = String::with_capacity(body.len());
    if let Some(comma) = drop_prev_comma {
        edited.push_str(&body[..comma]);
        edited.push_str(&body[comma + 1..del_start]);
    } else {
        edited.push_str(&body[..del_start]);
    }
    edited.push_str(&body[del_end..]);

    let out = format!("{bom}{edited}");
    (parse_json(out.as_bytes()).ok().as_ref() == Some(expected)).then_some(out)
}

/// Consume trailing spaces/tabs through the line ending when nothing else (such as an inline
/// comment) follows `pos` on the same line.
fn consume_blank_line_tail(src: &str, pos: usize) -> usize {
    let rest = &src[pos..];
    let ws_len = rest.bytes().take_while(|b| matches!(b, b' ' | b'\t')).count();
    match rest.as_bytes().get(ws_len) {
        Some(b'\n') => pos + ws_len + 1,
        Some(b'\r') if rest.as_bytes().get(ws_len + 1) == Some(&b'\n') => pos + ws_len + 2,
        _ => pos,
    }
}

/// Insert or replace `entry_key` in `obj`, preserving comments elsewhere in `src`.
fn jsonc_upsert_entry(src: &str, obj: &ObjectSpan, entry_key: &str, value: &Value) -> String {
    let pretty = serde_json::to_string_pretty(value).expect("serde_json::Value always serializes");
    if let Some(existing) = obj.entries.iter().rfind(|e| e.key == entry_key) {
        let indent = line_indent(src, existing.key_start);
        let formatted = indent_multiline(&pretty, indent);
        let mut out = String::with_capacity(src.len() + formatted.len());
        out.push_str(&src[..existing.val_start]);
        out.push_str(&formatted);
        out.push_str(&src[existing.val_end..]);
        return out;
    }

    let close_line_start = src[..obj.close_brace].rfind('\n').map_or(0, |n| n + 1);
    let close_own_line =
        src[close_line_start..obj.close_brace].bytes().all(|b| matches!(b, b' ' | b'\t'));
    let close_indent = if close_own_line {
        &src[close_line_start..obj.close_brace]
    } else {
        line_indent(src, obj.open_brace)
    };
    let entry_indent = obj
        .entries
        .last()
        .map(|e| line_indent(src, e.key_start).to_owned())
        .unwrap_or_else(|| format!("{close_indent}  "));
    let quoted_key = serde_json::to_string(entry_key).expect("string always serializes");
    let formatted = indent_multiline(&pretty, &entry_indent);

    let need_comma_at =
        obj.entries.last().filter(|last| last.comma_after.is_none()).map(|last| last.val_end);
    let trailing_comma = if obj.entries.last().is_some_and(|last| last.comma_after.is_some()) {
        ","
    } else {
        ""
    };

    let insert_at = if close_own_line {
        close_line_start
    } else {
        obj.close_brace
    };

    let mut out = String::with_capacity(src.len() + formatted.len() + 32);
    if let Some(comma_pos) = need_comma_at {
        out.push_str(&src[..comma_pos]);
        out.push(',');
        out.push_str(&src[comma_pos..insert_at]);
    } else {
        out.push_str(&src[..insert_at]);
    }

    if close_own_line {
        out.push_str(&entry_indent);
        out.push_str(&quoted_key);
        out.push_str(": ");
        out.push_str(&formatted);
        out.push_str(trailing_comma);
        out.push('\n');
    } else {
        out.push('\n');
        out.push_str(&entry_indent);
        out.push_str(&quoted_key);
        out.push_str(": ");
        out.push_str(&formatted);
        out.push_str(trailing_comma);
        out.push('\n');
        out.push_str(close_indent);
    }
    out.push_str(&src[insert_at..]);
    out
}

fn line_indent(src: &str, pos: usize) -> &str {
    let start = src[..pos].rfind('\n').map_or(0, |n| n + 1);
    let len = src[start..pos].bytes().take_while(|b| matches!(b, b' ' | b'\t')).count();
    &src[start..start + len]
}

fn indent_multiline(pretty: &str, indent: &str) -> String {
    let mut out = String::with_capacity(pretty.len() + indent.len() * 4);
    for (idx, line) in pretty.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
            out.push_str(indent);
        }
        out.push_str(line);
    }
    out
}

struct ObjectSpan {
    open_brace: usize,
    close_brace: usize,
    entries: Vec<EntrySpan>,
}

struct EntrySpan {
    key: String,
    key_start: usize,
    val_start: usize,
    val_end: usize,
    comma_after: Option<usize>,
}

struct JsoncCursor<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> JsoncCursor<'a> {
    const fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    const fn at(src: &'a str, pos: usize) -> Self {
        Self { src, pos }
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn skip_ws_and_comments(&mut self) -> Option<()> {
        let bytes = self.src.as_bytes();
        loop {
            while self.pos < bytes.len() && bytes[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if bytes.get(self.pos) == Some(&b'/') && bytes.get(self.pos + 1) == Some(&b'/') {
                self.pos += 2;
                while self.pos < bytes.len() && bytes[self.pos] != b'\n' {
                    self.pos += 1;
                }
                continue;
            }
            if bytes.get(self.pos) == Some(&b'/') && bytes.get(self.pos + 1) == Some(&b'*') {
                let end = self.src[self.pos + 2..].find("*/")?;
                self.pos += 2 + end + 2;
                continue;
            }
            return Some(());
        }
    }

    fn parse_string(&mut self) -> Option<(usize, usize, String)> {
        self.skip_ws_and_comments()?;
        let start = self.pos;
        if self.peek()? != b'"' {
            return None;
        }
        self.pos += 1;
        let bytes = self.src.as_bytes();
        let mut escaped = false;
        while self.pos < bytes.len() {
            let b = bytes[self.pos];
            self.pos += 1;
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                let decoded: String = serde_json::from_str(&self.src[start..self.pos]).ok()?;
                return Some((start, self.pos, decoded));
            }
        }
        None
    }

    fn skip_value(&mut self) -> Option<(usize, usize)> {
        self.skip_ws_and_comments()?;
        let start = self.pos;
        match self.peek()? {
            b'"' => {
                let (_, end, _) = self.parse_string()?;
                Some((start, end))
            }
            b'{' => {
                let obj = self.parse_object()?;
                Some((start, obj.close_brace + 1))
            }
            b'[' => {
                self.pos += 1;
                loop {
                    self.skip_ws_and_comments()?;
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        return Some((start, self.pos));
                    }
                    self.skip_value()?;
                    self.skip_ws_and_comments()?;
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                        continue;
                    }
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        return Some((start, self.pos));
                    }
                    return None;
                }
            }
            _ => {
                let bytes = self.src.as_bytes();
                while self.pos < bytes.len() {
                    let b = bytes[self.pos];
                    if b.is_ascii_whitespace() || matches!(b, b',' | b'}' | b']' | b'/') {
                        break;
                    }
                    self.pos += 1;
                }
                (self.pos > start).then_some((start, self.pos))
            }
        }
    }

    fn parse_object(&mut self) -> Option<ObjectSpan> {
        self.skip_ws_and_comments()?;
        if self.peek()? != b'{' {
            return None;
        }
        let open_brace = self.pos;
        self.pos += 1;
        let mut entries = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            if self.peek() == Some(b'}') {
                let close_brace = self.pos;
                self.pos += 1;
                return Some(ObjectSpan {
                    open_brace,
                    close_brace,
                    entries,
                });
            }
            let (key_start, _, key) = self.parse_string()?;
            self.skip_ws_and_comments()?;
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            let (val_start, val_end) = self.skip_value()?;
            self.skip_ws_and_comments()?;
            let comma_after = if self.peek() == Some(b',') {
                let c = self.pos;
                self.pos += 1;
                Some(c)
            } else {
                None
            };
            entries.push(EntrySpan {
                key,
                key_start,
                val_start,
                val_end,
                comma_after,
            });
            if comma_after.is_none() {
                self.skip_ws_and_comments()?;
                if self.peek() != Some(b'}') {
                    return None;
                }
            }
        }
    }
}

/// Whether the JSON config at `path` has an `atuin` server in its `key` object.
async fn json_has_server(path: &Path, key: &str) -> Result<bool, InstallMcpError> {
    let Some((path, read)) = read_config(path).await? else {
        return Ok(false);
    };
    let root: Value = parse_json(&read).map_err(|err| InstallMcpError::Json(path, err))?;
    Ok(root.get(key).and_then(|servers| servers.get("atuin")).is_some())
}

/// Take the `atuin` server out of the `key` object of the JSON config at `path`, as
/// [`add_to_config`] puts it there. `false` when there was none.
async fn remove_from_config(path: &Path, key: &str) -> Result<bool, InstallMcpError> {
    let Some((path, read)) = read_config(path).await? else {
        return Ok(false);
    };
    let mut root: Value =
        parse_json(&read).map_err(|err| InstallMcpError::Json(path.clone(), err))?;
    let servers = root.get_mut(key).and_then(Value::as_object_mut);
    if servers.and_then(|servers| servers.remove("atuin")).is_none() {
        return Ok(false);
    }
    let text = if serde_json::from_slice::<Value>(&read).is_err()
        && let Ok(raw) = std::str::from_utf8(&read)
        && let Some(edited) = jsonc_remove_server(raw, key, &root)
    {
        edited
    } else {
        serde_json::to_string_pretty(&root)
            .map_err(|err| InstallMcpError::Json(path.clone(), err))?
            + "\n"
    };
    rewrite_config(&path, &read, &text)?;
    crate::userio::log::info!("mcp-server-removed", path = path.display().to_string());
    Ok(true)
}

/// The TOML config at `path` as `mcp add` writes Codex's and Grok's, `None` when there's none.
async fn read_toml(
    path: &Path,
) -> Result<Option<(PathBuf, Vec<u8>, DocumentMut)>, InstallMcpError> {
    let Some((path, read)) = read_config(path).await? else {
        return Ok(None);
    };
    let doc = String::from_utf8_lossy(&read).parse::<DocumentMut>();
    let doc = doc.map_err(|err| InstallMcpError::Toml(path.clone(), err))?;
    Ok(Some((path, read, doc)))
}

/// Whether the TOML config at `path` has an `atuin` server in `mcp_servers`.
async fn toml_has_server(path: &Path) -> Result<bool, InstallMcpError> {
    let Some((_, _, doc)) = read_toml(path).await? else {
        return Ok(false);
    };
    Ok(doc.get("mcp_servers").and_then(|servers| servers.get("atuin")).is_some())
}

/// Take the `atuin` server out of `mcp_servers` in the TOML config at `path`, keeping the rest
/// of the file as it is. `false` when there was none.
async fn remove_toml_server(path: &Path) -> Result<bool, InstallMcpError> {
    let Some((path, read, mut doc)) = read_toml(path).await? else {
        return Ok(false);
    };
    let servers = doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut);
    if servers.and_then(|servers| servers.remove("atuin")).is_none() {
        return Ok(false);
    }
    rewrite_config(&path, &read, &doc.to_string())?;
    crate::userio::log::info!("mcp-server-removed", path = path.display().to_string());
    Ok(true)
}

/// Whether the YAML config at `path` has an `atuin` server in `mcp_servers`, as Hermes's does.
async fn yaml_has_server(path: &Path) -> Result<bool, InstallMcpError> {
    let Some((path, read)) = read_config(path).await? else {
        return Ok(false);
    };
    let docs = yaml_rust2::YamlLoader::load_from_str(&String::from_utf8_lossy(&read))
        .map_err(|err| InstallMcpError::Yaml(path, err))?;
    Ok(docs.first().is_some_and(|doc| !doc["mcp_servers"]["atuin"].is_badvalue()))
}

/// The atuin for a harness to launch. Harnesses don't necessarily have the user's `PATH`, so it's
/// an absolute path: see [`atuin_exe::launch_path`].
async fn executable() -> Result<&'static str, InstallMcpError> {
    let path = atuin_exe::launch_path().await?;
    path.to_str().ok_or_else(|| InstallMcpError::NonUtf8Executable(path.to_owned()))
}

/// [`cli::run`], which keeps what the program prints off the terminal.
async fn run(program: &'static str, args: &[&str]) -> Result<(), InstallMcpError> {
    Ok(cli::run(program, args).await?)
}

/// Add the server to the opencode config at `path`, keeping the rest of it.
async fn install_opencode(path: &Path, atuin: &str) -> Result<(), InstallMcpError> {
    let server = json!({"type": "local", "command": [atuin, "mcp"], "enabled": true});
    let new = json!({"$schema": "https://opencode.ai/config.json"});
    add_to_config(path, new, "mcp", server).await
}

/// Kiro's user-level MCP config under its home (`$KIRO_HOME`, else `~/.kiro`): the file
/// `kiro-cli mcp add --scope global` writes, which every session loads.
fn kiro_config_path(kiro_home: &Path) -> PathBuf {
    kiro_home.join("settings").joined("mcp.json")
}

/// Add the server to the Kiro config at `path`, keeping the rest of it, as `kiro-cli mcp add
/// --scope global` would (Kiro CLI 2.36.0). Not through `kiro-cli` itself: its binary is named
/// differently per platform, and the file is plain JSON.
async fn install_kiro(path: &Path, atuin: &str) -> Result<(), InstallMcpError> {
    let server = json!({"command": atuin, "args": ["mcp"], "env": {}});
    add_to_config(path, json!({}), "mcpServers", server).await
}

/// Add `server` as `atuin` to the `key` object of the JSON config at `path`, `new` when there is
/// none yet.
async fn add_to_config(
    path: &Path,
    new: Value,
    key: &'static str,
    server: Value,
) -> Result<(), InstallMcpError> {
    let (path, read) = match read_config(path).await? {
        Some((path, bytes)) => (path, Some(bytes)),
        None => (path.to_owned(), None),
    };
    let text = json_registration(&path, read.as_deref(), new, key, &server, true)?
        .expect("replacing a server always produces a registration");
    let registration = Registration {
        path: path.clone(),
        read,
        text,
    };
    registration.save().await?;
    crate::userio::log::info!("mcp-server-added", path = path.display().to_string());
    Ok(())
}

fn json_registration(
    path: &Path,
    read: Option<&[u8]>,
    new: Value,
    key: &'static str,
    server: &Value,
    replace: bool,
) -> Result<Option<String>, InstallMcpError> {
    let mut root: Value = match read {
        Some(read) => {
            parse_json(read).map_err(|err| InstallMcpError::Json(path.to_owned(), err))?
        }
        None => new,
    };
    if !replace && let Some(existing) = root.get(key).and_then(|servers| servers.get("atuin")) {
        if !existing.is_object() {
            return Err(InstallMcpError::Malformed(path.to_owned(), "atuin"));
        }
        return Ok(None);
    }
    root.as_object_mut()
        .and_then(|root| root.entry(key).or_insert_with(|| json!({})).as_object_mut())
        .ok_or_else(|| InstallMcpError::Malformed(path.to_owned(), key))?
        .insert("atuin".to_owned(), server.clone());

    let text = if let Some(read) = read
        && serde_json::from_slice::<Value>(read).is_err()
        && let Ok(raw) = std::str::from_utf8(read)
        && let Some(edited) = jsonc_set_server(raw, key, server, &root)
    {
        edited
    } else {
        serde_json::to_string_pretty(&root)
            .map_err(|err| InstallMcpError::Json(path.to_owned(), err))?
            + "\n"
    };
    Ok(Some(text))
}

/// A validated user-level MCP registration. Saving fails if the file changed in the meantime.
pub struct Registration {
    path: PathBuf,
    read: Option<Vec<u8>>,
    text: String,
}

impl Registration {
    /// Prepare a local registration without launching the agent. Keep an existing registration
    /// because the user may have customized its environment or tool permissions.
    pub async fn prepare(agent: super::AnyHarness) -> Result<Option<Self>, InstallMcpError> {
        use super::AnyHarness;

        let path = agent.mcp_config_path();
        let (path, read) = match read_config(&path).await? {
            Some((path, bytes)) => (path, Some(bytes)),
            None => (path, None),
        };
        let bytes = read.as_deref().unwrap_or_default();
        let atuin = executable().await?;
        let text = match agent {
            AnyHarness::Autolith(_) => return Ok(None),
            AnyHarness::Codex(_) | AnyHarness::Grok(_) | AnyHarness::Vibe(_) => {
                toml_registration(&path, bytes, atuin, matches!(agent, AnyHarness::Vibe(_)))?
            }
            AnyHarness::Hermes(_) => hermes_registration(&path, bytes, atuin)?,
            _ => {
                let mut server = json!({"command": atuin, "args": ["mcp"]});
                let mut new = json!({});
                let key = match agent {
                    AnyHarness::Amp(_) => "amp.mcpServers",
                    AnyHarness::Opencode(_) => {
                        server =
                            json!({"type": "local", "command": [atuin, "mcp"], "enabled": true});
                        new = json!({"$schema": "https://opencode.ai/config.json"});
                        "mcp"
                    }
                    AnyHarness::Copilot(_) => {
                        server["type"] = json!("local");
                        server["tools"] = json!(["*"]);
                        "mcpServers"
                    }
                    AnyHarness::Kiro(_) => {
                        server["env"] = json!({});
                        "mcpServers"
                    }
                    _ => "mcpServers",
                };
                json_registration(&path, read.as_deref(), new, key, &server, false)?
            }
        };
        Ok(text.map(|text| Self { path, read, text }))
    }

    /// Write the prepared registration atomically.
    pub async fn save(self) -> Result<(), InstallMcpError> {
        if let Some(read) = self.read {
            rewrite_config(&self.path, &read, &self.text)?;
        } else {
            if let Some(parent) = self.path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            crate::fs::write_new(&self.path, self.text.as_bytes())?;
        }
        Ok(())
    }
}

fn vibe_has_atuin(servers: &Item) -> bool {
    if let Some(array) = servers.as_array() {
        return array.iter().any(|entry| {
            entry.as_inline_table().and_then(|t| t.get("name")).and_then(toml_edit::Value::as_str)
                == Some("atuin")
        });
    }
    servers.as_array_of_tables().is_some_and(|tables| {
        tables.iter().any(|entry| entry.get("name").and_then(Item::as_str) == Some("atuin"))
    })
}

fn toml_registration(
    path: &Path,
    bytes: &[u8],
    atuin: &str,
    vibe: bool,
) -> Result<Option<String>, InstallMcpError> {
    use toml_edit::{Array, ArrayOfTables, Table, value};

    let malformed = || InstallMcpError::Malformed(path.to_owned(), "mcp_servers");
    let mut doc = std::str::from_utf8(bytes)
        .map_err(|_| malformed())?
        .parse::<DocumentMut>()
        .map_err(|e| InstallMcpError::Toml(path.to_owned(), e))?;
    let mut server = Table::new();
    server["command"] = value(atuin);
    server["args"] = value(Array::from_iter(["mcp"]));
    if vibe {
        let servers = doc.entry("mcp_servers").or_insert(Item::ArrayOfTables(ArrayOfTables::new()));
        if vibe_has_atuin(servers) {
            return Ok(None);
        }
        server["name"] = value("atuin");
        server["transport"] = value("stdio");
        if let Some(array) = servers.as_array_mut() {
            if !array.iter().all(toml_edit::Value::is_inline_table) {
                return Err(malformed());
            }
            array.push(server.into_inline_table());
        } else {
            servers.as_array_of_tables_mut().ok_or_else(malformed)?.push(server);
        }
    } else {
        let servers = doc
            .entry("mcp_servers")
            .or_insert(Item::Table(Table::new()))
            .as_table_like_mut()
            .ok_or_else(malformed)?;
        if let Some(existing) = servers.get("atuin") {
            if !existing.is_table_like() {
                return Err(InstallMcpError::Malformed(path.to_owned(), "mcp_servers.atuin"));
            }
            return Ok(None);
        }
        servers.insert("atuin", Item::Table(server));
    }
    Ok(Some(doc.to_string()))
}

fn hermes_registration(
    path: &Path,
    bytes: &[u8],
    atuin: &str,
) -> Result<Option<String>, InstallMcpError> {
    use yaml_rust2::YamlLoader;

    let malformed = || InstallMcpError::Malformed(path.to_owned(), "mcp_servers");
    let parse = |text: &str| {
        YamlLoader::load_from_str(text).map_err(|e| InstallMcpError::Yaml(path.to_owned(), e))
    };
    let raw = std::str::from_utf8(bytes).map_err(|_| malformed())?;
    let docs = parse(raw)?;
    let servers = docs.first().map(|doc| &doc["mcp_servers"]).filter(|v| !v.is_badvalue());
    if let Some(existing) = servers.map(|v| &v["atuin"]).filter(|v| !v.is_badvalue()) {
        if existing.as_hash().is_none() {
            return Err(InstallMcpError::Malformed(path.to_owned(), "mcp_servers.atuin"));
        }
        return Ok(None);
    }
    let env = atuin_exe::location_env(crate::env::vars_utf8());
    let server = json!({"command": atuin, "args": ["mcp"], "env": env});
    // Insert one mapping entry so that comments and unrelated YAML stay intact.
    let text = if servers.is_some() {
        let offset = raw
            .match_indices("mcp_servers:")
            .find(|(i, _)| *i == 0 || raw[..*i].ends_with('\n'))
            .ok_or_else(malformed)?
            .0;
        let (before, rest) = raw.split_at(offset);
        let after = &rest["mcp_servers:".len()..];
        let (head, tail) = after.split_once('\n').unwrap_or((after, ""));
        let indent = tail
            .lines()
            .find(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
            .map_or(2, |line| line.len() - line.trim_start().len());
        let flow = head.trim_start();
        if let Some(comment) = flow.strip_prefix("{}") {
            format!("{before}mcp_servers:{comment}\n  atuin: {server}\n{tail}")
        } else if let Some(entries) = flow.strip_prefix('{') {
            format!("{before}mcp_servers: {{atuin: {server}, {entries}\n{tail}")
        } else {
            format!("{before}mcp_servers:{head}\n{:indent$}atuin: {server}\n{tail}", "")
        }
    } else {
        format!("{raw}\nmcp_servers:\n  atuin: {server}\n")
    };
    let edited = parse(&text)?;
    if edited.len() != 1 || edited[0]["mcp_servers"]["atuin"]["command"].as_str() != Some(atuin) {
        return Err(malformed());
    }
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::env::mock::MockEnv;
    use crate::harnesstools::AnyHarness;

    #[rstest::fixture]
    fn agent_home() -> (tempfile::TempDir, MockEnv) {
        let dir = tempfile::tempdir().unwrap();
        let env = MockEnv::install();
        env.set("HOME", dir.path());
        (dir, env)
    }

    #[rstest]
    #[case("mcp_servers: {other: {command: keep}}\n")]
    #[case("mcp_servers: {}  # none yet\n")]
    #[case("# mine\nmcp_servers:\n    other:\n        command: keep\n")]
    #[case("model: o3\n")]
    fn hermes_registration_keeps_other_servers(#[case] config: &str) {
        let text = hermes_registration(Path::new("config.yaml"), config.as_bytes(), "/bin/atuin")
            .unwrap()
            .unwrap();
        let doc = &yaml_rust2::YamlLoader::load_from_str(&text).unwrap()[0];
        assert_eq!(doc["mcp_servers"]["atuin"]["command"].as_str(), Some("/bin/atuin"));
        if config.contains("other") {
            assert_eq!(doc["mcp_servers"]["other"]["command"].as_str(), Some("keep"));
        }
    }

    /// Hermes's default home is `%LOCALAPPDATA%\\hermes` on Windows (here unset, so under the home's
    /// `AppData\\Local`), `~/.hermes` elsewhere.
    const HERMES_CONFIG: &str = if cfg!(windows) {
        "AppData/Local/hermes/config.yaml"
    } else {
        ".hermes/config.yaml"
    };

    /// Autolith's MCP manifest is not written in this build, so setup leaves it alone.
    #[rstest]
    #[tokio::test]
    async fn autolith_mcp_install_reports_unsupported(
        agent_home: (tempfile::TempDir, MockEnv),
    ) {
        let _ = agent_home;
        let harness = AnyHarness::from_name("autolith").unwrap();
        assert!(!harness.has_mcp().await.unwrap());
        let err = harness.install_mcp().await.unwrap_err();
        assert!(matches!(err, InstallMcpError::Unsupported(_)), "{err}");
        assert!(!harness.uninstall_mcp().await.unwrap());
        assert!(!harness.has_mcp().await.unwrap());
    }

    /// A server atuin writes itself is found once registered, and not once unregistered.
    #[rstest]
    #[case("kiro")]
    #[case("opencode")]
    #[case("omp")]
    #[tokio::test]
    async fn a_server_atuin_writes_comes_out_as_it_went_in(
        agent_home: (tempfile::TempDir, MockEnv),
        #[case] name: &str,
    ) {
        let (_dir, _env) = agent_home;
        let harness = AnyHarness::from_name(name).unwrap();

        assert!(!harness.has_mcp().await.unwrap());
        harness.install_mcp().await.unwrap();
        assert!(harness.has_mcp().await.unwrap());
        assert!(harness.uninstall_mcp().await.unwrap());
        assert!(!harness.has_mcp().await.unwrap());
        assert!(!harness.uninstall_mcp().await.unwrap());
    }

    /// Unregistered from its file, atuin's server leaves the others there.
    #[rstest]
    #[case("copilot", ".copilot/mcp-config.json", "mcpServers")]
    #[case("pi", ".pi/agent/mcp.json", "mcpServers")]
    #[case("kiro", ".kiro/settings/mcp.json", "mcpServers")]
    #[case("antigravity", ".gemini/config/mcp_config.json", "mcpServers")]
    #[case("opencode", ".config/opencode/opencode.json", "mcp")]
    #[tokio::test]
    async fn unregistering_keeps_the_other_servers(
        agent_home: (tempfile::TempDir, MockEnv),
        #[case] name: &str,
        #[case] relative: &str,
        #[case] key: &str,
    ) {
        let (dir, _env) = agent_home;
        let path = dir.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let other = json!({"command": "other"});
        let config = json!({key: {"atuin": {"command": "atuin", "args": ["mcp"]}, "other": other}});
        std::fs::write(&path, config.to_string()).unwrap();
        let harness = AnyHarness::from_name(name).unwrap();

        assert!(harness.has_mcp().await.unwrap());
        assert!(harness.uninstall_mcp().await.unwrap());
        let left: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(left, json!({key: {"other": other}}));
    }

    /// Codex's and Grok's TOML keeps its comments and other servers.
    #[rstest]
    #[case("codex", ".codex/config.toml")]
    #[case("grok", ".grok/config.toml")]
    #[tokio::test]
    async fn unregistering_keeps_the_rest_of_a_toml_config(
        agent_home: (tempfile::TempDir, MockEnv),
        #[case] name: &str,
        #[case] relative: &str,
    ) {
        let (dir, _env) = agent_home;
        let path = dir.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let config = "# mine\nmodel = \"o3\"\n\n[mcp_servers.atuin]\ncommand = \"atuin\"\nargs = \
                      [\"mcp\"]\n\n[mcp_servers.other]\ncommand = \"other\"\n";
        std::fs::write(&path, config).unwrap();
        let harness = AnyHarness::from_name(name).unwrap();

        assert!(harness.has_mcp().await.unwrap());
        assert!(harness.uninstall_mcp().await.unwrap());
        let left = std::fs::read_to_string(&path).unwrap();
        assert_eq!(left, "# mine\nmodel = \"o3\"\n\n[mcp_servers.other]\ncommand = \"other\"\n");
        assert!(!harness.has_mcp().await.unwrap());
    }

    /// Without `hermes` to take its server out, Hermes's is left to the user, as atuin can't write
    /// its config back with its comments.
    #[rstest]
    #[tokio::test]
    async fn hermes_without_its_cli_is_unregistered_by_hand(
        agent_home: (tempfile::TempDir, MockEnv),
    ) {
        let (dir, _env) = agent_home;
        let path = dir.path().join(HERMES_CONFIG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "# mine\nmcp_servers:\n  atuin:\n    command: atuin\n").unwrap();
        let hermes = AnyHarness::from_name("hermes").unwrap();

        assert!(hermes.has_mcp().await.unwrap());
        let err = hermes.uninstall_mcp().await.unwrap_err();
        let by_hand = matches!(err, InstallMcpError::RemoveByHand {
            key: "mcp_servers.atuin",
            cause: HermesCliError::NotFound,
            ..
        });
        assert!(by_hand, "{err}");
    }

    #[rstest]
    #[case("amp", ".config/amp/settings.json")]
    #[case("antigravity", ".gemini/config/mcp_config.json")]
    #[case("autolith", ".config/autolith/mcp.sexp")]
    #[case("claude-code", ".claude.json")]
    #[case("codex", ".codex/config.toml")]
    #[case("copilot", ".copilot/mcp-config.json")]
    #[case("grok", ".grok/config.toml")]
    #[case("hermes", HERMES_CONFIG)]
    #[case("kiro", ".kiro/settings/mcp.json")]
    #[case("opencode", ".config/opencode/opencode.json")]
    #[case("pi", ".pi/agent/mcp.json")]
    #[case("omp", ".omp/agent/mcp.json")]
    #[case("vibe", ".vibe/config.toml")]
    fn detects_existing_config_files(
        agent_home: (tempfile::TempDir, MockEnv),
        #[case] name: &str,
        #[case] relative: &str,
    ) {
        let (dir, _env) = agent_home;
        let harness = AnyHarness::from_name(name).unwrap();
        let path = dir.path().join(relative);
        assert_eq!(harness.mcp_config_path(), path);
        assert!(!harness.has_mcp_config());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Detection needs a file, not just an agent directory.
        assert!(!harness.has_mcp_config());
        std::fs::write(&path, "").unwrap();
        assert!(harness.has_mcp_config());
    }

    #[rstest]
    #[case("amp", "XDG_CONFIG_HOME", "amp/settings.json")]
    #[case("autolith", "XDG_CONFIG_HOME", "autolith/mcp.sexp")]
    #[case("claude-code", "CLAUDE_CONFIG_DIR", ".claude.json")]
    #[case("codex", "CODEX_HOME", "config.toml")]
    #[case("copilot", "COPILOT_HOME", "mcp-config.json")]
    #[case("grok", "GROK_HOME", "config.toml")]
    #[case("hermes", "HERMES_HOME", "config.yaml")]
    #[case("kiro", "KIRO_HOME", "settings/mcp.json")]
    #[case("opencode", "XDG_CONFIG_HOME", "opencode/opencode.json")]
    #[case("pi", "PI_CODING_AGENT_DIR", "mcp.json")]
    #[case("omp", "PI_CODING_AGENT_DIR", "mcp.json")]
    #[case("vibe", "VIBE_HOME", "config.toml")]
    fn detection_respects_config_overrides(
        agent_home: (tempfile::TempDir, MockEnv),
        #[case] name: &str,
        #[case] variable: &str,
        #[case] relative: &str,
    ) {
        let (dir, env) = agent_home;
        let custom = dir.path().join("custom");
        env.set(variable, &custom);
        let harness = AnyHarness::from_name(name).unwrap();
        let path = custom.join(relative);
        assert_eq!(harness.mcp_config_path(), path);
        assert!(!harness.has_mcp_config());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
        assert!(harness.has_mcp_config());
    }

    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn opencode_keeps_a_linked_config_linked() {
        let dir = tempfile::tempdir().unwrap();
        let (target, link) = (dir.path().join("dotfiles.json"), dir.path().join("opencode.json"));
        std::fs::write(&target, "{}").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        install_opencode(&link, "/bin/atuin").await.unwrap();

        assert!(link.symlink_metadata().unwrap().is_symlink());
        let config: Value =
            serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(config["mcp"]["atuin"]["command"], json!(["/bin/atuin", "mcp"]));
    }

    /// The file `kiro-cli mcp add --scope global` writes, exactly.
    #[rstest]
    #[tokio::test]
    async fn kiro_gets_a_new_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = kiro_config_path(dir.path());

        install_kiro(&path, "/bin/atuin").await.unwrap();

        let config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            config,
            json!({"mcpServers": {"atuin": {"command": "/bin/atuin", "args": ["mcp"], "env": {}}}})
        );
    }

    #[rstest]
    #[tokio::test]
    async fn opencode_keeps_the_rest_of_its_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        std::fs::write(&path, r#"{"theme": "x", "mcp": {"other": {"type": "remote"}}}"#).unwrap();

        install_opencode(&path, "/bin/atuin").await.unwrap();
        install_opencode(&path, "/opt/atuin").await.unwrap();

        let config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            config,
            json!({
                "theme": "x",
                "mcp": {
                    "other": {"type": "remote"},
                    "atuin": {"type": "local", "command": ["/opt/atuin", "mcp"], "enabled": true},
                },
            })
        );
    }

    #[rstest]
    #[case::line_comment(
        "// comment\n{\"a\": 1}\n",
        json!({"a": 1})
    )]
    #[case::block_comment(
        "/* first\nsecond */ {\"a\": /* inline */ 2}",
        json!({"a": 2})
    )]
    #[case::trailing_commas(
        "{\"a\": [1, 2, ], \"b\": {\"c\": 3,},}",
        json!({"a": [1, 2], "b": {"c": 3}})
    )]
    #[case::comment_after_trailing_comma(
        "{\"a\": 1, // trailing\n}",
        json!({"a": 1})
    )]
    #[case::comment_tokens_inside_strings(
        r#"{"url": "https://example.com//x/*y*/", "esc": "a\"//b\\",}"#,
        json!({"url": "https://example.com//x/*y*/", "esc": "a\"//b\\"})
    )]
    fn parse_json_accepts_jsonc(#[case] raw: &str, #[case] expected: Value) {
        assert_eq!(parse_json(raw.as_bytes()).unwrap(), expected);
    }

    #[rstest]
    #[case::unterminated_block_comment("{\"a\": 1} /* unterminated")]
    #[case::double_comma("[1, , ]")]
    #[case::invalid_syntax("{not_json}")]
    fn parse_json_rejects_malformed_jsonc(#[case] raw: &str) {
        assert!(parse_json(raw.as_bytes()).is_err());
    }

    #[rstest]
    #[tokio::test]
    async fn opencode_jsonc_config_supports_install_check_and_uninstall() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        std::fs::write(
            &path,
            "// opencode config\n{\n  \"theme\": \"dark\",\n  // \"autoupdate\": false,\n  \
             /* keep this */\n  \"mcp\": {\n    \"other\": {\"type\": \"remote\", \"url\": \
             \"https://example.com//mcp\",}, // keep inline\n  },\n}\n",
        )
        .unwrap();

        assert!(!json_has_server(&path, "mcp").await.unwrap());
        install_opencode(&path, "/bin/atuin").await.unwrap();
        assert!(json_has_server(&path, "mcp").await.unwrap());

        // Comments survive install, update, and uninstall.
        let after_install = std::fs::read_to_string(&path).unwrap();
        assert!(after_install.contains("// opencode config"));
        assert!(after_install.contains("// \"autoupdate\": false,"));
        assert!(after_install.contains("/* keep this */"));
        assert!(after_install.contains("// keep inline"));
        assert_eq!(
            parse_json(after_install.as_bytes()).unwrap(),
            json!({
                "theme": "dark",
                "mcp": {
                    "other": {"type": "remote", "url": "https://example.com//mcp"},
                    "atuin": {"type": "local", "command": ["/bin/atuin", "mcp"], "enabled": true},
                },
            })
        );

        install_opencode(&path, "/opt/atuin").await.unwrap();
        let after_update = std::fs::read_to_string(&path).unwrap();
        assert!(after_update.contains("// opencode config"));
        assert!(after_update.contains("/* keep this */"));
        assert_eq!(
            parse_json(after_update.as_bytes()).unwrap()["mcp"]["atuin"]["command"],
            json!(["/opt/atuin", "mcp"])
        );

        assert!(remove_from_config(&path, "mcp").await.unwrap());
        assert!(!json_has_server(&path, "mcp").await.unwrap());
        let after_remove = std::fs::read_to_string(&path).unwrap();
        assert!(after_remove.contains("// opencode config"));
        assert!(after_remove.contains("// \"autoupdate\": false,"));
        assert!(after_remove.contains("/* keep this */"));
        assert!(after_remove.contains("// keep inline"));
        assert_eq!(
            parse_json(after_remove.as_bytes()).unwrap(),
            json!({
                "theme": "dark",
                "mcp": {
                    "other": {"type": "remote", "url": "https://example.com//mcp"},
                },
            })
        );
    }

    #[rstest]
    #[tokio::test]
    async fn opencode_jsonc_without_mcp_key_preserves_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        std::fs::write(&path, "{\n  // keep header\n  \"theme\": \"dark\" // keep inline\n}\n")
            .unwrap();

        install_opencode(&path, "/bin/atuin").await.unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("// keep header"));
        assert!(after.contains("// keep inline"));
        assert_eq!(
            parse_json(after.as_bytes()).unwrap(),
            json!({
                "theme": "dark",
                "mcp": {
                    "atuin": {"type": "local", "command": ["/bin/atuin", "mcp"], "enabled": true},
                },
            })
        );

        assert!(remove_from_config(&path, "mcp").await.unwrap());
        let after_remove = std::fs::read_to_string(&path).unwrap();
        assert!(after_remove.contains("// keep header"));
        assert!(after_remove.contains("// keep inline"));
        assert_eq!(
            parse_json(after_remove.as_bytes()).unwrap(),
            json!({"theme": "dark", "mcp": {}})
        );
    }

    #[rstest]
    #[tokio::test]
    async fn opencode_jsonc_with_duplicate_keys_updates_the_effective_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        std::fs::write(&path, "// config\n{\"mcp\": {}, \"mcp\": {}}\n").unwrap();

        install_opencode(&path, "/bin/atuin").await.unwrap();
        assert!(json_has_server(&path, "mcp").await.unwrap());
        let after_install = std::fs::read_to_string(&path).unwrap();
        assert!(after_install.contains("// config"));
        assert_eq!(
            parse_json(after_install.as_bytes()).unwrap()["mcp"]["atuin"]["command"],
            json!(["/bin/atuin", "mcp"])
        );

        std::fs::write(
            &path,
            "// dup atuin\n{\"mcp\": {\"atuin\": {\"type\": \"local\"}, \"atuin\": {\"type\": \
             \"local\"}}}\n",
        )
        .unwrap();
        assert!(remove_from_config(&path, "mcp").await.unwrap());
        assert!(!json_has_server(&path, "mcp").await.unwrap());
    }
}
