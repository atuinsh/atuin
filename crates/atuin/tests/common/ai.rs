//! Machines running atuin with AI session capture on, and a sync server between them.
//!
//! A [`Machine`] is a temporary home with its own daemon, data and host id, the agents of
//! [`agents`](crate::agents) laid out in it and stand-ins for their executables in its `PATH`.
//! Two machines given the same [`SyncServer`] share one account, so what one captures the other's
//! daemon syncs down, as on two computers.

use std::net::SocketAddr;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use atuin_daemon::AiClient;
use atuin_daemon::grpc::ai::session::pb::TailSessionsEvent;
use futures_util::{FutureExt as _, StreamExt as _};
use serde_json::Value;
use tempfile::TempDir;

use crate::agents::{Agent, install_fakes};
use crate::common::{FreshEnv, Process, TIMEOUT, output};

/// An atuin sync server on a port of its own, run on a runtime of its own so the blocking tests
/// that use it never starve it.
pub struct SyncServer {
    pub address: String,
    _dir: TempDir,
    runtime: Option<tokio::runtime::Runtime>,
}

impl SyncServer {
    pub fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let settings = atuin_server::Settings {
            host: "127.0.0.1".to_owned(),
            port: 0,
            path: String::new(),
            open_registration: true,
            max_record_size: atuin_common::units::ByteSize::b(1024 * 1024 * 1024),
            max_request_size: atuin_common::units::ByteSize::mib(64),
            register_webhook_url: None,
            register_webhook_username: String::new(),
            db_settings: atuin_server::db::DbSettings {
                db_uri: format!("sqlite://{}", dir.path().join("server.db").display())
                    .parse()
                    .unwrap(),
                db_password_file: None,
            },
            metrics: atuin_server::settings::Metrics::default(),
            trusted_proxies: Vec::new(),
            trusted_proxy_header: atuin_server::Settings::DEFAULT_TRUSTED_PROXY_HEADER,
            fake_version: None,
        };
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        runtime.spawn(async move {
            atuin_server::launch_with_tcp_listener(settings, listener, std::future::pending())
                .await
                .expect("sync server failed");
        });
        let server = Self {
            address: format!("http://{addr}"),
            _dir: dir,
            runtime: Some(runtime),
        };
        wait("the sync server", || std::net::TcpStream::connect(addr).is_ok());
        server
    }
}

impl Drop for SyncServer {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Poll `check` until it gives a value, and return that; after [`TIMEOUT`], fail with what it
/// last said was missing.
pub fn wait_for<T>(what: &str, mut check: impl FnMut() -> Result<T, String>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match check() {
            Ok(value) => return value,
            Err(why) => assert!(Instant::now() < deadline, "timed out waiting for {what}: {why}"),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Poll `ready` until it holds, failing after [`TIMEOUT`].
pub fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    wait_for(what, || {
        if ready() {
            Ok(())
        } else {
            Err(String::new())
        }
    });
}

/// The daemon's stream of what it stores of sessions, as `atuin threads tail` follows it.
pub struct Tail {
    runtime: tokio::runtime::Runtime,
    events: tonic::Streaming<TailSessionsEvent>,
}

impl Tail {
    /// How long to go without an event before saying what the test is still waiting for.
    const QUIET: Duration = Duration::from_secs(10);

    /// Follow the daemon listening on `socket`, from now on.
    pub fn follow(socket: &Path) -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let events = runtime
            .block_on(async { AiClient::new(socket.to_owned()).await?.tail_sessions(None).await })
            .unwrap();
        Self { runtime, events }
    }

    /// Wait for `check` to give a value, checking again each time the daemon stores something.
    ///
    /// This has no deadline: nextest bounds the whole test. What `check` last said was missing is
    /// printed whenever the daemon goes quiet, so a test stopped there says why.
    pub fn wait_for<T>(mut self, what: &str, mut check: impl FnMut() -> Result<T, String>) -> T {
        loop {
            // The daemon sends an event after storing what it is about, and this follows it
            // since before the first check, so nothing is stored unseen between two checks.
            let why = match check() {
                Ok(value) => return value,
                Err(why) => why,
            };
            let next = self.runtime.block_on(async {
                let next = tokio::time::timeout(Self::QUIET, self.events.next()).await;
                // One check covers everything that has arrived by now.
                while let Some(Some(Ok(_))) = self.events.next().now_or_never() {}
                next
            });
            match next {
                Ok(Some(Ok(_))) => {}
                Ok(ended) => panic!("the daemon stopped, waiting for {what}: {ended:?}\n{why}"),
                Err(_) => eprintln!("still waiting for {what}: {why}"),
            }
        }
    }
}

/// One computer: a home, a daemon capturing sessions, and the agents' executables.
pub struct Machine {
    pub env: FreshEnv,
    /// The agents' stand-ins. Not in the temporary home: that may be on a filesystem that runs
    /// nothing.
    bin: TempDir,
    daemon: Option<Process>,
}

/// Cargo's scratch directory for integration tests, made if it isn't there: a test archive run in
/// a fresh checkout has none.
///
/// Executables can run from this directory. The system temp directory can be mounted `noexec`. For
/// example, CI's `/dev/shm` is mounted `noexec`.
pub fn target_tmp() -> &'static Path {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(dir).unwrap();
    dir
}

/// Where a test keeps what both machines see, like a checkout at the same path on each: a
/// session's working directory has to exist on the machine resuming it for the agent to start
/// there.
pub fn shared_dir() -> TempDir {
    tempfile::Builder::new().prefix("project-").tempdir_in(target_tmp()).unwrap()
}

impl Machine {
    /// A machine on its own, syncing nowhere.
    pub fn new() -> Self {
        Self::with_config("", "enabled = true\n")
    }

    /// A machine syncing nowhere with the settings `top` (top-level keys, then any tables) and
    /// the `[threads]` settings `threads`.
    pub fn with_config(top: &str, threads: &str) -> Self {
        Self::configured(None, top, threads)
    }

    /// A machine with the settings `top` and `[threads]` settings `threads`, syncing through the server at
    /// `sync`, if any: its daemon syncing every so many seconds, or (0) never.
    fn configured(sync: Option<(&str, u32)>, top: &str, threads: &str) -> Self {
        let env = FreshEnv::new();
        let bin = tempfile::Builder::new().prefix("bin-").tempdir_in(target_tmp()).unwrap();
        install_fakes(bin.path(), &Agent::ALL);
        for agent in Agent::ALL {
            agent.install(env.home());
        }
        let (auto_sync, address, frequency) = match sync {
            Some((address, frequency)) => (
                true,
                format!("sync_address = \"{address}\"\n"),
                format!("sync_frequency = {frequency}\n"),
            ),
            None => (false, String::new(), String::new()),
        };
        env.write_config(&format!(
            "auto_sync = {auto_sync}\n{address}{top}[daemon]\nenabled = true\nautostart = \
             false\n{frequency}[threads]\n{threads}"
        ));
        // Finish migrations before the daemon and the commands race for the databases.
        env.run(&["store", "status"]);
        Self {
            env,
            bin,
            daemon: None,
        }
    }

    /// Two machines of one account on `server`, their daemons running and syncing as often as
    /// they can.
    pub fn pair(server: &SyncServer) -> (Self, Self) {
        Self::pair_syncing(server, 1, "enabled = true\n")
    }

    /// Two machines of one account on `server` with the `[threads]` settings `threads`, their daemons
    /// running: the first's syncing as often as it can, the second's every `sync_frequency`
    /// seconds, or (0) never.
    pub fn pair_syncing(server: &SyncServer, sync_frequency: u32, threads: &str) -> (Self, Self) {
        Self::pair_as(server, sync_frequency, [threads, threads])
    }

    /// [`Self::pair_syncing`], each machine with its own `[threads]` settings.
    pub fn pair_as(server: &SyncServer, sync_frequency: u32, threads: [&str; 2]) -> (Self, Self) {
        let one = Self::syncing(server, None, 1, threads[0]);
        let key = one.run(&["key", "--base64"]).trim().to_owned();
        let two = Self::syncing(server, Some((&one, &key)), sync_frequency, threads[1]);
        (one, two)
    }

    /// A machine that registers a new account on `server`, its daemon never syncing.
    pub fn registered(server: &SyncServer) -> Self {
        Self::syncing(server, None, 0, "enabled = true\n")
    }

    /// A machine that logs into `account`'s account on `server` with `key`, its daemon never
    /// syncing.
    pub fn logged_in(server: &SyncServer, account: &Self, key: &str) -> Self {
        Self::syncing(server, Some((account, key)), 0, "enabled = true\n")
    }

    /// A machine configured to sync through `server` that isn't logged in and runs no daemon.
    pub fn logged_out(server: &SyncServer) -> Self {
        Self::configured(Some((&server.address, 0)), "", "enabled = true\n")
    }

    /// A machine syncing through `server`, its daemon every `sync_frequency` seconds, with the
    /// `[threads]` settings `threads`: registering a new account, or logging into `login`'s with its key.
    /// Logged in before its daemon starts, which keeps the key it starts with.
    fn syncing(
        server: &SyncServer,
        login: Option<(&Self, &str)>,
        sync_frequency: u32,
        threads: &str,
    ) -> Self {
        let mut machine = Self::configured(Some((&server.address, sync_frequency)), "", threads);
        match login {
            None => {
                let user = machine.user();
                machine.run(&[
                    "register",
                    "-u",
                    &user,
                    "-e",
                    &format!("{user}@example.com"),
                    "-p",
                    &user,
                ]);
            }
            Some((other, key)) => {
                let user = other.user();
                machine.run(&["login", "-u", &user, "-p", &user, "-k", key]);
            }
        }
        machine.start_daemon();
        machine
    }

    /// The account name this machine registers, and the password: unique to the home.
    pub fn user(&self) -> String {
        let name = self.env.home().file_name().unwrap().to_string_lossy();
        name.replace(|c: char| !c.is_ascii_alphanumeric(), "")
    }

    pub fn home(&self) -> &Path {
        self.env.home()
    }

    /// This machine's `PATH`: the agents' stand-ins first.
    pub fn path_var(&self) -> String {
        format!("{}:{}", self.bin.path().display(), self.env.path_var())
    }

    /// `atuin args` on this machine, finding the agents' stand-ins in its `PATH`.
    pub fn atuin(&self, args: &[&str]) -> Command {
        let mut command = self.env.atuin(args);
        command.env("PATH", self.path_var());
        // The harness turns automatic sync off for every command; the config decides here.
        command.env_remove("ATUIN_AUTO_SYNC");
        command
    }

    pub fn run(&self, args: &[&str]) -> String {
        output(self.atuin(args))
    }

    pub fn start_daemon(&mut self) {
        assert!(self.daemon.is_none(), "the daemon is already running");
        let mut daemon = self.atuin(&["daemon", "start", "--show-logs"]);
        // `ATUIN_E2E_LOG` sets what the daemons log, as `ATUIN_LOG` does, for a failure to show.
        if let Some(filter) = atuin_common::env::var_os("ATUIN_E2E_LOG") {
            daemon.env("ATUIN_LOG", filter);
        }
        let daemon = Process::spawn(daemon);
        let socket = self.env.socket();
        wait("the daemon", || socket.exists());
        self.daemon = Some(daemon);
        // `threads` commands wait for its first replay of the store, so once one answers, the
        // daemon is capturing.
        self.sessions();
    }

    pub fn stop_daemon(&mut self) {
        let daemon = self.daemon.take().expect("the daemon isn't running");
        self.run(&["daemon", "stop"]);
        let socket = self.env.socket();
        wait("the daemon to stop", || !socket.exists());
        drop(daemon);
    }

    /// The files the daemon has open, by their real paths.
    pub fn daemon_open_files(&self) -> Vec<PathBuf> {
        let pid = self.daemon.as_ref().expect("the daemon isn't running").child.id();
        let fds = PathBuf::from(format!("/proc/{pid}/fd"));
        if fds.is_dir() {
            return std::fs::read_dir(fds)
                .unwrap()
                .flatten()
                .filter_map(|fd| std::fs::read_link(fd.path()).ok())
                .collect();
        }
        // No `/proc` (macOS): `lsof` names each open file on a line of its own, after an `n`.
        let listed = Command::new("lsof").args(["-Fn", "-p", &pid.to_string()]).output().unwrap();
        String::from_utf8_lossy(&listed.stdout)
            .lines()
            .filter_map(|line| line.strip_prefix('n'))
            .map(PathBuf::from)
            .collect()
    }

    /// The daemon's log so far, for a failure message.
    pub fn logs(&self) -> String {
        self.daemon.as_ref().map(Process::logs).unwrap_or_default()
    }

    /// Every session the daemon has, as `atuin threads list` gives them.
    pub fn sessions(&self) -> Vec<Value> {
        let list = self.run(&["threads", "list", "--style", "json"]);
        serde_json::from_str::<Value>(&list).unwrap().as_array().unwrap().clone()
    }

    /// The session `id` (the agent's), as `atuin threads list` gives it.
    pub fn session(&self, id: &str) -> Option<Value> {
        self.sessions().into_iter().find(|s| s["session_id"] == id)
    }

    /// The session `id` and its messages, as `atuin threads show` gives them.
    pub fn show(&self, id: &str) -> Value {
        let show = self.run(&["threads", "show", id, "--style", "json"]);
        serde_json::from_str(&show).unwrap()
    }

    /// The text of each message of session `id` that says something in conversation, in order.
    pub fn said(&self, id: &str) -> Vec<String> {
        said_in(&self.show(id))
    }

    /// Wait for `check` to give a value, as [`Tail::wait_for`], saying what the daemon logged as
    /// well.
    pub fn wait_for<T>(&self, what: &str, mut check: impl FnMut() -> Result<T, String>) -> T {
        Tail::follow(&self.env.socket()).wait_for(what, || {
            check().map_err(|why| format!("{why}\ndaemon log:\n{}", self.logs()))
        })
    }

    /// Wait for session `id` to hold each of `texts`, wherever in it.
    pub fn wait_until_mentions(&self, id: &str, texts: &[&str]) {
        self.wait_for(&format!("session {id} to mention {texts:?}"), || {
            let show = self.show(id).to_string();
            let missing: Vec<_> = texts.iter().filter(|text| !show.contains(**text)).collect();
            if missing.is_empty() {
                Ok(())
            } else {
                Err(format!("it doesn't mention {missing:?}"))
            }
        });
    }

    /// What session `id` says in conversation, or why there's nothing to say.
    fn current(&self, id: &str) -> Result<Vec<String>, String> {
        match self.session(id) {
            Some(_) => Ok(self.said(id)),
            None => Err(format!("there's no session {id}")),
        }
    }

    /// Wait for session `id` to hold exactly `want` in conversation, failing with what it holds.
    pub fn wait_until_said(&self, id: &str, want: &[String]) {
        self.wait_for(&format!("session {id} to say {want:#?}"), || {
            let said = self.current(id)?;
            if said == want {
                Ok(())
            } else {
                Err(format!("it says {said:#?}"))
            }
        });
    }

    /// Wait for session `id` to hold `want` in conversation, in order, among whatever else.
    pub fn wait_until_holds(&self, id: &str, want: &[String]) {
        self.wait_for(&format!("session {id} to hold {want:#?}"), || {
            let said = self.current(id)?.join("\n");
            if holds_in_order(&said, want) {
                Ok(())
            } else {
                Err(format!("it says {said:?}"))
            }
        });
    }

    /// Wait for a session of `agent` whose parent is session `parent` to appear, and return it.
    /// A new session is listed as soon as its first row is stored, which can be before the row
    /// that names its parent.
    pub fn wait_for_child(&self, agent: Agent, parent: &str) -> Value {
        self.wait_for(&format!("a {agent:?} session under {parent}"), || {
            self.sessions()
                .into_iter()
                .find(|s| s["harness"] == agent.harness() && s["parent"]["session_id"] == parent)
                .ok_or_else(|| "none yet".to_owned())
        })
    }

    /// `atuin threads resume args`, run from `cwd` as a shell there would, without a terminal: never
    /// the picker, which a test can't answer.
    pub fn resume(&self, args: &[&str], cwd: &Path) -> Output {
        let mut command = self.atuin(&[&["threads", "resume"], args].concat());
        command.current_dir(cwd).env("PWD", cwd);
        // SAFETY: `setsid` is async-signal-safe and touches no memory of this process.
        unsafe {
            command.pre_exec(|| rustix::process::setsid().map(drop).map_err(Into::into));
        }
        Process::spawn(command).wait()
    }

    /// This machine's host id.
    pub fn host_id(&self) -> String {
        let status = self.run(&["store", "status"]);
        status
            .lines()
            .find_map(|l| l.strip_prefix("host: ")?.strip_suffix(" <- CURRENT HOST"))
            .unwrap_or_else(|| panic!("no current host in {status}"))
            .to_owned()
    }

    /// The way atuin names this machine to another: `@` and the end of its host id.
    pub fn short_host(&self) -> String {
        let id = self.host_id();
        format!("@{}", &id[id.len() - 8..])
    }

    /// Atuin's data directory here.
    pub fn data_dir(&self) -> PathBuf {
        self.env.data_dir()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        if self.daemon.is_some() {
            let _ = Process::spawn(self.env.atuin(&["daemon", "stop"])).try_wait();
        }
    }
}

/// The text of each message of `show` (`atuin threads show --style json`) that says something
/// in conversation: a prompt, or a reply.
pub fn said_in(show: &Value) -> Vec<String> {
    show["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user" || m["role"] == "assistant")
        .flat_map(|m| m["content"].as_array().unwrap().iter())
        .filter(|c| c["type"] == "text")
        .map(|c| c["text"].as_str().unwrap().to_owned())
        .collect()
}

/// One tool call of a session, as `atuin threads show --style json` gives it.
#[derive(Debug, PartialEq, Eq)]
pub struct Call {
    pub name: String,
    /// What it was given, as JSON text; empty when capture kept none.
    pub input: String,
    /// What it returned; empty when capture kept none.
    pub output: String,
}

/// Every tool call of `show`, in order, each with what it returned.
pub fn calls_in(show: &Value) -> Vec<Call> {
    let content: Vec<&Value> = show["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|m| m["content"].as_array().unwrap())
        .collect();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    content
        .iter()
        .filter(|c| c["type"] == "tool_call")
        .map(|call| Call {
            name: text(&call["name"]),
            input: text(&call["input"]),
            output: content
                .iter()
                .find(|c| c["type"] == "tool_result" && c["tool_use_id"] == call["id"])
                .map(|result| text(&result["content"]))
                .unwrap_or_default(),
        })
        .collect()
}

/// Whether `haystack` holds each of `needles`, in order.
pub fn holds_in_order(haystack: &str, needles: &[String]) -> bool {
    let mut rest = haystack;
    needles.iter().all(|needle| match rest.find(needle.as_str()) {
        Some(at) => {
            rest = &rest[at + needle.len()..];
            true
        }
        None => false,
    })
}

/// `output`'s stdout and stderr, asserting it succeeded.
pub fn succeeded(output: &Output) -> (String, String) {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "failed:\nstdout: {stdout}\nstderr: {stderr}");
    (stdout, stderr)
}

/// `output`'s stderr, asserting it failed.
pub fn failed(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !output.status.success(),
        "succeeded:\nstdout: {}\nstderr: {stderr}",
        String::from_utf8_lossy(&output.stdout)
    );
    stderr
}
