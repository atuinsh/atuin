#![forbid(unsafe_code)]

#[cfg(panic = "abort")]
compile_error!(
    "atuin-server must unwind, or a panic in one request ends the server for everyone. Set \
     `CARGO_PROFILE_<PROFILE>_PANIC=unwind`, for example `CARGO_PROFILE_DIST_PANIC=unwind`."
);

use std::net::SocketAddr;

use atuin_common::cli_reference::CommandReference;
use atuin_common::userio::log::{SINK, UserFilterExt as _, UserLayer};
use atuin_server::admin::AdminCmd;
use atuin_server::{Settings, example_config, launch, launch_metrics_server};
use clap::{CommandFactory, Parser};
use eyre::{Context, Result};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, fmt};

/// musl's own `malloc` is slow, mostly when several threads allocate.
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[derive(Parser, Debug)]
#[clap(name = "atuin-server", about = "Atuin sync server", version, infer_subcommands = true)]
enum Cmd {
    /// Start the server
    Start {
        /// The host address to bind
        #[clap(long)]
        host: Option<String>,

        /// The port to bind
        #[clap(long, short)]
        port: Option<u16>,
    },

    /// Print server example configuration
    DefaultConfig,

    /// Manage the server by hand
    #[clap(subcommand)]
    Admin(AdminCmd),

    // Plumbing: `web/apps/docs/scripts/gen-reference.ts` renders the docs site's reference from its output.
    #[clap(hide = true)]
    GenReference,
}

/// What the docs site's reference is rendered from: the command tree and `server.toml`'s schema.
#[derive(serde::Serialize)]
struct Reference {
    cli: CommandReference,
    config: serde_json::Value,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cmd = Cmd::parse();

    // Warnings show without RUST_LOG, since that is how loading the settings reports what it
    // ignored. Messages for the operator, such as what an admin command did, show on the sink.
    let filter = EnvFilter::builder()
        .with_default_directive(LevelFilter::WARN.into())
        .from_env_lossy()
        .without_user_messages();
    tracing_subscriber::registry()
        .with(fmt::layer().with_filter(filter))
        .with(UserLayer::new(&SINK))
        .init();

    tracing::trace!(command = ?cmd, "server command");

    match cmd {
        Cmd::Start { host, port } => {
            let settings = Settings::new().wrap_err("could not load server settings")?;
            let host = host.as_ref().unwrap_or(&settings.host).clone();
            let port = port.unwrap_or(settings.port);
            let addr = SocketAddr::new(host.parse()?, port);

            if settings.metrics.enable {
                tokio::spawn(launch_metrics_server(
                    settings.metrics.host.clone(),
                    settings.metrics.port,
                ));
            }

            launch(settings, addr).await
        }
        Cmd::DefaultConfig => {
            println!("{}", example_config());
            Ok(())
        }
        Cmd::Admin(cmd) => {
            let settings = Settings::new().wrap_err("could not load server settings")?;
            cmd.run(&settings.db_settings).await
        }
        Cmd::GenReference => {
            let reference = Reference {
                cli: CommandReference::new(Cmd::command()),
                config: Settings::config_schema()?,
            };
            serde_json::to_writer_pretty(std::io::stdout().lock(), &reference)?;
            Ok(())
        }
    }
}
