//! `atuin config types`: the Luau types of atuin.lua and .atuin.lua files, for an editor.

use std::fs;
use std::path::PathBuf;

use atuin_client::lua_config::{MODULE_ALIAS, MODULE_TYPES, TYPES};
use atuin_common::path::AbsPathBuf;
use clap::Args;
use eyre::{Result, WrapErr as _};
use serde_json::{Value, json};

use crate::i18n::fl;

/// The file a config file's own types go in, in the directory the types are written to.
const DEFINITIONS: &str = "atuin.d.luau";

/// The package luau-lsp loads [`DEFINITIONS`] as.
const DEFINITIONS_PACKAGE: &str = "@atuin";

#[derive(Args, Debug)]
pub struct TypesCmd {
    #[arg(value_name = "DIR", help = fl!("arg-config-types-dir"))]
    dir: Option<PathBuf>,
}

impl TypesCmd {
    pub fn run(self) -> Result<()> {
        let Some(dir) = self.dir else {
            print!("{TYPES}");
            return Ok(());
        };
        // The settings name the files by absolute path, as the editor reads them from anywhere.
        let dir = AbsPathBuf::from_current_dir(&dir)
            .wrap_err_with(|| format!("failed to resolve {}", dir.display()))?
            .normalize_lexically()
            .into_path_buf();
        Written::to(dir)?.print()
    }
}

/// The types, as written to a directory.
struct Written {
    dir: PathBuf,
    files: Vec<String>,
}

impl Written {
    /// Writes the definitions and each module's types to `dir`, which is created if it's missing.
    fn to(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir).wrap_err_with(|| format!("failed to create {}", dir.display()))?;
        let modules = MODULE_TYPES.iter().map(|module| (module.file_name(), module.source));
        let mut files = Vec::with_capacity(MODULE_TYPES.len() + 1);
        for (name, source) in std::iter::once((DEFINITIONS.to_owned(), TYPES)).chain(modules) {
            let path = dir.join(&name);
            fs::write(&path, source)
                .wrap_err_with(|| format!("failed to write {}", path.display()))?;
            files.push(name);
        }
        Ok(Self { dir, files })
    }

    /// The editor settings that load the definitions.
    fn settings(&self) -> Value {
        json!({
            "luau-lsp.types.definitionFiles": { DEFINITIONS_PACKAGE: self.dir.join(DEFINITIONS) },
        })
    }

    /// The `.luaurc` that resolves `require("@atuinsh/<name>")` to `<name>.luau` in the directory.
    fn luaurc(&self) -> Value {
        json!({ "aliases": { MODULE_ALIAS: self.dir } })
    }

    fn print(&self) -> Result<()> {
        let dir = self.dir.display().to_string();
        println!("{}", fl!("config-types-written", dir = dir, files = self.files.join(", ")));
        println!();
        println!("{}", fl!("config-types-settings"));
        println!("{}", serde_json::to_string_pretty(&self.settings())?);
        println!();
        println!("{}", fl!("config-types-luaurc"));
        println!("{}", serde_json::to_string_pretty(&self.luaurc())?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rstest::rstest;

    use super::*;

    /// The settings and the alias point luau-lsp at the files written: the definitions, and each
    /// module's types where a `require` of it resolves through the alias.
    #[rstest]
    fn the_settings_name_the_files_written() {
        let temp = tempfile::tempdir().expect("a temp dir");

        let written = Written::to(temp.path().join("types")).expect("written");

        let definitions =
            &written.settings()["luau-lsp.types.definitionFiles"][DEFINITIONS_PACKAGE];
        let definitions = definitions.as_str().expect("a path");
        assert_eq!(fs::read_to_string(definitions).expect("the definitions"), TYPES);
        let alias = written.luaurc()["aliases"][MODULE_ALIAS].as_str().expect("a path").to_owned();
        // luau-lsp's own rule for `require("@<alias>/<name>")`.
        let required: Vec<(&str, String)> = MODULE_TYPES
            .iter()
            .map(|module| {
                let path = Path::new(&alias).join(format!("{}.luau", module.name));
                (module.name, fs::read_to_string(path).unwrap_or_default())
            })
            .collect();
        let expected: Vec<(&str, String)> =
            MODULE_TYPES.iter().map(|module| (module.name, module.source.to_owned())).collect();
        assert_eq!(required, expected);
    }
}
