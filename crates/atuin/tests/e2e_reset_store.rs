//! `atuin login --reset-store` against an in-process sync server: a machine whose key can't read
//! the account's synced data deletes that data and starts the account over with its own key.

#![cfg(all(unix, feature = "daemon", feature = "ai", feature = "sync"))]

mod common;

#[allow(dead_code, reason = "shared with the AI session tests")]
#[path = "common/agents.rs"]
mod agents;
#[allow(dead_code, reason = "shared with the AI session tests")]
#[path = "common/ai.rs"]
mod ai;
#[allow(dead_code, reason = "shared with the other e2e test binaries")]
#[path = "common/pty.rs"]
mod pty;
#[allow(dead_code, reason = "shared with the other e2e test binaries")]
#[path = "common/shell.rs"]
mod shell;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Output, Stdio};

use ai::{Machine, SyncServer, failed, succeeded};
use atuin_common::path::PathBufExt as _;
use common::{Process, SESSION, marker, output};
use pty::PtyShell;
use rstest::{fixture, rstest};

/// What `atuin sync` says when the local key can't read the synced data.
const WRONG_KEY: &str = "does not match the data on the server";

/// What `atuin status` says on a machine that isn't logged in.
const NOT_LOGGED_IN: &str = "You are not logged in to a sync server";

/// An account on a sync server, a machine of the account that has synced a marker command, and a
/// machine that isn't logged in and has a marker command and a key of its own.
struct Accounts {
    server: SyncServer,
    one: Machine,
    one_marker: String,
    fresh: Machine,
    fresh_marker: String,
}

#[fixture]
fn accounts() -> Accounts {
    let server = SyncServer::start();

    let one = Machine::registered(&server);
    let one_marker = marker();
    one.env.record(&format!("echo {one_marker}"), SESSION, one.home());
    one.run(&["sync"]);

    let fresh = Machine::logged_out(&server);
    let fresh_marker = marker();
    fresh.env.record(&format!("echo {fresh_marker}"), SESSION, fresh.home());

    Accounts {
        server,
        one,
        one_marker,
        fresh,
        fresh_marker,
    }
}

/// `atuin args` on `machine` with stdin closed, as a script runs it.
fn run_unattended(machine: &Machine, args: &[&str]) -> Output {
    let mut command = machine.atuin(args);
    command.stdin(Stdio::null());
    Process::spawn(command).wait()
}

/// `atuin login` on `machine` into the account of `account` with `key` and any `extra` arguments.
fn login(machine: &Machine, account: &Machine, key: &str, extra: &[&str]) -> Output {
    let user = account.user();
    let args = [&["login", "-u", &user, "-p", &user, "-k", key], extra].concat();
    run_unattended(machine, &args)
}

/// `atuin login --reset-store` on a terminal on `machine`, into the account of `account` with
/// `key`.
fn reset_on_terminal(machine: &Machine, account: &Machine, key: &str) -> PtyShell {
    let user = account.user();
    on_terminal(machine, &["login", "-u", &user, "-p", &user, "-k", key, "--reset-store"])
}

/// `atuin args` on a terminal on `machine`.
fn on_terminal(machine: &Machine, args: &[&str]) -> PtyShell {
    let args: Vec<String> = args.iter().map(|&arg| arg.to_owned()).collect();
    let vars = BTreeMap::from([("PATH".to_owned(), machine.path_var())]);
    PtyShell::spawn(Path::new(env!("CARGO_BIN_EXE_atuin")), &args, &machine.env, &vars)
}

/// Answer the confirmation prompt of the `atuin login` in `pty` with `answer`.
fn answer_confirmation(pty: &PtyShell, answer: &str) {
    pty.wait_for(CONFIRM_PROMPT);
    pty.send(answer.as_bytes());
    pty.send_enter();
}

/// What the user types to confirm the reset of `account`'s account.
fn confirmation_for(account: &Machine) -> String {
    format!("delete {}", account.user())
}

/// The screen after the program in `pty` exits: `Ok` if the program succeeded, and `Err` if the
/// program failed.
fn finish(mut pty: PtyShell) -> Result<String, String> {
    let status = pty.wait_for_exit();
    let screen = pty.screen();
    if status.success() {
        Ok(screen)
    } else {
        Err(screen)
    }
}

/// The prompt where `atuin login` asks the user to type `delete` and the username.
const CONFIRM_PROMPT: &str = "to delete all of your synced data and start over";

fn key_of(machine: &Machine) -> String {
    machine.run(&["key", "--base64"]).trim().to_owned()
}

/// Every command in `machine`'s history.
fn history_of(machine: &Machine) -> String {
    let mut command = machine.atuin(&["history", "list", "--cmd-only"]);
    command.env("ATUIN_SESSION", SESSION);
    output(command)
}

#[rstest]
fn reset_store_flag_replaces_the_remote(accounts: Accounts) {
    let Accounts {
        server,
        one,
        one_marker,
        fresh,
        fresh_marker,
    } = accounts;
    let fresh_key = key_of(&fresh);

    let pty = reset_on_terminal(&fresh, &one, &fresh_key);
    answer_confirmation(&pty, &confirmation_for(&one));
    finish(pty).unwrap();
    succeeded(&run_unattended(&fresh, &["sync"]));

    let one_sync = failed(&run_unattended(&one, &["sync"]));
    assert!(one_sync.contains(WRONG_KEY), "`atuin sync` on one said:\n{one_sync}");

    let third = Machine::logged_in(&server, &one, &fresh_key);
    third.run(&["sync"]);
    let history = history_of(&third);
    assert!(history.contains(&fresh_marker), "fresh's command is missing:\n{history}");
    assert!(!history.contains(&one_marker), "one's command survived the reset:\n{history}");
}

#[rstest]
fn wrong_key_without_the_flag_keeps_the_remote(accounts: Accounts) {
    let Accounts { one, fresh, .. } = accounts;
    let fresh_key = key_of(&fresh);

    let refused = failed(&login(&fresh, &one, &fresh_key, &[]));
    assert!(refused.contains("atuin login --reset-store"), "`atuin login` said:\n{refused}");
    let status = failed(&run_unattended(&fresh, &["status"]));
    assert!(status.contains(NOT_LOGGED_IN), "`atuin status` on fresh said:\n{status}");

    succeeded(&run_unattended(&one, &["sync"]));
}

#[rstest]
fn blank_key_without_the_flag_keeps_the_remote(accounts: Accounts) {
    let Accounts {
        server,
        one,
        one_marker,
        fresh,
        ..
    } = accounts;

    let user = one.user();
    let pty = on_terminal(&fresh, &["login", "-u", &user, "-p", &user]);
    pty.wait_for("blank to use existing key file");
    pty.send_enter();
    pty.wait_for("blank to log out and cancel");
    pty.send_enter();
    let refused = finish(pty).unwrap_err();
    assert!(refused.contains("atuin login --reset-store"), "`atuin login` said:\n{refused}");
    assert!(!refused.contains(CONFIRM_PROMPT), "`atuin login` said:\n{refused}");
    let status = failed(&run_unattended(&fresh, &["status"]));
    assert!(status.contains(NOT_LOGGED_IN), "`atuin status` on fresh said:\n{status}");

    assert_remote_holds(&server, &one, &key_of(&one), &one_marker);
}

#[rstest]
fn blank_key_without_a_key_file_generates_one(accounts: Accounts) {
    let Accounts { server, one, .. } = accounts;
    let new = Machine::logged_out(&server);
    let user = one.user();
    let args = ["login", "-u", &user, "-p", &user];

    let pty = on_terminal(&new, &args);
    pty.wait_for("blank to generate a new key");
    pty.send_enter();
    pty.wait_for("blank to log out and cancel");
    pty.send_enter();
    let refused = finish(pty).unwrap_err();
    assert!(refused.contains("a new key has been generated"), "`atuin login` said:\n{refused}");
    assert!(refused.contains("atuin login --reset-store"), "`atuin login` said:\n{refused}");

    let pty = on_terminal(&new, &args);
    pty.wait_for("blank to use existing key file");
}

#[rstest]
fn reset_store_flag_with_the_right_key_keeps_the_remote(accounts: Accounts) {
    let Accounts {
        one,
        one_marker,
        fresh,
        ..
    } = accounts;
    let one_key = key_of(&one);

    finish(reset_on_terminal(&fresh, &one, &one_key)).unwrap();
    fresh.run(&["sync"]);

    let history = history_of(&fresh);
    assert!(history.contains(&one_marker), "one's command is missing:\n{history}");
}

/// What `atuin login --reset-store` says when this machine holds records that its key can't read.
const UNREADABLE_LOCAL: &str = "contains local undecryptable records";

/// What `atuin login --reset-store` says when the sync mode can't upload.
const CANNOT_UPLOAD: &str = "Set `sync.mode` to `full` or `upload`";

/// Assert that a new machine that logs into `account`'s account with `key` finds `marker` in the
/// synced history.
fn assert_remote_holds(server: &SyncServer, account: &Machine, key: &str, marker: &str) {
    let reader = Machine::logged_in(server, account, key);
    succeeded(&run_unattended(&reader, &["sync"]));
    let history = history_of(&reader);
    assert!(history.contains(marker), "the remote lost {marker}:\n{history}");
}

/// `one` after it loses its key file and its restarted daemon generates a new key: the store holds
/// a command under the old key and `new_marker` under the new key, and `one` is logged out.
struct LostKey {
    server: SyncServer,
    one: Machine,
    one_marker: String,
    old_key: String,
    new_marker: String,
    new_key: String,
}

#[fixture]
fn lost_key(accounts: Accounts) -> LostKey {
    let Accounts {
        server,
        mut one,
        one_marker,
        ..
    } = accounts;
    let old_key = key_of(&one);

    one.stop_daemon();
    fs::remove_file(one.data_dir().joined("key")).unwrap();
    one.start_daemon();
    let new_marker = marker();
    one.env.record(&format!("echo {new_marker}"), SESSION, one.home());
    let new_key = key_of(&one);
    assert_ne!(old_key, new_key, "the daemon didn't generate a new key");
    succeeded(&run_unattended(&one, &["logout"]));

    LostKey {
        server,
        one,
        one_marker,
        old_key,
        new_marker,
        new_key,
    }
}

#[rstest]
fn reset_store_after_a_purge_leaves_a_readable_remote(lost_key: LostKey) {
    let LostKey {
        server,
        one,
        one_marker,
        new_marker,
        new_key,
        ..
    } = lost_key;

    succeeded(&run_unattended(&one, &["store", "purge"]));
    let pty = reset_on_terminal(&one, &one, &new_key);
    answer_confirmation(&pty, &confirmation_for(&one));
    finish(pty).unwrap();

    let third = Machine::logged_in(&server, &one, &new_key);
    succeeded(&run_unattended(&third, &["sync"]));
    let history = history_of(&third);
    assert!(history.contains(&new_marker), "one's new command is missing:\n{history}");
    assert!(!history.contains(&one_marker), "one's old command survived the reset:\n{history}");
}

#[rstest]
fn reset_store_refuses_unreadable_local_records(lost_key: LostKey) {
    let LostKey {
        server,
        one,
        one_marker,
        old_key,
        new_key,
        ..
    } = lost_key;

    let pty = reset_on_terminal(&one, &one, &new_key);
    answer_confirmation(&pty, &confirmation_for(&one));
    let refused = finish(pty).unwrap_err();
    assert!(refused.contains(UNREADABLE_LOCAL), "`atuin login` said:\n{refused}");
    assert!(refused.contains("atuin store purge"), "`atuin login` said:\n{refused}");
    let status = failed(&run_unattended(&one, &["status"]));
    assert!(status.contains(NOT_LOGGED_IN), "`atuin status` on one said:\n{status}");

    assert_remote_holds(&server, &one, &old_key, &one_marker);
}

#[rstest]
fn reset_store_refuses_download_mode(accounts: Accounts) {
    let Accounts {
        server,
        one,
        one_marker,
        fresh,
        ..
    } = accounts;
    let config = fs::read_to_string(fresh.env.config_file()).unwrap();
    fresh.env.write_config(&format!("{config}\n[sync]\nmode = \"download\"\n"));
    let fresh_key = key_of(&fresh);

    let refused = finish(reset_on_terminal(&fresh, &one, &fresh_key)).unwrap_err();
    assert!(refused.contains(CANNOT_UPLOAD), "`atuin login` said:\n{refused}");
    let status = failed(&run_unattended(&fresh, &["status"]));
    assert!(status.contains(NOT_LOGGED_IN), "`atuin status` on fresh said:\n{status}");

    assert_remote_holds(&server, &one, &key_of(&one), &one_marker);
}

#[rstest]
fn reset_store_flag_needs_a_terminal(accounts: Accounts) {
    let Accounts {
        server,
        one,
        one_marker,
        fresh,
        ..
    } = accounts;

    let refused = failed(&login(&fresh, &one, &key_of(&fresh), &["--reset-store"]));
    assert!(refused.contains("must be run from a terminal"), "`atuin login` said:\n{refused}");
    let status = failed(&run_unattended(&fresh, &["status"]));
    assert!(status.contains(NOT_LOGGED_IN), "`atuin status` on fresh said:\n{status}");

    assert_remote_holds(&server, &one, &key_of(&one), &one_marker);
}

#[rstest]
fn declining_the_reset_keeps_the_remote(accounts: Accounts) {
    let Accounts {
        server,
        one,
        one_marker,
        fresh,
        ..
    } = accounts;

    let pty = reset_on_terminal(&fresh, &one, &key_of(&fresh));
    answer_confirmation(&pty, "delete");
    let declined = finish(pty).unwrap_err();
    assert!(declined.contains("Nothing was deleted"), "`atuin login` said:\n{declined}");
    let status = failed(&run_unattended(&fresh, &["status"]));
    assert!(status.contains(NOT_LOGGED_IN), "`atuin status` on fresh said:\n{status}");

    assert_remote_holds(&server, &one, &key_of(&one), &one_marker);
}

#[rstest]
fn generated_key_refuses_unreadable_local_records(accounts: Accounts) {
    let Accounts {
        server,
        one,
        one_marker,
        fresh,
        ..
    } = accounts;
    // `key_of` makes sure that `fresh` has a key before the key file goes missing.
    key_of(&fresh);
    fs::remove_file(fresh.data_dir().joined("key")).unwrap();

    let user = one.user();
    let pty = on_terminal(&fresh, &["login", "-u", &user, "-p", &user]);
    pty.wait_for("Please enter encryption key");
    pty.send_enter();
    let refused = finish(pty).unwrap_err();
    assert!(
        refused.contains("this machine contains existing encrypted records"),
        "`atuin login` said:\n{refused}"
    );
    assert!(refused.contains("atuin store purge"), "`atuin login` said:\n{refused}");
    let status = failed(&run_unattended(&fresh, &["status"]));
    assert!(status.contains(NOT_LOGGED_IN), "`atuin status` on fresh said:\n{status}");

    assert_remote_holds(&server, &one, &key_of(&one), &one_marker);
}
