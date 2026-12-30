use std::process::Command;
use std::str::FromStr;
use std::time::Duration;

use atuin_client::database::Sqlite;
use atuin_client::meta::MetaStore;
use atuin_client::settings::{DbLocation, Settings, SyncMode};
use atuin_common::path::{AbsPathBuf, PathExt};
use atuin_common::shell::{Shell, shell_name};
use atuin_common::string::NonEmptyOrExt as _;
use atuin_common::{env, userio};
use colored::Colorize;
use eyre::Result;
use serde::Serialize;
use sysinfo::{Disks, System, get_current_pid};
use tracing::instrument;

#[derive(Debug, Serialize)]
struct ShellInfo {
    pub name: String,

    // best-effort, not supported on all OSes
    pub default: String,

    // Detect some shell plugins that the user has installed.
    // I'm just going to start with preexec/blesh
    pub plugins: Vec<String>,

    // The preexec framework used in the current session, if Atuin is loaded.
    pub preexec: Option<String>,
}

impl ShellInfo {
    // HACK ALERT!
    // Many of the shell vars we need to detect are not exported :(
    // So, we're going to run a interactive session and directly check the
    // variable.  There's a chance this won't work, so it should not be fatal.
    //
    // Every shell we support handles `shell -ic 'command'`
    #[must_use]
    fn shellvar_exists(shell: &str, var: &str) -> bool {
        let cmd = Command::new(shell)
            .args(["-ic", format!("[ -z ${var} ] || echo ATUIN_DOCTOR_ENV_FOUND").as_str()])
            .output()
            .map_or(String::new(), |v| {
                let out = v.stdout;
                String::from_utf8(out).unwrap_or_default()
            });

        cmd.contains("ATUIN_DOCTOR_ENV_FOUND")
    }

    fn detect_preexec_framework(shell: &str) -> Option<String> {
        if env::var("ATUIN_SESSION").ok().is_none() {
            None
        } else if shell.starts_with("bash") || shell == "sh" {
            env::var("ATUIN_PREEXEC_BACKEND").ok().filter(|value| !value.is_empty()).and_then(
                |atuin_preexec_backend| {
                    atuin_preexec_backend.rfind(':').and_then(|pos_colon| {
                        u32::from_str(&atuin_preexec_backend[..pos_colon])
                            .is_ok_and(|preexec_shlvl| {
                                env::var("SHLVL")
                                    .ok()
                                    .and_then(|shlvl| u32::from_str(&shlvl).ok())
                                    .is_some_and(|shlvl| shlvl == preexec_shlvl)
                            })
                            .then(|| atuin_preexec_backend[pos_colon + 1..].to_string())
                    })
                },
            )
        } else {
            Some("built-in".to_string())
        }
    }

    fn validate_plugin_blesh(
        _shell: &str,
        shell_process: &sysinfo::Process,
        ble_session_id: &str,
    ) -> Option<String> {
        ble_session_id
            .split('/')
            .nth(1)
            .and_then(|field| u32::from_str(field).ok())
            .filter(|&blesh_pid| blesh_pid == shell_process.pid().as_u32())
            .map(|_| "blesh".to_string())
    }

    #[must_use]
    pub fn plugins(shell: &str, shell_process: &sysinfo::Process) -> Vec<String> {
        // consider a different detection approach if there are plugins
        // that don't set shell vars

        enum PluginShellType {
            Any,
            Bash,

            // Note: these are currently unused
            #[allow(dead_code)]
            Zsh,
            #[allow(dead_code)]
            Fish,
            #[allow(dead_code)]
            Nushell,
            #[allow(dead_code)]
            Xonsh,
        }

        enum PluginProbeType {
            EnvironmentVariable(&'static str),
            InteractiveShellVariable(&'static str),
        }

        type PluginValidator = fn(&str, &sysinfo::Process, &str) -> Option<String>;

        let plugin_list: [(&str, PluginShellType, PluginProbeType, Option<PluginValidator>); 3] = [
            (
                "atuin",
                PluginShellType::Any,
                PluginProbeType::EnvironmentVariable("ATUIN_SESSION"),
                None,
            ),
            (
                "blesh",
                PluginShellType::Bash,
                PluginProbeType::EnvironmentVariable("BLE_SESSION_ID"),
                Some(Self::validate_plugin_blesh),
            ),
            (
                "bash-preexec",
                PluginShellType::Bash,
                PluginProbeType::InteractiveShellVariable("bash_preexec_imported"),
                None,
            ),
        ];

        plugin_list
            .into_iter()
            .filter(|(_, shell_type, _, _)| match shell_type {
                PluginShellType::Any => true,
                PluginShellType::Bash => shell.starts_with("bash") || shell == "sh",
                PluginShellType::Zsh => shell.starts_with("zsh"),
                PluginShellType::Fish => shell.starts_with("fish"),
                PluginShellType::Nushell => shell.starts_with("nu"),
                PluginShellType::Xonsh => shell.starts_with("xonsh"),
            })
            .filter_map(|(plugin, _, probe_type, validator)| -> Option<String> {
                match probe_type {
                    PluginProbeType::EnvironmentVariable(env) => {
                        env::var(env).ok().filter(|value| !value.is_empty())
                    }
                    PluginProbeType::InteractiveShellVariable(shellvar) => {
                        ShellInfo::shellvar_exists(shell, shellvar).then_some(String::default())
                    }
                }
                .and_then(|value| {
                    validator.map_or_else(
                        || Some(plugin.to_string()),
                        |validator| validator(shell, shell_process, &value),
                    )
                })
            })
            .collect()
    }

    fn unknown() -> Self {
        let name = Shell::Unknown.to_string();
        let default = Shell::default_shell().unwrap_or(Shell::Unknown).to_string();
        let preexec = Self::detect_preexec_framework(name.as_str());

        Self {
            name,
            default,
            plugins: Vec::new(),
            preexec,
        }
    }

    pub fn new() -> Self {
        // TODO: rework to use atuin_common::Shell

        let Ok(sys) = System::new_all() else {
            return Self::unknown();
        };

        let Some(process) = get_current_pid().ok().and_then(|pid| sys.process(pid)) else {
            return Self::unknown();
        };

        let Some(parent) = process.parent().and_then(|pid| sys.process(pid)) else {
            return Self::unknown();
        };

        let name = shell_name(Some(parent));

        let plugins = ShellInfo::plugins(name.as_str(), parent);

        let default = Shell::default_shell().unwrap_or(Shell::Unknown).to_string();

        let preexec = Self::detect_preexec_framework(name.as_str());

        Self {
            name,
            default,
            plugins,
            preexec,
        }
    }
}

#[derive(Debug, Serialize)]
struct DiskInfo {
    pub name: String,
    pub filesystem: String,
}

#[derive(Debug, Serialize)]
struct SystemInfo {
    pub os: String,

    pub arch: String,

    pub version: String,
    pub disks: Vec<DiskInfo>,
}

impl SystemInfo {
    pub fn new() -> Self {
        let disks = Disks::new_with_refreshed_list();
        let disks = disks
            .iter()
            .flat_map(|disks| disks.iter())
            .map(|d| DiskInfo {
                name: d.name().to_os_string().into_string().unwrap(),
                filesystem: d.file_system().to_os_string().into_string().unwrap(),
            })
            .collect();

        Self {
            os: System::name().unwrap_or_else(|_| "unknown".to_string()),
            arch: System::cpu_arch().nonempty_or_else(|| "unknown".into()),
            version: System::os_version().unwrap_or_else(|_| "unknown".to_string()),
            disks,
        }
    }
}

/// Describes how the configured sync target is authenticated.
// This reads the raw token state instead of calling `resolve_sync_auth()`, which has side effects
// (token migration cleanup) that a diagnostic command should not trigger.
async fn auth_state(is_hub_sync: bool, meta: Option<&MetaStore>) -> &'static str {
    let has_hub_token = match meta {
        Some(m) => m
            .hub_session_token()
            .await
            .ok()
            .flatten()
            .is_some_and(|t| atuin_client::meta::is_hub_token(&t)),
        None => false,
    };
    let has_cli_token = match meta {
        Some(m) => m.session_token().await.ok().flatten().is_some(),
        None => false,
    };

    match (is_hub_sync, has_hub_token, has_cli_token) {
        (true, true, _) => "Hub (authenticated)",
        (true, false, true) => "Hub (legacy token \u{2014} run 'atuin login' to upgrade)",
        (false, _, true) => "Self-hosted (authenticated)",
        _ => "Not authenticated",
    }
}

#[derive(Debug, Serialize)]
struct SyncInfo {
    pub auth_state: String,
    pub auto_sync: bool,
    pub mode: SyncMode,

    pub last_sync: String,
}

impl SyncInfo {
    pub async fn new(settings: &Settings) -> Self {
        let meta = settings.meta_store().await.ok();
        let auth_state = auth_state(settings.is_hub_sync(), meta).await.into();

        Self {
            auth_state,
            auto_sync: settings.auto_sync,
            mode: settings.sync.mode,
            last_sync: settings
                .last_sync()
                .await
                .map_or_else(|_| "no last sync".to_string(), |v| v.to_string()),
        }
    }
}

#[derive(Debug)]
struct SettingPaths {
    db: DbLocation,
    record_store: DbLocation,
    key: AbsPathBuf,
}

impl SettingPaths {
    pub fn new(settings: &Settings) -> Self {
        Self {
            db: settings.db_path.clone(),
            record_store: settings.record_store_path.clone(),
            key: settings.key_path.clone(),
        }
    }

    pub fn verify(&self) {
        let paths = [
            ("ATUIN_DB_PATH", self.db.file()),
            ("ATUIN_RECORD_STORE", self.record_store.file()),
            ("ATUIN_KEY", Some(self.key.as_abs_path())),
        ];

        for (path_env_var, path) in paths {
            let Some(path) = path else {
                continue;
            };
            if path.as_path().is_dangling_symlink() {
                userio::log::warn!(
                    "doctor-broken-symlink",
                    path = path.display().to_string(),
                    env_var = path_env_var
                );
            }
        }
    }
}

/// The Cargo features that this build of Atuin was compiled with, such as `ai` or `sync`.
#[derive(Debug, Serialize)]
#[serde(transparent)]
struct BuildFeatures(Vec<&'static str>);

impl BuildFeatures {
    /// The features in manifest order, without `default`.
    fn enabled() -> Self {
        Self(env!("ATUIN_FEATURES").split(',').filter(|name| !name.is_empty()).collect())
    }
}

#[derive(Debug, Serialize)]
struct AtuinInfo {
    pub version: String,
    pub commit: String,
    pub features: BuildFeatures,

    /// Whether the main Atuin sync server is in use
    /// I'm just calling it Atuin Cloud for lack of a better name atm
    pub sync: Option<SyncInfo>,

    pub sqlite_version: String,

    #[serde(skip)] // probably unnecessary to expose this
    pub setting_paths: SettingPaths,

    pub daemon_enabled: bool,
}

impl AtuinInfo {
    pub async fn new(settings: &Settings) -> Self {
        let logged_in = settings.logged_in().await.unwrap_or(false);

        let sync = if logged_in {
            Some(SyncInfo::new(settings).await)
        } else {
            None
        };

        let sqlite_version = match Sqlite::in_memory(Duration::from_millis(100)).await {
            Ok(db) => {
                db.sqlite_version().await.map_or_else(|_| "unknown".to_string(), |v| v.to_string())
            }
            Err(_) => "error".to_string(),
        };

        Self {
            version: crate::VERSION.to_string(),
            commit: crate::SHA.to_string(),
            features: BuildFeatures::enabled(),
            sync,
            sqlite_version,
            setting_paths: SettingPaths::new(settings),
            daemon_enabled: cfg!(feature = "daemon") && settings.daemon.enabled,
        }
    }
}

#[derive(Debug, Serialize)]
struct DoctorDump<'a> {
    pub atuin: AtuinInfo,
    pub shell: ShellInfo,
    pub system: SystemInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_capture: Option<super::desktop_capture::Report<'a>>,
}

impl<'a> DoctorDump<'a> {
    pub async fn new(settings: &'a Settings) -> Self {
        let (atuin, desktop_capture) =
            tokio::join!(AtuinInfo::new(settings), super::desktop_capture::report(settings));
        Self {
            atuin,
            shell: ShellInfo::new(),
            system: SystemInfo::new(),
            desktop_capture,
        }
    }
}

fn checks(info: &DoctorDump<'_>, settings: &Settings) {
    println!(); // spacing
    //
    if cfg!(target_os = "openbsd") {
        userio::log::warn!("doctor-openbsd");
    }

    // ZFS: https://github.com/atuinsh/atuin/issues/952
    if info.system.disks.iter().any(|d| d.filesystem == "zfs") {
        userio::log::warn!("doctor-zfs");
    }

    info.atuin.setting_paths.verify();

    if let Some(explanation) =
        info.desktop_capture.as_ref().and_then(super::desktop_capture::Report::conflict)
    {
        userio::log::warn!("doctor-desktop-capture-conflict", explanation = explanation);
    }
    super::config::warn_about_unknown_keys();

    if let Some(legacy) = atuin_common::dirs::shadowed_legacy_config() {
        let active = atuin_common::dirs::config_path("config.toml");
        userio::log::warn!(
            "doctor-shadowed-config",
            legacy = legacy.display().to_string(),
            active = active.display().to_string()
        );
    }
    if let Some(legacy) = atuin_common::dirs::shadowed_legacy_data_dir(&settings.data_dir) {
        userio::log::warn!(
            "doctor-shadowed-data-dir",
            legacy = legacy.display().to_string(),
            active = settings.data_dir.display().to_string()
        );
    }

    // Shell
    if info.shell.name == "bash" {
        if !info.shell.plugins.iter().any(|p| p == "blesh" || p == "bash-preexec") {
            userio::log::warn!(
                "doctor-bash-plugin",
                url = atuin_common::docs::url("guide/installation/#installing-the-shell-plugin")
            );
        }

        if info.shell.plugins.iter().any(|plugin| plugin == "atuin")
            && info.shell.plugins.iter().any(|plugin| plugin == "blesh")
            && info.shell.preexec.as_ref().is_some_and(|val| val == "none")
        {
            userio::log::warn!("doctor-blesh-integration");
        }
    }
}

#[instrument(level = "trace", skip_all, err(level = "debug"))]
pub async fn run(settings: &Settings) -> Result<()> {
    println!("{}", "Atuin Doctor".bold());
    println!("Checking for diagnostics");
    let dump = DoctorDump::new(settings).await;

    checks(&dump, settings);

    let dump = serde_json::to_string_pretty(&dump)?;

    println!("\nPlease include the output below with any bug reports or issues\n");
    println!("{dump}");

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use atuin_client::meta::MetaStore;
    use rstest::rstest;
    use secrecy::SecretString;

    use super::{BuildFeatures, auth_state};

    const LEGACY: &str = "Hub (legacy token \u{2014} run 'atuin login' to upgrade)";

    #[rstest]
    #[case::self_hosted(false, false, true, "Self-hosted (authenticated)")]
    #[case::self_hosted_with_leftover_hub_token(false, true, true, "Self-hosted (authenticated)")]
    #[case::self_hosted_with_only_a_hub_token(false, true, false, "Not authenticated")]
    #[case::self_hosted_logged_out(false, false, false, "Not authenticated")]
    #[case::hub(true, true, false, "Hub (authenticated)")]
    #[case::hub_with_both_tokens(true, true, true, "Hub (authenticated)")]
    #[case::hub_with_only_a_legacy_token(true, false, true, LEGACY)]
    #[case::hub_logged_out(true, false, false, "Not authenticated")]
    #[tokio::test]
    async fn auth_state_follows_the_sync_target(
        #[case] is_hub_sync: bool,
        #[case] hub_token: bool,
        #[case] cli_token: bool,
        #[case] expected: &str,
    ) {
        let meta = MetaStore::in_memory(Duration::from_secs(1)).await.unwrap();
        if hub_token {
            meta.save_hub_session(&SecretString::from("atapi_test"), None).await.unwrap();
        }
        if cli_token {
            meta.save_session(&SecretString::from("test-session")).await.unwrap();
        }

        assert_eq!(auth_state(is_hub_sync, Some(&meta)).await, expected);
    }

    #[rstest]
    #[case::plain_name("client", cfg!(feature = "client"))]
    #[case::dashed_name("pty-proxy", cfg!(feature = "pty-proxy"))]
    #[case::off_by_default("vendored-tls", cfg!(feature = "vendored-tls"))]
    #[case::not_a_feature("default", false)]
    #[case::optional_dependency("atuin-client", false)]
    fn lists_a_feature_when_this_build_has_it(#[case] name: &str, #[case] expected: bool) {
        assert_eq!(BuildFeatures::enabled().0.contains(&name), expected);
    }
}
