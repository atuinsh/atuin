use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use atuin_client::database::{Context, DbSearchMode, OptFilters, Sqlite};
use atuin_client::history::{History, all_user_author_filter};
use atuin_client::record::sqlite_store::SqliteStore;
use atuin_client::settings::{FilterMode, Settings};
use atuin_common::encryption::paseto_v4;
use atuin_common::userio;
use atuin_scripts::execution::{
    build_executable_script, execute_script_interactive, template_script, template_variables,
};
use atuin_scripts::store::ScriptStore;
use atuin_scripts::store::script::Script;
use clap::{Parser, Subcommand};
use eyre::{Context as _, OptionExt, Result, bail};
use tempfile::NamedTempFile;
use tracing::{debug, instrument};

use crate::i18n::fl;

#[derive(Parser, Debug)]
pub struct NewScript {
    pub name: String,

    #[arg(short, long)]
    pub description: Option<String>,

    #[arg(short, long)]
    pub tags: Vec<String>,

    #[arg(short, long)]
    pub shebang: Option<String>,

    #[arg(long)]
    pub script: Option<PathBuf>,

    #[allow(clippy::option_option)]
    #[arg(long)]
    #[arg(help = fl!("arg-scripts-new-last"), long_help = fl!("arg-scripts-new-last", "long"))]
    pub last: Option<Option<usize>>,

    #[arg(long)]
    #[arg(help = fl!("arg-scripts-new-no-edit"))]
    pub no_edit: bool,
}

#[derive(Parser, Debug)]
pub struct Run {
    pub name: String,

    #[arg(
        short,
        long = "var",
        help = fl!("arg-scripts-run-var"),
        long_help = fl!("arg-scripts-run-var", "long")
    )]
    pub var: Vec<String>,
}

#[derive(Parser, Debug)]
pub struct List {}

#[derive(Parser, Debug)]
pub struct Get {
    pub name: String,

    #[arg(short, long)]
    #[arg(help = fl!("arg-scripts-get-script"))]
    pub script: bool,
}

#[derive(Parser, Debug)]
pub struct Edit {
    pub name: String,

    #[arg(short, long)]
    pub description: Option<String>,

    #[arg(short, long, help = fl!("arg-scripts-edit-tags"))]
    pub tags: Vec<String>,

    #[arg(long, help = fl!("arg-scripts-edit-no-tags"))]
    pub no_tags: bool,

    #[arg(long, help = fl!("arg-scripts-edit-rename"))]
    pub rename: Option<String>,

    #[arg(short, long)]
    pub shebang: Option<String>,

    #[arg(long)]
    pub script: Option<PathBuf>,

    #[allow(clippy::struct_field_names)]
    #[arg(long, help = fl!("arg-scripts-edit-no-edit"))]
    pub no_edit: bool,
}

#[derive(Parser, Debug)]
pub struct Delete {
    pub name: String,

    #[arg(short, long)]
    pub force: bool,
}

#[derive(Subcommand, Debug)]
#[command(infer_subcommands = true)]
pub enum Cmd {
    New(NewScript),
    Run(Run),
    #[command(alias = "ls")]
    List(List),

    Get(Get),
    Edit(Edit),
    #[command(alias = "rm")]
    Delete(Delete),
}

impl Cmd {
    // Helper function to open an editor with optional initial content
    fn open_editor(initial_content: Option<&str>) -> Result<String> {
        // Create a temporary file
        let temp_file = NamedTempFile::new()?;
        let path = temp_file.into_temp_path();

        // Write initial content to the temp file if provided
        if let Some(content) = initial_content {
            std::fs::write(&path, content)?;
        }

        // Open the file in the user's preferred editor
        let editor_str = atuin_common::env::var("EDITOR").unwrap_or_else(|_| "vi".to_string());

        // Use shlex to safely split the string into shell-like parts.
        let parts = shlex::split(&editor_str).ok_or_eyre("Failed to parse editor command")?;
        let (command, args) = parts.split_first().ok_or_eyre("No editor command found")?;

        let status = std::process::Command::new(command)
            .args(args)
            .arg(&path)
            .status()
            .wrap_err_with(|| format!("failed to open editor `{command}`"))?;
        if !status.success() {
            bail!("editor `{command}` failed ({status})");
        }

        // Read back the edited content
        let content = std::fs::read_to_string(&path)?;
        path.close()?;

        Ok(content)
    }

    // Helper function to execute a script and manage stdin/stdout/stderr
    async fn execute_script(script_content: String, shebang: String) -> Result<i32> {
        let mut session = execute_script_interactive(script_content, shebang)
            .await
            .expect("failed to execute script");

        // Create a channel to signal when the process exits
        let (exit_tx, mut exit_rx) = tokio::sync::oneshot::channel();

        // Set up a task to read from stdin and forward to the script
        let sender = session.stdin_tx.clone();
        let stdin_task = tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            use tokio::select;

            let stdin = tokio::io::stdin();
            let mut reader = tokio::io::BufReader::new(stdin);
            let mut buffer = vec![0u8; 1024]; // Read in chunks for efficiency

            loop {
                // Use select to either read from stdin or detect when the process exits
                select! {
                    // Check if the script process has exited
                    _ = &mut exit_rx => {
                        break;
                    }
                    // Try to read from stdin
                    read_result = reader.read(&mut buffer) => {
                        match read_result {
                            Ok(0) => break, // EOF
                            Ok(n) => {
                                // Convert the bytes to a string and forward to script
                                let input = String::from_utf8_lossy(&buffer[0..n]).to_string();
                                if let Err(e) = sender.send(input).await {
                                    userio::log::warn!(
                                        "scripts-stdin-send-failed",
                                        error = e.to_string()
                                    );
                                    break;
                                }
                            },
                            Err(e) => {
                                userio::log::warn!(
                                    "scripts-stdin-read-failed",
                                    error = e.to_string()
                                );
                                break;
                            }
                        }
                    }
                }
            }
        });

        // Wait for the script to complete
        let exit_code = session.wait_for_exit().await;

        // Signal the stdin task to stop
        let _ = exit_tx.send(());
        let _ = stdin_task.await;

        let code = exit_code.unwrap_or(-1);
        if code != 0 {
            userio::log::warn!("scripts-exit-code", code = code);
        }

        Ok(code)
    }

    /// The `count` most recent commands run by the user (newest first), skipping commands
    /// recorded by agents. The author filter has to be part of the query: filtering after the
    /// `LIMIT` would let agent commands push the user's own commands out of the window.
    async fn last_commands(
        history_db: &Sqlite,
        filter: FilterMode,
        context: &Context,
        count: usize,
    ) -> Result<Vec<History>> {
        let options = OptFilters {
            limit: Some(i64::try_from(count)?),
            include_duplicates: true,
            authors: all_user_author_filter(),
            ..Default::default()
        };
        let history =
            history_db.search(DbSearchMode::FullText, filter, context, "", options).await?;
        Ok(history)
    }

    async fn handle_new_script(
        settings: &Settings,
        new_script: NewScript,
        script_store: ScriptStore,
        script_db: atuin_scripts::database::Database,
        history_db: &Sqlite,
    ) -> Result<()> {
        let mut stdin = std::io::stdin();
        let script_content = if let Some(count_opt) = new_script.last {
            // Get the last N commands from history, plus 1 to exclude the command that runs this script
            let count = count_opt.unwrap_or(1) + 1; // Add 1 to the count to exclude the current command
            let context = atuin_client::database::current_context(settings).await?;

            // Get the last N+1 commands, filtering by the default mode
            let filter = settings.default_filter_mode(context.vcs_root.is_some());

            let mut history = Self::last_commands(history_db, filter, &context, count).await?;

            // Reverse to get chronological order
            history.reverse();

            // Skip the most recent command (which would be the atuin scripts new command itself)
            if !history.is_empty() {
                history.pop(); // Remove the most recent command
            }

            // Format the commands into a script
            let commands: Vec<String> = history.iter().map(|h| h.command.clone()).collect();

            if commands.is_empty() {
                bail!("No commands found in history");
            }

            let script_text = commands.join("\n");

            // Only open editor if --no-edit is not specified
            if new_script.no_edit {
                Some(script_text)
            } else {
                // Open the editor with the commands pre-loaded
                Some(Self::open_editor(Some(&script_text))?)
            }
        } else if let Some(script_path) = new_script.script {
            let script_content = std::fs::read_to_string(script_path)?;
            Some(script_content)
        } else if !stdin.is_terminal() {
            let mut buffer = String::new();
            stdin.read_to_string(&mut buffer)?;
            Some(buffer)
        } else {
            // Open editor with empty file
            Some(Self::open_editor(None)?)
        };

        let script = Script::builder()
            .name(new_script.name)
            .description(new_script.description.unwrap_or_default())
            .shebang(new_script.shebang.unwrap_or_default())
            .tags(new_script.tags)
            .script(script_content.unwrap_or_default())
            .build();

        script_store.create(script).await?;

        script_store.build(&script_db).await?;

        Ok(())
    }

    async fn handle_run(
        _settings: &Settings,
        run: Run,
        script_db: atuin_scripts::database::Database,
    ) -> Result<()> {
        let script = script_db.get_by_name(&run.name).await?;

        if let Some(script) = script {
            // Get variables used in the template
            let variables = template_variables(&script)?;

            // Create a hashmap to store variable values
            let mut variable_values: HashMap<String, serde_json::Value> = HashMap::new();

            // Parse variables from command-line arguments first
            for var_str in &run.var {
                if let Some((key, value)) = var_str.split_once('=') {
                    // Add to variable values
                    variable_values
                        .insert(key.to_string(), serde_json::Value::String(value.to_string()));
                    debug!("Using CLI variable: {}={}", key, value);
                } else {
                    userio::log::warn!("scripts-var-malformed", spec = var_str);
                    userio::log::info!("scripts-var-format-hint");
                }
            }

            // Collect variables that are still needed (not specified via CLI)
            let remaining_vars: HashSet<String> =
                variables.into_iter().filter(|var| !variable_values.contains_key(var)).collect();

            // If there are variables in the template that weren't specified on the command line, prompt for them
            if !remaining_vars.is_empty() {
                userio::log::info!("scripts-var-prompt");

                let stdin = std::io::stdin();
                let mut input = String::new();

                for var in remaining_vars {
                    input.clear();

                    userio::log::info!("scripts-var-enter", variable = &var);

                    if stdin.read_line(&mut input).is_err() {
                        userio::log::warn!("scripts-var-read-failed", variable = &var);
                        // Provide an empty string as fallback
                        variable_values.insert(var, serde_json::Value::String(String::new()));
                        continue;
                    }

                    let value = input.trim().to_string();
                    variable_values.insert(var, serde_json::Value::String(value));
                }
            }

            let final_script = if variable_values.is_empty() {
                // No variables to template, just use the original script
                script.script.clone()
            } else {
                // If we have variables, we need to template the script
                debug!("Templating script with variables: {:?}", variable_values);
                template_script(&script, &variable_values)?
            };

            // Execute the script (either templated or original)
            Self::execute_script(final_script, script.shebang.clone()).await?;
        } else {
            bail!("script not found");
        }
        Ok(())
    }

    async fn handle_list(
        _settings: &Settings,
        _list: List,
        script_db: atuin_scripts::database::Database,
    ) -> Result<()> {
        let scripts = script_db.list().await?;

        if scripts.is_empty() {
            userio::log::info!("scripts-none-found");
        } else {
            println!("Available scripts:");
            for script in scripts {
                if script.tags.is_empty() {
                    println!("- {} ", script.name);
                } else {
                    println!("- {} [tags: {}]", script.name, script.tags.join(", "));
                }

                // Print description if it's not empty
                if !script.description.is_empty() {
                    println!("  Description: {}", script.description);
                }
            }
        }

        Ok(())
    }

    async fn handle_get(
        _settings: &Settings,
        get: Get,
        script_db: atuin_scripts::database::Database,
    ) -> Result<()> {
        let script = script_db.get_by_name(&get.name).await?;

        if let Some(script) = script {
            if get.script {
                // Just print the executable script with shebang
                print!("{}", build_executable_script(&script.script, &script.shebang));
                return Ok(());
            }

            // Create a YAML representation of the script
            println!("---");
            println!("name: {}", script.name);
            println!("id: {}", script.id);

            if script.description.is_empty() {
                println!("description: \"\"");
            } else {
                println!("description: |");
                // Indent multiline descriptions properly for YAML
                for line in script.description.lines() {
                    println!("  {line}");
                }
            }

            if script.tags.is_empty() {
                println!("tags: []");
            } else {
                println!("tags:");
                for tag in &script.tags {
                    println!("  - {tag}");
                }
            }

            println!("shebang: {}", script.shebang);

            println!("script: |");
            // Indent the script content for proper YAML multiline format
            for line in script.script.lines() {
                println!("  {line}");
            }

            Ok(())
        } else {
            bail!("script '{}' not found", get.name);
        }
    }

    #[allow(clippy::cognitive_complexity)]
    async fn handle_edit(
        _settings: &Settings,
        edit: Edit,
        script_store: ScriptStore,
        script_db: atuin_scripts::database::Database,
    ) -> Result<()> {
        debug!("editing script {:?}", edit);
        // Find the existing script
        let existing_script = script_db.get_by_name(&edit.name).await?;
        debug!("existing script {:?}", existing_script);

        if let Some(mut script) = existing_script {
            // Update the script with new values if provided
            if let Some(description) = edit.description {
                script.description = description;
            }

            // Handle renaming if requested
            if let Some(new_name) = edit.rename {
                // Check if a script with the new name already exists
                if (script_db.get_by_name(&new_name).await?).is_some() {
                    bail!("A script named '{}' already exists", new_name);
                }

                // Update the name
                script.name = new_name;
            }

            // Handle tag updates with priority:
            // 1. If --no-tags is provided, clear all tags
            // 2. If --tags is provided, replace all tags
            // 3. If neither is provided, tags remain unchanged
            if edit.no_tags {
                // Clear all tags
                script.tags.clear();
            } else if !edit.tags.is_empty() {
                // Replace all tags
                script.tags = edit.tags;
            }
            // If none of the above conditions are met, tags remain unchanged

            if let Some(shebang) = edit.shebang {
                script.shebang = shebang;
            }

            // Handle script content update
            let script_content = if let Some(script_path) = edit.script {
                // Load script from provided file
                std::fs::read_to_string(script_path)?
            } else if !edit.no_edit {
                // Open the script in editor for interactive editing if --no-edit is not specified
                Self::open_editor(Some(&script.script))?
            } else {
                // If --no-edit is specified, keep the existing script content
                script.script.clone()
            };

            // Update the script content
            script.script = script_content;

            // Update the script in the store
            script_store.update(script).await?;

            // Rebuild the database to apply changes
            script_store.build(&script_db).await?;

            userio::log::info!("scripts-updated", name = &edit.name);

            Ok(())
        } else {
            bail!("script '{}' not found", edit.name);
        }
    }

    async fn handle_delete(
        _settings: &Settings,
        delete: Delete,
        script_store: ScriptStore,
        script_db: atuin_scripts::database::Database,
    ) -> Result<()> {
        // Find the script by name
        let script = script_db.get_by_name(&delete.name).await?;

        if let Some(script) = script {
            // If not force, confirm deletion
            if !delete.force {
                println!("Are you sure you want to delete script '{}'? [y/N]", delete.name);
                let mut input = String::new();
                std::io::stdin().read_line(&mut input)?;

                let input = input.trim().to_lowercase();
                if input != "y" && input != "yes" {
                    userio::log::info!("scripts-delete-cancelled");
                    return Ok(());
                }
            }

            // Delete the script
            script_store.delete(script.id).await?;

            // Rebuild the database to apply changes
            script_store.build(&script_db).await?;

            userio::log::info!("scripts-deleted", name = &delete.name);
            Ok(())
        } else {
            bail!("script '{}' not found", delete.name);
        }
    }

    #[instrument(level = "trace", skip_all, err(level = "debug"))]
    pub async fn run(
        self,
        settings: &Settings,
        store: SqliteStore,
        history_db: &Sqlite,
    ) -> Result<()> {
        let host_id = settings.host_id().await?;
        let encryption_key = paseto_v4::Key::try_load_or_generate(&settings.key_path)
            .context("could not load or generate encryption key")?;

        let script_store = ScriptStore::new(store, host_id, encryption_key);
        let script_db = atuin_scripts::database::Database::new(
            settings.scripts.db_path.clone(),
            std::time::Duration::from_secs(1),
        )
        .await?;

        match self {
            Self::New(new_script) => {
                Self::handle_new_script(settings, new_script, script_store, script_db, history_db)
                    .await
            }
            Self::Run(run) => Self::handle_run(settings, run, script_db).await,
            Self::List(list) => Self::handle_list(settings, list, script_db).await,
            Self::Get(get) => Self::handle_get(settings, get, script_db).await,
            Self::Edit(edit) => Self::handle_edit(settings, edit, script_store, script_db).await,
            Self::Delete(delete) => {
                Self::handle_delete(settings, delete, script_store, script_db).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::time::Duration;

    use atuin_client::database::{Context, Sqlite};
    use atuin_client::history::{AuthorKind, History};
    use atuin_client::settings::FilterMode;
    use atuin_common::env::MockEnv;
    use atuin_domain::record::CmdOrigin;
    use rstest::rstest;
    use time::OffsetDateTime;

    use super::Cmd;

    #[rstest]
    #[case("missing-editor")]
    #[case("missing editor")]
    fn missing_editor_reports_the_command_and_preserves_the_io_error(#[case] name: &str) {
        let env = MockEnv::install();
        let dir = tempfile::tempdir().unwrap();
        let editor = dir.path().join(name);
        env.set("EDITOR", format!("'{}' --wait", editor.display()));

        let error = Cmd::open_editor(Some("echo hello")).unwrap_err();

        assert_eq!(error.to_string(), format!("failed to open editor `{}`", editor.display()));
        assert_eq!(error.downcast_ref::<std::io::Error>().unwrap().kind(), ErrorKind::NotFound);
    }

    async fn save(db: &Sqlite, command: &str, ts: i64, agent: bool) {
        let mut h: History = History::capture()
            .timestamp(OffsetDateTime::from_unix_timestamp(ts).unwrap())
            .command(command)
            .cwd("/tmp")
            .build()
            .into();
        h.exit = 0;
        h.duration = 1;
        h.session = "s".to_string();
        if agent {
            h.author = "claude".to_string();
            h.author_kind = Some(AuthorKind::Agent);
        }
        db.save(&h).await.unwrap();
    }

    #[rstest]
    #[tokio::test]
    async fn last_commands_skips_agent_commands_before_limiting() {
        let db = Sqlite::in_memory(Duration::from_secs(5)).await.unwrap();
        save(&db, "user one", 1_700_000_001, false).await;
        save(&db, "user two", 1_700_000_002, false).await;
        save(&db, "agent one", 1_700_000_003, true).await;
        save(&db, "agent two", 1_700_000_004, true).await;
        save(&db, "atuin scripts new --last 2", 1_700_000_005, false).await;
        let context = Context {
            session: "s".to_string(),
            cwd: "/tmp".to_string(),
            cmd_origin: CmdOrigin::probe_current(),
            host_id: String::new(),
            vcs_root: None,
        };

        // `--last 2` asks for 2 + 1 (the `scripts new` invocation itself).
        let found = Cmd::last_commands(&db, FilterMode::Global, &context, 3).await.unwrap();
        let commands: Vec<&str> = found.iter().map(|h| h.command.as_str()).collect();

        assert_eq!(commands, ["atuin scripts new --last 2", "user two", "user one"]);
    }
}
