use std::path::PathBuf;

use async_trait::async_trait;
use atuin_client::history::History;
use atuin_client::history::store::HistoryStore;
use atuin_client::import::bash::Bash;
use atuin_client::import::fish::Fish;
use atuin_client::import::mcfly::Mcfly;
use atuin_client::import::nu::Nu;
use atuin_client::import::nu_histdb::NuHistDb;
use atuin_client::import::powershell::PowerShell;
use atuin_client::import::replxx::Replxx;
use atuin_client::import::resh::Resh;
use atuin_client::import::xonsh::Xonsh;
use atuin_client::import::xonsh_sqlite::XonshSqlite;
use atuin_client::import::zsh::Zsh;
use atuin_client::import::zsh_histdb::ZshHistDb;
use atuin_client::import::{Importer, Loader};
use atuin_common::{env, userio};
use clap::Parser;
use easy_cast::Conv;
use eyre::Result;
use indicatif::ProgressBar;
use tracing::instrument;

use crate::i18n::fl;

#[derive(Parser, Debug)]
#[command(infer_subcommands = true)]
pub enum Cmd {
    #[command(about = fl!("cmd-import-auto"))]
    Auto,

    #[command(about = fl!("cmd-import-shell", shell = "zsh"))]
    Zsh,
    #[command(about = fl!("cmd-import-zsh-hist-db"))]
    ZshHistDb,
    #[command(about = fl!("cmd-import-shell", shell = "bash"))]
    Bash,
    #[command(about = fl!("cmd-import-shell", shell = "replxx"))]
    Replxx,
    #[command(about = fl!("cmd-import-shell", shell = "resh"))]
    Resh,
    #[command(about = fl!("cmd-import-shell", shell = "fish"))]
    Fish,
    #[command(about = fl!("cmd-import-shell", shell = "nu"))]
    Nu,
    #[command(about = fl!("cmd-import-nu-hist-db"))]
    NuHistDb,
    #[command(about = fl!("cmd-import-xonsh"))]
    Xonsh,
    #[command(about = fl!("cmd-import-xonsh-sqlite"))]
    XonshSqlite,
    #[command(about = fl!("cmd-import-shell", shell = "powershell"))]
    Powershell,
    #[command(about = fl!("cmd-import-mcfly"))]
    Mcfly {
        #[arg(long, short, value_name = "PATH", help = fl!("arg-import-mcfly-file"))]
        file: Option<PathBuf>,
    },
}

const BATCH_SIZE: usize = 100;

impl Cmd {
    #[allow(clippy::cognitive_complexity)]
    #[instrument(level = "trace", skip_all, err(level = "debug"))]
    pub async fn run(&self, history: &HistoryStore) -> Result<()> {
        userio::log::info!("import-banner");
        userio::log::info!("import-start");

        match self {
            Self::Auto => {
                if cfg!(windows) {
                    return if env::var("PSModulePath").is_ok() {
                        userio::log::info!("import-detected-powershell");
                        import::<PowerShell>(history).await
                    } else {
                        userio::log::error!("import-detect-shell-failed");
                        userio::log::info!("import-run-with-shell");
                        userio::log::info!("import-list-shells");
                        Ok(())
                    };
                }

                // $XONSH_HISTORY_BACKEND isn't always set, but $XONSH_HISTORY_FILE is
                let xonsh_histfile =
                    env::var("XONSH_HISTORY_FILE").unwrap_or_else(|_| String::new());
                let shell = env::var("SHELL").unwrap_or_else(|_| String::from("NO_SHELL"));

                if xonsh_histfile.to_lowercase().ends_with(".json") {
                    userio::log::info!("import-detected-xonsh");
                    import::<Xonsh>(history).await
                } else if xonsh_histfile.to_lowercase().ends_with(".sqlite") {
                    userio::log::info!("import-detected-xonsh-sqlite");
                    import::<XonshSqlite>(history).await
                } else if shell.ends_with("/zsh") {
                    if let Ok(path) = ZshHistDb::histpath() {
                        userio::log::info!(
                            "import-detected-zsh-histdb",
                            path = path.display().to_string()
                        );
                        import::<ZshHistDb>(history).await
                    } else {
                        userio::log::info!("import-detected-zsh");
                        import::<Zsh>(history).await
                    }
                } else if shell.ends_with("/fish") {
                    userio::log::info!("import-detected-fish");
                    import::<Fish>(history).await
                } else if shell.ends_with("/bash") {
                    userio::log::info!("import-detected-bash");
                    import::<Bash>(history).await
                } else if shell.ends_with("/nu") {
                    if let Ok(path) = NuHistDb::histpath() {
                        userio::log::info!(
                            "import-detected-nu-histdb",
                            path = path.display().to_string()
                        );
                        import::<NuHistDb>(history).await
                    } else {
                        userio::log::info!("import-detected-nushell");
                        import::<Nu>(history).await
                    }
                } else if shell.ends_with("/pwsh") {
                    userio::log::info!("import-detected-powershell");
                    import::<PowerShell>(history).await
                } else {
                    userio::log::error!("import-shell-unsupported", shell = shell.as_str());
                    Ok(())
                }
            }

            Self::Zsh => import::<Zsh>(history).await,
            Self::ZshHistDb => import::<ZshHistDb>(history).await,
            Self::Bash => import::<Bash>(history).await,
            Self::Replxx => import::<Replxx>(history).await,
            Self::Resh => import::<Resh>(history).await,
            Self::Fish => import::<Fish>(history).await,
            Self::Nu => import::<Nu>(history).await,
            Self::NuHistDb => import::<NuHistDb>(history).await,
            Self::Xonsh => import::<Xonsh>(history).await,
            Self::XonshSqlite => import::<XonshSqlite>(history).await,
            Self::Powershell => import::<PowerShell>(history).await,
            Self::Mcfly { file: None } => import::<Mcfly>(history).await,
            Self::Mcfly { file: Some(path) } => import_from(history, Mcfly::open(path)).await,
        }
    }
}

pub struct HistoryImporter<'h> {
    pb: ProgressBar,
    buf: Vec<History>,
    history: &'h HistoryStore,
}

impl<'h> HistoryImporter<'h> {
    fn new(history: &'h HistoryStore, len: usize) -> Self {
        Self {
            pb: ProgressBar::new(u64::conv(len)),
            buf: Vec::with_capacity(BATCH_SIZE),
            history,
        }
    }

    async fn flush(self) -> Result<()> {
        self.history.import_batch(&self.buf).await?;
        self.pb.finish();
        Ok(())
    }
}

#[async_trait]
impl Loader for HistoryImporter<'_> {
    async fn push(&mut self, hist: History) -> Result<()> {
        self.pb.inc(1);
        self.buf.push(hist);
        if self.buf.len() == self.buf.capacity() {
            self.history.import_batch(&self.buf).await?;
            self.buf.clear();
        }
        Ok(())
    }
}

async fn import<I: Importer + Send>(history: &HistoryStore) -> Result<()> {
    import_from(history, I::new()).await
}

/// Await `importer`, then load all of its history into `history`.
async fn import_from<I: Importer + Send>(
    history: &HistoryStore,
    importer: impl Future<Output = Result<I>> + Send,
) -> Result<()> {
    userio::log::info!("import-from", name = I::NAME);

    let mut importer = importer.await?;
    let len = importer.entries().await?;
    let mut loader = HistoryImporter::new(history, len);
    importer.load(&mut loader).await?;
    loader.flush().await?;
    history.analyze().await;

    userio::log::info!("import-complete");
    Ok(())
}
