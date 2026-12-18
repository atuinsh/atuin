use std::io::{self, IsTerminal, Read};

use atuin_client::kv::KvStore;
use atuin_common::userio;
use clap::Subcommand;
use eyre::{Context, Result, eyre};
use tracing::instrument;

use crate::i18n::fl;

#[derive(Subcommand, Debug)]
#[command(infer_subcommands = true)]
pub enum Cmd {
    #[command(about = fl!("cmd-kv-set"))]
    Set {
        #[arg(long, short, help = fl!("arg-kv-set-key"))]
        key: String,

        #[arg(help = fl!("arg-kv-set-value"))]
        value: Option<String>,

        #[arg(long, short, default_value = "default", help = fl!("arg-kv-namespace"))]
        namespace: String,
    },

    #[command(alias = "rm", about = fl!("cmd-kv-delete"))]
    Delete {
        #[arg(required = true, help = fl!("arg-kv-delete-keys"))]
        keys: Vec<String>,

        #[arg(long, short, default_value = "default", help = fl!("arg-kv-namespace"))]
        namespace: String,
    },

    #[command(about = fl!("cmd-kv-get"))]
    Get {
        #[arg(help = fl!("arg-kv-get-key"))]
        key: String,

        #[arg(long, short, default_value = "default", help = fl!("arg-kv-namespace"))]
        namespace: String,
    },

    #[command(alias = "ls", about = fl!("cmd-kv-list"))]
    List {
        #[arg(long, short, default_value = "default", help = fl!("arg-kv-list-namespace"))]
        namespace: String,

        #[arg(long, short, alias = "all", help = fl!("arg-kv-list-all-namespaces"))]
        all_namespaces: bool,
    },

    #[command(about = fl!("cmd-kv-rebuild"))]
    Rebuild,
}

impl Cmd {
    #[instrument(level = "trace", skip_all, err(level = "debug"))]
    pub async fn run(&self, kv_store: &KvStore) -> Result<()> {
        match self {
            Self::Set {
                key,
                value,
                namespace,
            } => {
                if namespace.is_empty() {
                    return Err(eyre!("namespace cannot be empty"));
                }

                let stdin_buf;
                let value = if let Some(v) = value {
                    v.as_str()
                } else if !io::stdin().is_terminal() {
                    let mut buf = String::new();
                    io::stdin()
                        .read_to_string(&mut buf)
                        .context("failed to read value from stdin")?;
                    stdin_buf = buf;
                    stdin_buf.as_str()
                } else {
                    return Err(eyre!("no value provided. Pass as an argument or pipe via stdin"));
                };

                kv_store.set(namespace, key, value).await
            }

            Self::Delete { keys, namespace } => kv_store.delete(namespace, keys).await,

            Self::Get { key, namespace } => {
                let kv = kv_store.get(namespace, key).await?;

                if let Some(val) = kv {
                    println!("{val}");
                }

                warn_if_records_skipped(kv_store).await
            }

            Self::List {
                namespace,
                all_namespaces,
            } => {
                let entries = if *all_namespaces {
                    kv_store.list(None).await?
                } else {
                    kv_store.list(Some(namespace)).await?
                };

                for entry in entries {
                    if *all_namespaces {
                        println!("{}.{}", entry.namespace, entry.key);
                    } else {
                        println!("{}", entry.key);
                    }
                }

                warn_if_records_skipped(kv_store).await
            }

            // Opening the store runs the legacy migration, which is all that `rebuild` does.
            Self::Rebuild => Ok(()),
        }
    }
}

/// Warns that values might be out of date if `kv_store` holds KV records that this machine
/// couldn't decode.
///
/// The keys of skipped records are encrypted, so a newer value for any key might be among them.
async fn warn_if_records_skipped(kv_store: &KvStore) -> Result<()> {
    let count = kv_store.skipped_count().await?;
    if count > 0 {
        userio::log::warn!("kv-skipped-records", count = count);
    }

    Ok(())
}
