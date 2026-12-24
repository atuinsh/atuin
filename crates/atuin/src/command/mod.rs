use atuin_common::logs::LogConfig;
use clap::Subcommand;
use clap_couture::Couture;
use eyre::Result;

use crate::i18n::fl;

#[cfg(feature = "client")]
mod client;

mod contributors;

mod gen_completions;

#[cfg(feature = "client")]
mod gen_reference;

mod external;

#[derive(Subcommand, Couture)]
#[command(infer_subcommands = true)]
#[couture(categories = {
    "ai" = { title = fl!("cli-category-ai") },
    "sync" = {
        title = fl!("cli-category-sync"),
        description = fl!("cli-category-sync-description"),
    },
    "data" = {
        title = fl!("cli-category-data"),
        description = fl!("cli-category-data-description"),
    },
    "setup" = {
        title = fl!("cli-category-setup"),
        description = fl!("cli-category-setup-description"),
    },
    "advanced" = { title = fl!("cli-category-advanced") },
})]
#[allow(clippy::large_enum_variant)]
pub enum AtuinCmd {
    #[cfg(feature = "client")]
    #[command(flatten)]
    Client(client::Cmd),

    #[cfg(feature = "pty-proxy")]
    #[command(alias = "hex", about = fl!("cmd-pty-proxy"))]
    #[couture(category = "advanced")]
    PtyProxy(atuin_pty_proxy::PtyProxy),

    // Plumbing: every shell init calls `atuin uuid` to seed ATUIN_SESSION; not for interactive use.
    #[command(hide = true, about = fl!("cmd-uuid"))]
    Uuid,

    // Plumbing: `web/apps/docs/scripts/gen-reference.ts` renders the docs site's reference from its output.
    #[cfg(feature = "client")]
    #[command(hide = true)]
    GenReference,

    // Plumbing: `atuin wrapped` runs atuin itself with this to play the shader film.
    #[cfg(feature = "wrapped-gfx")]
    #[command(hide = true)]
    WrappedGfx(atuin_wrapped_gfx::Sidecar),

    #[command(about = fl!("cmd-contributors"))]
    #[couture(category = "advanced")]
    Contributors,

    #[command(about = fl!("cmd-gen-completions"))]
    #[couture(category = "setup")]
    GenCompletions(gen_completions::Cmd),

    #[command(external_subcommand)]
    External(Vec<String>),
}

impl AtuinCmd {
    pub fn run(self) -> Result<()> {
        // Before we potentially open/create files: do not allow any access to any other user.
        #[cfg(unix)]
        atuin_common::os::umask::Umask::OWNER_ONLY.install();

        let _log_guard = match &self {
            #[cfg(feature = "client")]
            Self::Client(_) => None,
            // The side-car's stderr is the terminal it draws on; it logs to ATUIN_WRAPPED_GFX_LOG.
            #[cfg(feature = "wrapped-gfx")]
            Self::WrappedGfx(_) => None,
            _ => Some(crate::logs::LogCtx::try_enable("atuin", &LogConfig::stderr_only())?),
        };

        match self {
            #[cfg(feature = "client")]
            Self::Client(client) => client.run(),

            #[cfg(all(feature = "pty-proxy", unix))]
            Self::PtyProxy(proxy) => {
                run_pty_proxy(proxy);
                Ok(())
            }

            #[cfg(all(feature = "pty-proxy", not(unix)))]
            Self::PtyProxy(_) => {
                eprintln!("atuin pty-proxy currently supports unix platforms");
                std::process::exit(1);
            }

            #[cfg(feature = "wrapped-gfx")]
            Self::WrappedGfx(sidecar) => std::process::exit(i32::from(sidecar.run())),

            Self::Contributors => {
                contributors::run();
                Ok(())
            }
            Self::Uuid => {
                println!("{}", atuin_common::utils::uuid_v7().as_simple());
                Ok(())
            }
            Self::GenCompletions(gen_completions) => gen_completions.run(),
            #[cfg(feature = "client")]
            Self::GenReference => gen_reference::run(),
            Self::External(args) => external::run(&args),
        }
    }
}

#[cfg(all(feature = "pty-proxy", unix))]
fn run_pty_proxy(proxy: atuin_pty_proxy::PtyProxy) {
    #[cfg(feature = "daemon")]
    proxy.run(semantic_command_capture_config);

    #[cfg(not(feature = "daemon"))]
    proxy.run(|| None);
}

/// Capture command output and forward it to the daemon.
///
/// Called on the proxy's runtime: the forwarder is a task there, not a thread of its own.
#[cfg(all(feature = "daemon", feature = "pty-proxy", unix))]
fn semantic_command_capture_config() -> Option<atuin_pty_proxy::CaptureConfig> {
    use std::borrow::Cow;
    use std::sync::Arc;

    if is_truthy_env("ATUIN_TERMINAL") {
        return None;
    }

    let settings = atuin_client::settings::Settings::new().ok()?;
    let max_output_bytes =
        usize::try_from(settings.output.limits()?.max_output_size.as_u64()).unwrap_or(usize::MAX);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(
        atuin_client::history::HistoryId,
        atuin_pty_proxy::CommandCapture,
    )>(128);

    tokio::spawn(async move {
        // The daemon may start after this terminal does, so the first output opens the connection.
        let mut client = None;

        let redactor = Arc::new(settings.security.redactor(settings.builtin_secrets()));
        while let Some((history_id, capture)) = rx.recv().await {
            // Output can carry credentials the command line never showed, e.g. `cat .env`.
            // Swap the string only when something was actually taken out, so that clean
            // output -- nearly all of it -- reaches the daemon without being copied. Output
            // that can't be redacted quickly is not kept at all. Redacting is CPU-bound for up
            // to REDACT_BUDGET, so it stays off the proxy's I/O thread.
            let redactor = Arc::clone(&redactor);
            let redacted = tokio::task::spawn_blocking(move || {
                let redact = |output: &mut String| match redactor
                    .redact_within(output, atuin_common::secrets::redact_budget_for(output.len()))
                {
                    Some(Cow::Borrowed(_)) => true,
                    Some(Cow::Owned(redacted)) => {
                        *output = redacted;
                        true
                    }
                    None => false,
                };

                let mut capture = capture;
                (redact(&mut capture.output_start)
                    && capture.output_end.as_mut().is_none_or(redact))
                .then_some(capture)
            })
            .await;
            let capture = match redacted {
                Ok(Some(capture)) => capture,
                Ok(None) => {
                    tracing::debug!(%history_id, "output took too long to redact; dropping it");
                    continue;
                }
                Err(err) => {
                    tracing::debug!(%history_id, ?err, "could not redact output; dropping it");
                    continue;
                }
            };

            if client.is_none() {
                client = atuin_daemon::HistoryClient::from_settings(&settings).await.ok();
            }
            let Some(client) = &mut client else {
                tracing::debug!(%history_id, "could not reach the daemon; dropping command output");
                continue;
            };
            if let Err(err) = client
                .register_command_output(
                    history_id,
                    capture.output_start,
                    capture.output_end,
                    capture.output_observed_bytes,
                    capture.terminal_width,
                    capture.terminal_height,
                )
                .await
            {
                tracing::debug!(%history_id, ?err, "could not record command output; dropping it");
            }
        }
    });

    let sink: atuin_pty_proxy::CommandCaptureSink = Box::new(move |history_id, capture| {
        let _ = tx.try_send((history_id, capture));
    });

    Some(atuin_pty_proxy::CaptureConfig {
        sink,
        max_output_bytes,
    })
}

#[cfg(all(feature = "daemon", feature = "pty-proxy", unix))]
#[inline]
fn is_truthy_env(name: &str) -> bool {
    atuin_common::env::var(name)
        .ok()
        .as_ref()
        .is_some_and(|value| !value.trim().is_empty() && value.trim() != "false")
}
