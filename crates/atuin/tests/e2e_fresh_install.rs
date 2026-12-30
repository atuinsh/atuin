//! CLI fresh-install tests with an empty home and data directory.

#![cfg(unix)]

mod common;

use atuin_common::path::PathBufExt as _;
use atuin_common::test_utils::ReadOnlyTree;
use common::{FreshEnv, Process, SESSION};
use rstest::{fixture, rstest};

#[fixture]
fn env() -> FreshEnv {
    FreshEnv::new()
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[rstest]
fn version_runs(env: FreshEnv) {
    let out = Process::spawn(env.atuin(&["--version"])).wait();
    assert!(out.status.success());
    assert!(stdout(&out).starts_with("atuin "));
}

/// Regression for #3998: history list failed when the encryption key was missing.
#[rstest]
fn fresh_history_list_is_empty_and_bootstraps_data_dir(env: FreshEnv) {
    let mut command = env.atuin(&["history", "list"]);
    command.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out).trim(), "");

    assert!(env.data_dir().joined("key").is_file(), "encryption key was not auto-generated");
    assert!(env.data_dir().joined("history.db").is_file());
    assert!(env.atuin_home().joined("config.toml").is_file());
    assert!(!env.home().join(".local/share/atuin").exists());
    assert!(!env.home().join(".config/atuin").exists());
}

/// `io::Write::write_fmt` panics when a `Display` fails, which a build with `panic = "abort"` can't
/// catch.
#[rstest]
fn an_unknown_placeholder_is_an_error_and_not_a_panic(env: FreshEnv) {
    std::fs::write(env.home().join(".bash_history"), "echo hello\n").unwrap();
    env.run(&["import", "bash"]);

    let mut command = env.atuin(&["history", "list", "--format", "{command} {bogus}"]);
    command.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn(command).wait();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains("format string caused a formatting error"), "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
}

#[rstest]
#[case::import(false)]
#[case::rebuild(true)]
fn history_has_planner_statistics(env: FreshEnv, #[case] rebuild: bool) {
    // Include a partial batch so the statistics must cover the final flush.
    std::fs::write(env.home().join(".bash_history"), "echo hello\n".repeat(101)).unwrap();
    env.run(&["import", "bash"]);

    let path = if rebuild {
        env.write_config("db_path = 'rebuilt.db'\n");
        env.run(&["store", "rebuild", "history"]);
        env.atuin_home().joined("rebuilt.db")
    } else {
        env.data_dir().joined("history.db")
    };

    let db = rusqlite::Connection::open(path).unwrap();
    let rows: i64 = db
        .query_row(
            "SELECT CAST(stat AS INTEGER) FROM sqlite_stat1
             WHERE tbl = 'history' AND idx = 'idx_history_command_timestamp'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 101);
}

/// The data dir and the paths in it agree on whether `data_dir` in config.toml or
/// `ATUIN_DATA_DIR` wins (the environment does).
#[rstest]
fn data_dir_and_the_paths_in_it_agree(env: FreshEnv, #[values(false, true)] env_var: bool) {
    let from_config = env.home().join("from-config");
    let from_env = env.home().join("from-env");
    env.write_config(&format!("data_dir = {:?}\n", from_config.display().to_string()));

    let resolved = |key: &str| {
        let mut command = env.atuin(&["config", "get", key, "--resolved"]);
        if env_var {
            command.env("ATUIN_DATA_DIR", &from_env);
        }
        let out = Process::spawn(command).wait();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        std::path::PathBuf::from(stdout(&out).trim())
    };

    let expected = if env_var {
        &from_env
    } else {
        &from_config
    };
    assert_eq!(&resolved("data_dir"), expected);
    assert_eq!(resolved("db_path"), expected.join("history.db"));
    assert_eq!(resolved("meta.db_path"), expected.join("meta.db"));
}

/// A relative path in config.toml lands beside config.toml, not in the directory Atuin runs in.
#[rstest]
fn relative_paths_resolve_next_to_config_toml(env: FreshEnv) {
    env.write_config("data_dir = \"relative-data\"\ndb_path = \"relative-history.db\"\n");
    let cwd = env.home().join("tmp");

    let mut command = env.atuin(&["history", "list"]);
    command.env("ATUIN_SESSION", SESSION).current_dir(&cwd);
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    assert!(env.atuin_home().joined("relative-data").joined("key").is_file());
    assert!(env.atuin_home().joined("relative-history.db").is_file());
    assert!(!cwd.join("relative-data").exists());
    assert!(!cwd.join("relative-history.db").exists());
}

/// `config get --resolved` prints a path as Atuin opens it, not as config.toml or Atuin's escaped
/// defaults write it.
#[rstest]
#[case::relative("db_path = \"relative.db\"", "db_path", "{atuin_home}/relative.db")]
#[case::variable("[meta]\ndb_path = \"$NAME.db\"", "meta.db_path", "{atuin_home}/atuin-test.db")]
#[case::log_file("[logs.search]\nfile = \"$NAME.log\"", "logs.search.file", "atuin-test.log")]
#[case::socket(
    "[daemon]\nsocket_path = \"atuin.sock\"",
    "daemon.socket_path",
    "{atuin_home}/atuin.sock"
)]
#[case::dollar_data_dir(
    "data_dir = \"{atuin_home}/price$$usd\"",
    "data_dir",
    "{atuin_home}/price$usd"
)]
#[case::dollar_default(
    "data_dir = \"{atuin_home}/price$$usd\"",
    "db_path",
    "{atuin_home}/price$usd/history.db"
)]
fn resolved_paths_print_as_opened(
    env: FreshEnv,
    #[case] config: &str,
    #[case] key: &str,
    #[case] expected: &str,
) {
    let atuin_home = env.atuin_home().display().to_string();
    env.write_config(&config.replace("{atuin_home}", &atuin_home));

    let mut command = env.atuin(&["config", "get", key, "--resolved"]);
    // The harness's private socket would win over config.toml's.
    command.env("NAME", "atuin-test").env_remove("ATUIN_DAEMON__SOCKET_PATH");
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out).trim(), expected.replace("{atuin_home}", &atuin_home));
}

/// An Atuin home on a read-only filesystem still lists and searches its history. Regression for
/// #2999.
#[rstest]
#[case::list(&["history", "list", "--cmd-only"])]
#[case::search(&["search", "--cmd-only", "read-only"])]
fn history_reads_from_a_read_only_home(env: FreshEnv, #[case] args: &[&str]) {
    env.record("echo read-only", SESSION, &env.home().join("tmp"));
    // A clean shutdown leaves each database's main file alone, with no WAL beside it to read
    // through.
    for db in ["history.db", "records.db"] {
        let path = env.data_dir().joined(db);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
        conn.close().map_err(|(_, e)| e).unwrap();
        assert!(!env.data_dir().joined(format!("{db}-wal")).exists(), "{db} kept its WAL");
    }

    let Some(_locked) = ReadOnlyTree::lock(&env.atuin_home()) else {
        return;
    };

    let mut command = env.atuin(args);
    command.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out).trim(), "echo read-only");
}

/// `--style` prints the entries `--cmd-only` does, in the same order, as JSON. `query` goes last
/// because `search` reads every word after it as part of the query.
#[rstest]
#[case::list(&["history", "list"], &[], "json")]
#[case::last(&["history", "last"], &[], "ndjson")]
#[case::search(&["search"], &["echo"], "ndjson")]
fn style_prints_the_same_entries_as_json(
    env: FreshEnv,
    #[case] subcommand: &[&str],
    #[case] query: &[&str],
    #[case] style: &str,
) {
    for command in ["echo first", "echo second"] {
        env.record(command, SESSION, &env.home().join("tmp"));
    }
    let run = |flags: &[&str]| {
        let mut command = env.atuin(&[subcommand, flags, query].concat());
        command.env("ATUIN_SESSION", SESSION);
        common::output(command)
    };

    let plain = run(&["--cmd-only"]);
    let json = run(&["--style", style]);

    let entries: Vec<serde_json::Value> = match style {
        "json" => serde_json::from_str(&json).unwrap(),
        _ => json.lines().map(|line| serde_json::from_str(line).unwrap()).collect(),
    };
    let commands: Vec<&str> =
        entries.iter().filter_map(|entry| entry["command"].as_str()).collect();
    assert_eq!(commands, plain.lines().collect::<Vec<_>>(), "{json}");
}

/// `--style json` prints `[]` when there is nothing to print, so a script can always parse it.
/// `search` keeps its no-match exit status of 1.
#[rstest]
#[case::list(&["history", "list"], &[], 0)]
#[case::last(&["history", "last"], &[], 0)]
#[case::search(&["search"], &["echo"], 1)]
fn style_json_prints_an_empty_array(
    env: FreshEnv,
    #[case] subcommand: &[&str],
    #[case] query: &[&str],
    #[case] code: i32,
) {
    let mut command = env.atuin(&[subcommand, &["--style", "json"], query].concat());
    command.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn(command).wait();

    assert_eq!(out.status.code(), Some(code), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out), "[]\n");
}

/// An install from before `$ATUIN_HOME` keeps its XDG data and config where they are.
#[rstest]
fn existing_xdg_install_is_used_in_place(env: FreshEnv) {
    let legacy_data = env.home().join(".local/share/atuin");
    let legacy_config = env.home().join(".config/atuin");
    std::fs::create_dir_all(&legacy_data).unwrap();
    std::fs::create_dir_all(&legacy_config).unwrap();
    let db_path = env.home().join("legacy-config-was-read.db");
    std::fs::write(
        legacy_config.joined("config.toml"),
        format!("db_path = {:?}\n", db_path.display().to_string()),
    )
    .unwrap();

    let mut command = env.atuin(&["history", "list"]);
    command.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    assert!(legacy_data.joined("key").is_file(), "key was not generated in the legacy data dir");
    assert!(db_path.is_file(), "the legacy config.toml was not read");
    assert!(!env.data_dir().exists(), "a new data dir was created alongside the legacy one");
    assert!(!env.atuin_home().joined("config.toml").exists());
}

/// `$ATUIN_HOME` holds a whole, separate installation, even alongside an install from before
/// `$ATUIN_HOME` that it would otherwise fall back to.
#[rstest]
fn atuin_home_holds_a_separate_install(env: FreshEnv, #[values(false, true)] xdg_install: bool) {
    let legacy_data = env.home().join(".local/share/atuin");
    let legacy_config = env.home().join(".config/atuin");
    if xdg_install {
        std::fs::create_dir_all(&legacy_data).unwrap();
        std::fs::create_dir_all(&legacy_config).unwrap();
        std::fs::write(legacy_config.joined("config.toml"), "").unwrap();
    }

    let profile = env.home().join("profile");
    let mut command = env.atuin(&["history", "list"]);
    command.env("ATUIN_SESSION", SESSION).env("ATUIN_HOME", &profile);
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    assert!(profile.join("data/key").is_file());
    assert!(profile.join("data/history.db").is_file());
    assert!(profile.join("config.toml").is_file());
    assert!(!env.data_dir().exists());
    assert!(!env.atuin_home().joined("config.toml").exists());
    assert!(!legacy_data.joined("key").exists(), "the legacy data dir was used");
}

#[rstest]
fn key_loads_but_never_generates(env: FreshEnv) {
    let out = Process::spawn(env.atuin(&["key"])).wait();
    assert!(!out.status.success(), "atuin key should fail before a key exists");
    assert!(!env.data_dir().joined("key").exists());

    let mut command = env.atuin(&["history", "list"]);
    command.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn(command).wait();
    assert!(out.status.success());

    let key = std::fs::read(env.data_dir().joined("key")).unwrap();
    let out = Process::spawn(env.atuin(&["key"])).wait();
    assert!(out.status.success());
    assert_eq!(std::fs::read(env.data_dir().joined("key")).unwrap(), key);
    assert_eq!(stdout(&out).split_whitespace().count(), 24, "expected a 24-word mnemonic");
}

#[rstest]
#[case::bash("bash")]
#[case::zsh("zsh")]
#[case::fish("fish")]
#[case::nu("nu")]
fn init_emits_shell_setup(env: FreshEnv, #[case] shell: &str) {
    let out = Process::spawn(env.atuin(&["init", shell])).wait();
    assert!(out.status.success());
    assert!(stdout(&out).contains("ATUIN_SESSION"));
}

/// A path setting Atuin can't use as written, or a SQLite URI in a database one, costs at most a
/// warning when the shell starts, never the shell's integration: `init` still prints it, and the
/// hooks it installs still record, quietly.
#[rstest]
#[case::unset_variable("[kv]\ndb_path = \"$ATUIN_E2E_UNSET/kv.db\"\n", Some("kv.db_path"))]
#[case::empty_path("[daemon]\npidfile_path = \"\"\n", Some("daemon.pidfile_path"))]
#[case::sqlite_memory("db_path = \":memory:\"\n", None)]
#[case::sqlite_uri("record_store_path = \"sqlite::memory:\"\n", None)]
fn unusual_path_settings_keep_the_shell_integration(
    env: FreshEnv,
    #[case] config: &str,
    #[case] warns_about: Option<&str>,
) {
    env.write_config(config);

    let init = Process::spawn(env.atuin(&["init", "zsh"])).wait();
    let init_stderr = String::from_utf8_lossy(&init.stderr);
    assert!(init.status.success(), "stderr: {init_stderr}");
    assert!(stdout(&init).contains("autoload -U add-zsh-hook"));
    match warns_about {
        Some(key) => {
            assert!(init_stderr.contains(key), "expected a warning about {key}: {init_stderr}");
        }
        None => assert!(init_stderr.is_empty(), "expected no warning: {init_stderr}"),
    }

    let mut start = env.atuin(&["history", "start", "--hook", "--", "ls"]);
    start.env("ATUIN_SESSION", SESSION);
    let start = Process::spawn(start).wait();
    assert!(start.status.success(), "stderr: {}", String::from_utf8_lossy(&start.stderr));
    assert!(!stdout(&start).trim().is_empty(), "the hook printed no history id");
    assert!(
        start.stderr.is_empty(),
        "the hook wasn't quiet: {}",
        String::from_utf8_lossy(&start.stderr)
    );
}

/// Running setup again replaces the existing Copilot history registrations instead of adding
/// a second set, and uninstall removes the new registrations.
#[cfg(feature = "ai")]
#[rstest]
fn setup_migrates_copilot_history_hooks(env: FreshEnv) {
    use serde_json::json;

    env.write_config("auto_sync = false\n[daemon]\nenabled = false\n");
    let path = env.home().join(".copilot/hooks/atuin.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let legacy = json!({"matcher": "^Bash$", "hooks": [{"type": "command", "exec": "/opt/atuin/bin/atuin", "args": ["hook", "copilot"]}]});
    std::fs::write(
        &path,
        json!({"version": 1, "hooks": {
            "PreToolUse": [legacy], "PostToolUse": [legacy], "PostToolUseFailure": [legacy]
        }})
        .to_string(),
    )
    .unwrap();
    // A fake executable is enough for setup's discovery; no real Copilot session is started.
    std::os::unix::fs::symlink("/bin/true", env.home().join("bin/copilot")).unwrap();

    let read =
        || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap();
    let setup = ["setup", "--only", "--agent-history", "--agents", "copilot"];
    env.run(&setup);
    let config = read();
    let hooks = config["hooks"].as_object().unwrap();
    assert_eq!(hooks.len(), 3);
    for stage in ["preToolUse", "postToolUse", "postToolUseFailure"] {
        let entries = hooks[stage].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["args"], json!(["hook", "copilot"]));
        assert_eq!(entries[0]["matcher"], "bash|powershell");
        assert!(entries[0]["exec"].is_string());
    }
    env.run(&setup);
    assert_eq!(read(), config);
    env.run(&["setup", "--only", "--no-agent-history", "--agents", "copilot"]);
    assert!(!path.exists());
}

/// Native Copilot payloads have to record completed commands, not merely exit successfully.
#[cfg(feature = "ai")]
#[rstest]
fn copilot_hooks_record_native_and_legacy_commands(env: FreshEnv) {
    use serde_json::json;

    env.write_config("auto_sync = false\nstore_failed = true\n[daemon]\nenabled = false\n");
    let session = "25e51fe0-710a-4dfe-973e-caf8e2629ad7";
    let events = [
        json!({"sessionId": session, "toolName": "bash", "toolArgs": {"command": "echo native"}}),
        json!({"sessionId": session, "toolName": "bash", "toolArgs": {"command": "echo native"}, "toolResult": {"resultType": "success", "textResultForLlm": "native\n<shellId: 0 completed with exit code 0>"}}),
        json!({"sessionId": session, "toolName": "powershell", "toolArgs": {"command": "Write-Output failure"}}),
        json!({"sessionId": session, "toolName": "powershell", "toolArgs": {"command": "Write-Output failure"}, "error": "Exit code 7"}),
        json!({"session_id": session, "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "echo legacy"}}),
        json!({"session_id": session, "hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_input": {"command": "echo legacy"}, "tool_result": {"result_type": "success", "text_result_for_llm": "legacy\n<shellId: 0 completed with exit code 0>"}}),
        json!({"sessionId": session, "toolName": "view", "toolArgs": {"path": "notes.txt"}}),
        json!({"sessionId": session, "toolName": "bash", "toolArgs": {"command": "sleep 30", "mode": "async"}}),
    ];
    let sent = env.home().join("event.json");
    for event in events {
        std::fs::write(&sent, event.to_string()).unwrap();
        let mut hook = env.atuin(&["hook", "copilot"]);
        hook.stdin(std::fs::File::open(&sent).unwrap());
        let out = Process::spawn(hook).wait();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stdout.is_empty(), "a history hook should not make a tool decision");
    }

    let mut list = env.atuin(&["history", "list", "--format", "{command}\t{exit}\t{author}"]);
    list.env("ATUIN_SESSION", SESSION);
    let list = common::output(list);
    let mut rows: Vec<_> = list.lines().collect();
    rows.sort_unstable();
    assert_eq!(rows, [
        "Write-Output failure\t7\tcopilot",
        "echo legacy\t0\tcopilot",
        "echo native\t0\tcopilot"
    ]);
}

#[rstest]
fn doctor_runs_on_fresh_install(env: FreshEnv) {
    let out = Process::spawn(env.atuin(&["doctor"])).wait();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout(&out).starts_with("Atuin Doctor"));
}

/// `gen-completions --out-dir` creates the directory and writes the completions under the
/// caller's umask, not Atuin's owner-only one, so they stay readable in a shared directory.
#[rstest]
fn gen_completions_out_dir_follows_the_callers_umask(env: FreshEnv) {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::process::CommandExt as _;

    use atuin_common::os::umask::Umask;

    // Not the usual 022, so a hard-coded 0755/0644 can't pass.
    const CALLER: Umask = Umask::from_bits(0o027);

    let mut command = env.atuin(&["gen-completions", "--shell", "bash", "--out-dir"]);
    command.arg(env.home().join("share/bash-completion/completions"));
    // SAFETY: `umask` is async-signal-safe and touches no memory of this process.
    unsafe {
        command.pre_exec(|| {
            CALLER.install_raw();
            Ok(())
        });
    }
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    let mode = |path| {
        let mode = std::fs::metadata(env.home().join(path)).unwrap().permissions().mode();
        (path, format!("{:o}", mode & 0o777))
    };
    let modes: Vec<_> = [
        "share",
        "share/bash-completion",
        "share/bash-completion/completions",
        "share/bash-completion/completions/atuin.bash",
    ]
    .map(mode)
    .into();
    let expected = [
        ("share", "750"),
        ("share/bash-completion", "750"),
        ("share/bash-completion/completions", "750"),
        ("share/bash-completion/completions/atuin.bash", "640"),
    ]
    .map(|(path, mode)| (path, mode.to_owned()));
    assert_eq!(modes, expected);
}

/// Before Zsh 5.3, `printf -v` prints its arguments and succeeds.
#[rstest]
#[case::with_printf_v("")]
#[case::without_printf_v("printf() { print -r -- \"$@\"; }\n")]
fn zsh_gets_a_session_id(env: FreshEnv, #[case] setup: &str) {
    let script = format!("{setup}eval \"$(atuin init zsh)\"\nprint -r -- \"id=$ATUIN_SESSION\"");
    let mut command = std::process::Command::new("zsh");
    command.args(["-fc", &script]).env_clear().envs(env.env_vars());
    let out = match command.output() {
        Ok(out) => out,
        Err(err) => {
            let required = atuin_common::env::var_os("ATUIN_E2E_REQUIRE_SHELLS").is_some();
            assert!(!required, "Zsh did not start: {err}");
            eprintln!("skipping: Zsh did not start: {err}");
            return;
        }
    };

    let stdout = stdout(&out);
    let id = stdout.trim_end().strip_prefix("id=");
    let id = id.unwrap_or_else(|| panic!("the shell printed more than its id: {stdout:?}"));
    let id = uuid::Uuid::parse_str(id).unwrap_or_else(|err| panic!("{err}: {stdout:?}"));
    assert_eq!(id.get_version_num(), 7);
}

/// The reader of a pipe can leave early, as `head` does.
#[rstest]
fn a_closed_stdout_is_not_a_crash(
    env: FreshEnv,
    #[values(
        &["doctor"],
        &["init", "zsh"],
        &["info"],
        &["config", "print"],
        &["stats"],
        &["store", "status"],
        &["default-config"],
        &["gen-completions", "--shell", "zsh"],
        &["contributors"],
        &["history", "list"],
        &["--help"]
    )]
    args: &[&str],
) {
    std::fs::write(env.home().join(".bash_history"), "echo hello\n").unwrap();
    env.run(&["import", "bash"]);

    let mut command = env.atuin(args);
    command.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn_with_closed_stdout(command).wait();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(matches!(out.status.code(), Some(0 | 141)), "{:?}: {stderr}", out.status);
    assert!(!stderr.contains("Broken pipe"), "stderr: {stderr}");
}
