//! `atuin workspace`: the `.atuin.lua` config file of a project.

use std::path::{Path, PathBuf};
use std::{env, io};

use atuin_client::lua_config::{Config, ConfigFile, Org, OrgSlug, SharedWith};
use atuin_common::dirs;
use atuin_common::path::AbsPathBuf;
use clap::{Args, Subcommand, ValueEnum};
use clap_couture::Couture;
use eyre::{Result, WrapErr as _};
use serde::Serialize;

use crate::i18n::fl;

#[derive(Subcommand, Debug, Couture)]
pub enum Cmd {
    #[command(about = fl!("cmd-workspace-init"), long_about = fl!("cmd-workspace-init", "long"))]
    Init(InitCmd),
    #[command(about = fl!("cmd-workspace-org"), alias = "orgs")]
    Org(OrgCmd),
}

impl Cmd {
    pub fn run(self) -> Result<()> {
        match self {
            Self::Init(init) => init.run(),
            Self::Org(org) => org.run(),
        }
    }
}

#[derive(Args, Debug, Couture)]
pub struct InitCmd {
    #[arg(long, value_name = "SLUG", help = fl!("arg-workspace-init-org"))]
    #[couture(prompt = fl!("prompt-workspace-org"))]
    org: Option<OrgSlug>,
}

impl InitCmd {
    fn run(self) -> Result<()> {
        let org = self.org.map_or(Org::Nobody, Org::Slug);
        // Not `utils::get_current_dir`, which trusts `$PWD`: a parent that sets the working
        // directory can leave `$PWD` stale, and this writes a file.
        let dir = env::current_dir().wrap_err("failed to read the current directory")?;
        let file = ConfigFile::create(&dir, Config { org: Some(org) })?;
        println!("{}", fl!("workspace-init-created", path = file.path().display().to_string()));
        Ok(())
    }
}

#[derive(Args, Debug, Couture)]
pub struct OrgCmd {
    #[arg(value_name = "DIR", help = fl!("arg-workspace-org-dir"))]
    dir: Option<PathBuf>,

    #[arg(long, value_enum, default_value_t = Style::Plain, help = fl!("arg-workspace-org-style"))]
    style: Style,
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum Style {
    Plain,
    Json,
}

/// Resolved org sharing for a directory; serialized directly for `--style json`.
#[derive(Debug, Serialize)]
struct Sharing {
    /// The org the threads are shared with: `None` when no file decides, or the one that does
    /// shares them with none.
    org: Option<String>,
    /// Config file that set `org`, if any.
    config: Option<PathBuf>,
}

impl OrgCmd {
    fn run(self) -> Result<()> {
        let dir = match self.dir {
            Some(dir) => dir,
            None => env::current_dir().wrap_err("failed to read the current directory")?,
        };
        // Resolve relative paths and `..` so ancestor lookup reaches parent dirs, while keeping
        // symlinks unresolved to match how the daemon records thread directories.
        let dir = AbsPathBuf::from_current_dir(&dir)
            .wrap_err_with(|| format!("failed to resolve {}", dir.display()))?
            .normalize_lexically();
        let home = dirs::try_atuin_home().ok().map(PathBuf::from);
        let shared = SharedWith::lookup(&dir, home.as_deref())?;
        let sharing = Sharing {
            config: shared.as_ref().map(|shared| shared.path().to_owned()),
            org: shared.and_then(|shared| shared.org().map(ToString::to_string)),
        };

        match self.style {
            Style::Json => {
                serde_json::to_writer(io::stdout().lock(), &sharing)?;
                println!();
            }
            Style::Plain => println!("{}", sharing.describe(&dir)),
        }
        Ok(())
    }
}

impl Sharing {
    fn describe(&self, dir: &Path) -> String {
        let dir = dir.display().to_string();
        let Some(path) = &self.config else {
            return fl!("workspace-org-none", dir = dir);
        };
        let path = path.display().to_string();
        let Some(org) = &self.org else {
            return fl!("workspace-org-nobody", path = path, dir = dir);
        };
        fl!("workspace-org-shared", path = path, dir = dir, org = org.as_str())
    }
}
