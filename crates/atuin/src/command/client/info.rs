use atuin_client::settings::Settings;
use atuin_common::userio;

use crate::{SHA, VERSION};

pub async fn run(settings: &Settings) {
    let config_file = atuin_common::dirs::config_path("config.toml");
    let server_config = atuin_common::dirs::config_path("server.toml");

    let env_vars = std::fmt::from_fn(|f| {
        writeln!(f, "Env Vars:")?;
        for name in ["ATUIN_HOME", "ATUIN_CONFIG_DIR"] {
            writeln!(f, "{name} = {}", fmt_env(name))?;
        }
        Ok(())
    });

    let host_id_result = settings.host_id().await;
    let host_id = std::fmt::from_fn(|f| match &host_id_result {
        Ok(id) => write!(f, "{}", id.0.as_simple()),
        Err(err) => write!(f, "unknown ({err})"),
    });

    println!(
        "Config files:\nclient config: {:?}\nserver config: {:?}\nstore path: {}\nkey path: \
         {}\nmeta db path: {}\n\n{env_vars}\nVersion info:\nversion: {VERSION}\ncommit:  \
         {SHA}\n\nHost info:\nhost id: {host_id}",
        config_file.to_string_lossy(),
        server_config.to_string_lossy(),
        settings.store_path().display(),
        settings.key_path.display(),
        settings.meta.db_path.display(),
    );

    if let Some(legacy) = atuin_common::dirs::shadowed_legacy_config() {
        userio::log::warn!(
            "info-shadowed-config",
            legacy = legacy.display().to_string(),
            active = config_file.display().to_string()
        );
    }
    if let Some(legacy) = atuin_common::dirs::shadowed_legacy_data_dir(&settings.data_dir) {
        userio::log::warn!(
            "info-shadowed-data-dir",
            legacy = legacy.display().to_string(),
            active = settings.data_dir.display().to_string()
        );
    }
}

fn fmt_env(name: &str) -> impl std::fmt::Display {
    std::fmt::from_fn(move |f| {
        if let Some(value) = atuin_common::env::var_os(name) {
            #[expect(clippy::unnecessary_debug_formatting, reason = "escaping/quoting is desired")]
            (write!(f, "{value:?}"))
        } else {
            f.write_str("None")
        }
    })
}
