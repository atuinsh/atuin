//! `atuin interrupt status|on|off` — runtime status and kill-switch control for
//! daemon-native Atuin Interrupt.

use std::sync::Arc;

use atuin_client::settings::Settings;
use atuin_daemon::InterruptClient;
use atuin_daemon::grpc::ai::interrupt::pb::ControlAction;
use atuin_daemon::service::ActiveService;
use clap::Subcommand;
use eyre::{Context as _, Result};
use serde_json::json;

#[derive(Subcommand, Debug)]
#[command(infer_subcommands = true)]
pub enum Cmd {
    /// Show Atuin Interrupt status, active sessions, and evaluation counters
    Status {
        /// Inspect a single session ID instead of all sessions
        #[arg(long)]
        session: Option<String>,

        /// Output status as JSON
        #[arg(long)]
        json: bool,
    },

    /// Turn background interrupts ON at runtime (globally or for one session)
    On {
        /// Restrict to a single session ID
        #[arg(long)]
        session: Option<String>,
    },

    /// Instant kill switch: turn background interrupts OFF and clear pending deliveries
    Off {
        /// Restrict to a single session ID
        #[arg(long)]
        session: Option<String>,
    },
}

impl Cmd {
    pub async fn run(self, settings: &Arc<Settings>) -> Result<()> {
        let (action, session, as_json) = match self {
            Self::Status { session, json } => (ControlAction::Status, session, json),
            Self::On { session } => (ControlAction::On, session, false),
            Self::Off { session } => (ControlAction::Off, session, false),
        };

        // Ensure the daemon is running when autostart is enabled; otherwise connect to an
        // already-running daemon so `atuin interrupt off` never spawns a brand-new daemon.
        let mut client = match action {
            ControlAction::Off | ControlAction::Unspecified => {
                InterruptClient::from_settings(settings)
                    .await
                    .wrap_err("could not connect to the atuin daemon (is it running?)")?
            }
            ControlAction::Status | ControlAction::On => {
                if settings.daemon.autostart {
                    let _ = ActiveService::ready(settings).await;
                }
                InterruptClient::from_settings(settings).await.wrap_err(
                    "could not connect to the atuin daemon; start it with `atuin daemon start`",
                )?
            }
        };

        let reply = client
            .control(action, session)
            .await
            .wrap_err("daemon interrupt control RPC failed")?;

        if as_json {
            let payload = json!({
                "enabled": reply.enabled,
                "configEnabled": settings.interrupt.enabled,
                "activeSessions": reply.active_sessions,
                "atuinMode": reply.atuin_mode,
                "orgSlugs": reply.org_slugs,
                "judgeBackend": reply.judge_backend,
                "text": reply.text,
                "metrics": reply.metrics.map(|m| json!({
                    "evaluationsRun": m.evaluations_run,
                    "retrieveLatencyMs": m.retrieve_latency_ms,
                    "judgeCalls": m.judge_calls,
                    "judgeSkipped": m.judge_skipped,
                    "judgeLatencyMs": m.judge_latency_ms,
                    "judgeInputTokens": m.judge_input_tokens,
                    "judgeCacheReadTokens": m.judge_cache_read_tokens,
                    "judgeOutputTokens": m.judge_output_tokens,
                    "judgeCostUsd": m.judge_cost_usd,
                    "toastsDelivered": m.toasts_delivered,
                    "interruptsDelivered": m.interrupts_delivered,
                    "deliveredThreadIds": m.delivered_thread_ids,
                })),
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            return Ok(());
        }

        println!("{}", reply.text);
        if !settings.interrupt.enabled
            && matches!(action, ControlAction::Status | ControlAction::On)
        {
            println!(
                "\nNote: `interrupt.enabled` is false in config.toml. Enable it with `atuin \
                 config set interrupt.enabled true` to activate harness hooks."
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use rstest::rstest;

    use crate::Atuin;
    use crate::command::{AtuinCmd, client};

    #[rstest]
    #[case::status(&["atuin", "interrupt", "status"])]
    #[case::status_json(&["atuin", "interrupt", "status", "--json", "--session", "s1"])]
    #[case::on(&["atuin", "interrupt", "on"])]
    #[case::on_session(&["atuin", "interrupt", "on", "--session", "s1"])]
    #[case::off(&["atuin", "interrupt", "off"])]
    #[case::off_session(&["atuin", "interrupt", "off", "--session", "s1"])]
    fn parses_interrupt_cli_subcommands(#[case] args: &[&str]) {
        let parsed = Atuin::try_parse_from(args).expect("command should parse");
        assert!(matches!(parsed.atuin, AtuinCmd::Client(client::Cmd::Interrupt(_))));
    }
}
