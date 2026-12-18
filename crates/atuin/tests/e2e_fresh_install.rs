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

    assert!(!env.data_dir().joined("key").exists(), "history list should not generate a key");
    assert!(env.data_dir().joined("store.db").is_file());
    assert!(!env.data_dir().joined("history.db").exists());
    assert!(!env.data_dir().joined("kv.db").exists());
    assert!(!env.data_dir().joined("scripts.db").exists());
    assert!(!env.data_dir().joined("threads.db").exists());
    assert!(!env.data_dir().joined("legacy").exists());
    assert!(env.atuin_home().joined("config.toml").is_file());
    assert!(!env.home().join(".local/share/atuin").exists());
    assert!(!env.home().join(".config/atuin").exists());
}

/// The step that changed history in bulk before a test reads the planner statistics.
#[derive(Debug, Clone, Copy)]
enum BulkChange {
    Import,
    Rebuild,
}

#[rstest]
fn history_has_planner_statistics(
    env: FreshEnv,
    #[values(BulkChange::Import, BulkChange::Rebuild)] change: BulkChange,
) {
    // Include a partial batch so the statistics must cover the final flush.
    std::fs::write(env.home().join(".bash_history"), "echo hello\n".repeat(101)).unwrap();
    env.run(&["import", "bash"]);

    let db = rusqlite::Connection::open(env.data_dir().joined("store.db")).unwrap();
    match change {
        BulkChange::Import => {}
        BulkChange::Rebuild => {
            db.execute_batch("DELETE FROM sqlite_stat1").unwrap();
            env.run(&["store", "rebuild", "history"]);
        }
    }

    let rows: i64 = db
        .query_row(
            "SELECT CAST(stat AS INTEGER) FROM sqlite_stat1
             WHERE tbl = 'history_entries' AND idx = 'idx_history_active_command_hash_timestamp'",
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
    assert_eq!(resolved("record_store_path"), expected.join("records.db"));
    assert_eq!(resolved("meta.db_path"), expected.join("meta.db"));
}

/// A relative path in config.toml lands beside config.toml, not in the directory Atuin runs in.
#[rstest]
fn relative_paths_resolve_next_to_config_toml(env: FreshEnv) {
    env.write_config("data_dir = \"relative-data\"\n[meta]\ndb_path = \"relative-meta.db\"\n");
    let cwd = env.home().join("tmp");

    let mut command = env.atuin(&["history", "list"]);
    command.env("ATUIN_SESSION", SESSION).current_dir(&cwd);
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    assert!(env.atuin_home().joined("relative-data").joined("store.db").is_file());
    assert!(env.atuin_home().joined("relative-meta.db").is_file());
    assert!(!cwd.join("relative-data").exists());
    assert!(!cwd.joined("relative-meta.db").exists());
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
    assert!(!env.data_dir().joined("history.db").exists());
    // A clean shutdown leaves `store.db` alone, without a WAL beside it to read through.
    let path = env.data_dir().joined("store.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
    conn.close().map_err(|(_, e)| e).unwrap();
    assert!(!env.data_dir().joined("store.db-wal").exists(), "store.db kept its WAL");

    let Some(_locked) = ReadOnlyTree::lock(&env.atuin_home()) else {
        return;
    };

    let mut command = env.atuin(args);
    command.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(stdout(&out).trim(), "echo read-only");
}

/// `atuin info` runs on a read-only home whose data directory holds neither `store.db` nor
/// `meta.db`, because no command has opened it yet. The host id shows as unknown.
#[rstest]
fn info_runs_on_a_read_only_home_without_databases(env: FreshEnv) {
    env.write_config("");
    std::fs::create_dir_all(env.data_dir()).unwrap();
    let Some(_locked) = ReadOnlyTree::lock(&env.atuin_home()) else {
        return;
    };

    let out = Process::spawn(env.atuin(&["info"])).wait();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout(&out).contains("host id: unknown"), "{}", stdout(&out));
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
    let meta_path = env.home().join("legacy-config-was-read.db");
    std::fs::write(
        legacy_config.joined("config.toml"),
        format!("[meta]\ndb_path = {:?}\n", meta_path.display().to_string()),
    )
    .unwrap();

    let mut command = env.atuin(&["history", "list"]);
    command.env("ATUIN_SESSION", SESSION);
    let out = Process::spawn(command).wait();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    assert!(legacy_data.joined("store.db").is_file(), "store.db was not created in the legacy dir");
    assert!(meta_path.is_file(), "the legacy config.toml was not read");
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

    assert!(profile.join("data/store.db").is_file());
    assert!(profile.join("data/meta.db").is_file());
    assert!(!profile.join("data/history.db").exists());
    assert!(!profile.join("data/legacy").exists());
    assert!(profile.join("config.toml").is_file());
    assert!(!env.data_dir().exists());
    assert!(!env.atuin_home().joined("config.toml").exists());
    assert!(!legacy_data.join("store.db").exists(), "the legacy data dir was used");
    assert!(!legacy_data.joined("meta.db").exists(), "the legacy data dir was used");
}

#[rstest]
fn key_loads_but_never_generates(env: FreshEnv) {
    let out = Process::spawn(env.atuin(&["key"])).wait();
    assert!(!out.status.success(), "atuin key should fail before a key exists");
    assert!(!env.data_dir().joined("key").exists());

    std::fs::create_dir_all(env.data_dir()).unwrap();
    let key_path = env.data_dir().joined("key");
    atuin_common::encryption::paseto_v4::Key::generate().try_write_path(&key_path).unwrap();

    let key = std::fs::read(&key_path).unwrap();
    let out = Process::spawn(env.atuin(&["key"])).wait();
    assert!(out.status.success());
    assert_eq!(std::fs::read(&key_path).unwrap(), key);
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
