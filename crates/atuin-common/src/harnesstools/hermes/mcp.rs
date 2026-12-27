//! Registering atuin's MCP server with Hermes: `mcp_servers.atuin` in `<home>/config.yaml`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::cli::{HermesCli, HermesCliError};

/// The config Hermes reads its MCP servers from.
#[must_use]
pub fn config_path(home: &Path) -> PathBuf {
    home.join("config.yaml")
}

/// Register `atuin` (by absolute path) as the `atuin` server, replacing one already there, with
/// `hermes config set`. Hermes parses the value as a mapping and saves it with its own writer,
/// which keeps the rest of `config.yaml` and its comments (`set_config_value` in
/// `hermes_cli/config.py`, v0.23.0). Not `hermes mcp add`: it asks whether to enable the tools,
/// and gives up without a terminal. A running gateway picks the server up within about a minute.
///
/// `env` comes from [`location_env`](crate::atuin_exe::location_env) and goes in the server's
/// `env`. Hermes starts an MCP server from its gateway with only a few of the gateway's variables,
/// and never with an `ATUIN_` one. `_build_safe_env` in `tools/mcp_tool_config.py` passes `PATH`,
/// `HOME`, `XDG_*`, and a few others. Without the server's `env`, `atuin mcp` would read the
/// default config and data instead of the config and data of this shell.
pub async fn install(
    hermes: &impl HermesCli,
    atuin: &str,
    env: &BTreeMap<String, String>,
) -> Result<(), HermesCliError> {
    let server = json!({"command": atuin, "args": ["mcp"], "env": env}).to_string();
    hermes.run(&["config", "set", "mcp_servers.atuin", &server]).await
}

/// Take the `atuin` server out with `hermes config unset`, which writes `config.yaml` with the
/// same writer as `hermes config set`, keeping the rest of it and its comments
/// (`unset_config_value` in `hermes_cli/config.py`, main as of v0.23.2). Not `hermes mcp remove`:
/// it asks first, and saves the config another way.
pub async fn uninstall(hermes: &impl HermesCli) -> Result<(), HermesCliError> {
    hermes.run(&["config", "unset", "mcp_servers.atuin"]).await
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::Value;

    use super::super::cli::fake::FakeHermes;
    use super::*;

    #[rstest]
    #[tokio::test]
    async fn unsets_the_server_through_hermes() {
        let hermes = FakeHermes::default();
        uninstall(&hermes).await.unwrap();
        assert_eq!(hermes.ran(), ["config unset mcp_servers.atuin"]);
    }

    #[rstest]
    #[case::awkward_path(r#"/opt/Atuin's "bin": \atuin"#, BTreeMap::new())]
    #[case::with_env(
        "/opt/atuin/bin/atuin",
        BTreeMap::from([("ATUIN_CONFIG_DIR".to_owned(), "/srv/atuin/config".to_owned())])
    )]
    #[tokio::test]
    async fn sets_the_server_through_hermes(
        #[case] atuin: &str,
        #[case] env: BTreeMap<String, String>,
    ) {
        let hermes = FakeHermes::default();

        install(&hermes, atuin, &env).await.unwrap();

        let calls = hermes.calls();
        let [call] = calls.as_slice() else {
            panic!("{calls:?}")
        };
        let [config, set, key, value] = call.as_slice() else {
            panic!("{call:?}")
        };
        assert_eq!([config, set, key], ["config", "set", "mcp_servers.atuin"]);
        // JSON, which Hermes reads as YAML
        let value: Value = serde_json::from_str(value).unwrap();
        assert_eq!(value, json!({"command": atuin, "args": ["mcp"], "env": env}));
    }

    #[rstest]
    #[tokio::test]
    async fn a_missing_hermes_is_an_error() {
        assert!(matches!(
            install(&FakeHermes::missing(), "/opt/atuin", &BTreeMap::new()).await,
            Err(HermesCliError::NotFound)
        ));
    }
}
