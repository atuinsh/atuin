//! A private D-Bus daemon for tests, with a stand-in for the AT-SPI registry.

use std::io::{BufRead as _, BufReader};
use std::process::{Child, Command, Stdio};

use futures::StreamExt as _;
use tempfile::TempDir;
use zbus::{Connection, MessageStream, Variant, message};

use super::bus::REGISTRY;

/// The path of the element that sends the signals of [`emit_window_signal`].
pub const WINDOW_PATH: &str = "/org/a11y/atspi/accessible/5";

/// A `dbus-daemon` that serves only the test, and that stops when the value is dropped.
pub struct TestBus {
    daemon: Child,
    address: String,
    /// The directory of the daemon's socket.
    _dir: TempDir,
}

impl TestBus {
    pub fn start() -> Self {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let mut daemon = Command::new("dbus-daemon")
            .arg("--session")
            .arg("--nofork")
            .arg("--print-address=1")
            .arg(format!("--address=unix:dir={}", dir.path().display()))
            .stdout(Stdio::piped())
            .spawn()
            .expect("the tests need dbus-daemon");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().expect("the daemon's output is piped"))
            .read_line(&mut address)
            .expect("the daemon prints its address");
        address.truncate(address.trim_end().len());
        Self {
            daemon,
            address,
            _dir: dir,
        }
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub async fn connect(&self) -> Connection {
        zbus::connection::Builder::address(self.address())
            .build()
            .await
            .expect("the bus accepts the connection")
    }

    /// Takes the registry's name, and answers every `RegisterEvent` call. Before the first
    /// answer, the registry sends a `Window:Activate` signal, as an application can do while
    /// a listener is still registering.
    pub async fn serve_registry(&self) {
        let registry = self.connect().await;
        let mut calls = MessageStream::from(&registry);
        registry.request_name(REGISTRY).await.expect("the registry's name is free");
        tokio::spawn(async move {
            let mut first = true;
            while let Some(Ok(call)) = calls.next().await {
                let header = call.header();
                if call.message_type() != message::Type::MethodCall
                    || header.member().is_none_or(|member| member.as_str() != "RegisterEvent")
                {
                    continue;
                }
                if std::mem::take(&mut first) {
                    emit_window_signal(&registry, "Activate").await;
                }
                registry.reply(&header, &()).await.expect("the reply goes out");
            }
        });
    }
}

impl Drop for TestBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

/// Sends the AT-SPI window signal `member` from `conn` about [`WINDOW_PATH`].
pub async fn emit_window_signal(conn: &Connection, member: &str) {
    conn.emit_signal(
        None::<&str>,
        WINDOW_PATH,
        "org.a11y.atspi.Event.Window",
        member,
        &("", 0_i32, 0_i32, Variant::from(0_i32)),
    )
    .await
    .expect("the signal goes out");
}
