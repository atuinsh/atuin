//! Atuin's prompt hook for Mistral Vibe: one `[[hooks]]` table in `$VIBE_HOME/hooks.toml`.
//!
//! Vibe runs the `command` of a `pre_agent` hook through the platform shell, with the event on
//! stdin, and reads `hook_specific_output.additional_context` from the JSON on stdout. A table is
//! Atuin's when its `name` is `atuin-prompt-context`; every other table in the file stays as the
//! user wrote it.

use std::path::{Path, PathBuf};

use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

use super::super::{InstallHookError, json_hooks};

/// What Vibe runs the hook as: `atuin hook vibe`.
const HARNESS: &str = "vibe";

/// The `name` of Atuin's table, which tells it from the user's own hooks.
const NAME: &str = "atuin-prompt-context";

/// The agents that the hook runs for: a root session or a fork, and no subagent.
const MATCH: &str = "main";

/// How long Vibe waits for `atuin hook vibe`, in seconds.
const TIMEOUT_SECONDS: f64 = 5.0;

const HOOKS_KEY: &str = "hooks";

/// Vibe's hook file under Vibe home `home`.
#[must_use]
pub fn path(home: &Path) -> PathBuf {
    home.join("hooks.toml")
}

/// Add Atuin's `[[hooks]]` table to `<home>/hooks.toml`, running `executable`, and return that
/// path. A table of Atuin's that has another command is replaced, and a file that already holds
/// the table with this command is left as it is.
pub async fn install_prompt_hook(
    home: &Path,
    executable: &Path,
) -> Result<PathBuf, InstallHookError> {
    let command = json_hooks::hook_command(executable, HARNESS)?;
    let path = path(home);
    let mut doc = read(&path).await?.unwrap_or_default();

    let hooks = hooks_mut(&mut doc)?;
    let wanted = table(&command);
    let existing = hooks.iter().position(is_atuins);
    match existing {
        Some(index) => {
            let hook = hooks.get_mut(index).expect("the index came from this array");
            if hook.get("command").and_then(Item::as_str) == Some(command.as_str()) {
                return Ok(path);
            }
            *hook = wanted;
        }
        None => hooks.push(wanted),
    }

    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&path, doc.to_string()).await?;
    Ok(path)
}

/// Whether `<home>/hooks.toml` holds Atuin's table.
pub async fn has_prompt_hook(home: &Path) -> Result<bool, InstallHookError> {
    let Some(doc) = loadable(home).await? else {
        return Ok(false);
    };
    let hooks = doc.get(HOOKS_KEY).and_then(Item::as_array_of_tables);
    Ok(hooks.is_some_and(|hooks| hooks.iter().any(is_atuins)))
}

/// Remove Atuin's table from `<home>/hooks.toml`, keeping the rest of the file.
pub async fn remove_prompt_hook(home: &Path) -> Result<(), InstallHookError> {
    let Some(mut doc) = loadable(home).await? else {
        return Ok(());
    };
    let Some(hooks) = doc.get_mut(HOOKS_KEY).and_then(Item::as_array_of_tables_mut) else {
        return Ok(());
    };
    let before = hooks.len();
    hooks.retain(|hook| !is_atuins(hook));
    if hooks.len() == before {
        return Ok(());
    }
    if hooks.is_empty() {
        doc.remove(HOOKS_KEY);
    }

    tokio::fs::write(path(home), doc.to_string()).await?;
    Ok(())
}

/// The `<home>/hooks.toml` that Vibe can load, `None` when there is none.
///
/// Vibe can't load a file that isn't TOML, or whose `hooks` isn't an array of tables, so such a
/// file holds no prompt hook that runs.
async fn loadable(home: &Path) -> Result<Option<DocumentMut>, InstallHookError> {
    match read(&path(home)).await {
        Ok(doc) => Ok(doc),
        Err(InstallHookError::Malformed(_)) => Ok(None),
        Err(err) => Err(err),
    }
}

async fn read(path: &Path) -> Result<Option<DocumentMut>, InstallHookError> {
    match tokio::fs::read_to_string(path).await {
        Ok(text) => text
            .parse()
            .map(Some)
            .map_err(|_| InstallHookError::Malformed("Vibe's hooks.toml isn't valid TOML")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn hooks_mut(doc: &mut DocumentMut) -> Result<&mut ArrayOfTables, InstallHookError> {
    doc.entry(HOOKS_KEY)
        .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or(InstallHookError::Malformed("`hooks` in Vibe's hooks.toml isn't an array of tables"))
}

fn is_atuins(hook: &Table) -> bool {
    hook.get("name").and_then(Item::as_str) == Some(NAME)
}

fn table(command: &str) -> Table {
    let mut table = Table::new();
    table.insert("name", value(NAME));
    table.insert("type", value("pre_agent"));
    table.insert("match", value(MATCH));
    table.insert("command", value(command));
    table.insert("timeout", value(TIMEOUT_SECONDS));
    table
}

#[cfg(test)]
mod tests {
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::*;

    const ATUIN: &str = "/opt/atuin/bin/atuin";

    const USER_HOOK: &str = "\
# Lint before a tool runs.
[[hooks]]
name = \"lint\"
type = \"pre_tool\"   # keep this comment
command = \"just lint\"
";

    #[fixture]
    fn home() -> TempDir {
        tempfile::tempdir().unwrap()
    }

    fn command(executable: &str) -> String {
        json_hooks::hook_command(Path::new(executable), HARNESS).unwrap()
    }

    fn text(home: &Path) -> String {
        std::fs::read_to_string(path(home)).unwrap()
    }

    fn hooks(home: &Path) -> Vec<Table> {
        let doc: DocumentMut = text(home).parse().unwrap();
        doc.get(HOOKS_KEY)
            .and_then(Item::as_array_of_tables)
            .map(|hooks| hooks.iter().cloned().collect())
            .unwrap_or_default()
    }

    #[rstest]
    #[tokio::test]
    async fn writes_the_table_into_a_new_file(home: TempDir) {
        let written = install_prompt_hook(home.path(), Path::new(ATUIN)).await.unwrap();

        assert_eq!(written, home.path().join("hooks.toml"));
        let hooks = hooks(home.path());
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0]["name"].as_str(), Some("atuin-prompt-context"));
        assert_eq!(hooks[0]["type"].as_str(), Some("pre_agent"));
        assert_eq!(hooks[0]["match"].as_str(), Some("main"));
        assert_eq!(hooks[0]["command"].as_str(), Some(command(ATUIN).as_str()));
        assert_eq!(hooks[0]["timeout"].as_float(), Some(5.0));
    }

    #[rstest]
    #[tokio::test]
    async fn prompt_hook_joins_user_hooks(home: TempDir) {
        std::fs::write(path(home.path()), USER_HOOK).unwrap();

        install_prompt_hook(home.path(), Path::new(ATUIN)).await.unwrap();

        let text = text(home.path());
        assert!(text.starts_with(USER_HOOK), "the user's table changed:\n{text}");
        let hooks = hooks(home.path());
        assert_eq!(hooks.len(), 2);
        assert_eq!(hooks[0]["name"].as_str(), Some("lint"));
        assert_eq!(hooks[1]["name"].as_str(), Some(NAME));
    }

    #[rstest]
    #[tokio::test]
    async fn a_second_install_changes_nothing(home: TempDir) {
        install_prompt_hook(home.path(), Path::new(ATUIN)).await.unwrap();
        let written = text(home.path());

        install_prompt_hook(home.path(), Path::new(ATUIN)).await.unwrap();
        assert_eq!(text(home.path()), written);
    }

    #[rstest]
    #[tokio::test]
    async fn moved_atuin_updates_the_command(home: TempDir) {
        std::fs::write(path(home.path()), USER_HOOK).unwrap();
        install_prompt_hook(home.path(), Path::new("/old/atuin")).await.unwrap();

        install_prompt_hook(home.path(), Path::new(ATUIN)).await.unwrap();

        let hooks = hooks(home.path());
        assert_eq!(hooks.len(), 2);
        assert_eq!(hooks[0]["name"].as_str(), Some("lint"));
        assert_eq!(hooks[1]["command"].as_str(), Some(command(ATUIN).as_str()));
        assert!(text(home.path()).starts_with(USER_HOOK));
    }

    #[rstest]
    #[tokio::test]
    async fn removal_keeps_user_hooks_and_comments(home: TempDir) {
        std::fs::write(path(home.path()), USER_HOOK).unwrap();
        install_prompt_hook(home.path(), Path::new(ATUIN)).await.unwrap();

        assert!(has_prompt_hook(home.path()).await.unwrap());
        remove_prompt_hook(home.path()).await.unwrap();
        remove_prompt_hook(home.path()).await.unwrap();

        assert!(!has_prompt_hook(home.path()).await.unwrap());
        assert_eq!(text(home.path()), USER_HOOK);
    }

    #[rstest]
    #[tokio::test]
    async fn removing_the_only_table_keeps_the_file(home: TempDir) {
        install_prompt_hook(home.path(), Path::new(ATUIN)).await.unwrap();

        remove_prompt_hook(home.path()).await.unwrap();

        assert!(hooks(home.path()).is_empty());
    }

    #[rstest]
    #[tokio::test]
    async fn removing_without_a_file_does_nothing(home: TempDir) {
        remove_prompt_hook(home.path()).await.unwrap();
        assert!(!has_prompt_hook(home.path()).await.unwrap());
        assert!(!path(home.path()).exists());
    }

    #[rstest]
    #[case::not_toml("not = = toml")]
    #[case::inline_array("hooks = [{ name = \"lint\" }]\n")]
    #[tokio::test]
    async fn a_file_that_cant_be_edited_is_refused(home: TempDir, #[case] existing: &str) {
        std::fs::write(path(home.path()), existing).unwrap();

        assert!(matches!(
            install_prompt_hook(home.path(), Path::new(ATUIN)).await,
            Err(InstallHookError::Malformed(_))
        ));
        assert!(!has_prompt_hook(home.path()).await.unwrap());
        remove_prompt_hook(home.path()).await.unwrap();
        assert_eq!(text(home.path()), existing);
    }
}
