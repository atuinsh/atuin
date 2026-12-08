//! Reading a Rex terminal's output from Rex.
//!
//! Rex runs each terminal on a server, and the server streams everything the terminal's program
//! prints to any client that asks. Inside a Rex terminal, the shell's startup code runs `atuin
//! pty-proxy rex-start`, which starts a reader of that stream, and the shell keeps running on the
//! terminal itself. Rex then sees the user's programs where it would otherwise see the proxy, and
//! the shell still does what Rex started it to do, such as running a program again after a
//! restart.
//!
//! A Rex server documents the protocol used here at `/llms.txt`.

use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use atuin_common::os::unix::tty::TtyId;
use atuin_common::path::PathBufExt as _;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::{SinkExt as _, StreamExt as _};
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{WebSocketStream, client_async};

use crate::parser::Parser;
use crate::pty_proxy::RuntimeOptions;
use crate::runtime::spawn_socket_updater;
use crate::screen::{self, EmulatorOptions, Msg, SocketServer};

const CONTROL_PROTOCOL: &str = "rex.control.v1";
const TERMINAL_PROTOCOL: &str = "rex.data.terminal.v1";

/// The revision of Rex's control API that this client was written for.
const API_REVISION: u32 = 12;

/// How long the reader may take to start following the terminal. The shell waits for it.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(2);

/// What the reader writes to its standard output once it follows the terminal.
const READY: &str = "ready";

/// What the reader writes to its standard output if Rex doesn't run the reader's terminal.
const ELSEWHERE: &str = "elsewhere";

type Socket = WebSocketStream<UnixStream>;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("this terminal is not a Rex terminal")]
    NotRex,
    #[error("no Rex server listens at the address in the environment")]
    NoServer,
    #[error("Rex has no terminal by the name in the environment")]
    NoBlock,
    #[error("the Rex terminal that the environment names is not this terminal")]
    AnotherTerminal,
    #[error("Rex took too long to answer")]
    Timeout,
    #[error("Rex closed the connection")]
    Closed,
    #[error("Rex refused {method}: {message}")]
    Refused {
        method: String,
        message: String,
    },
    #[error("Rex sent an answer that could not be read")]
    Unreadable,
    #[error("failed to create socket: {0}")]
    CreateSocket(#[from] atuin_common::os::unix::SecureTempDirError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    WebSocket(#[from] tungstenite::Error),
}

/// The Rex terminal that this process's environment names.
struct Address {
    /// The path of the server's Unix socket.
    server: PathBuf,
    block: String,
}

impl Address {
    fn from_env() -> Option<Self> {
        Self::from_vars(|name| atuin_common::env::var(name).ok())
    }

    /// Find the terminal in the variables that `var` reads, in the order in which the `rex`
    /// command reads them. Returns [`None`] if the variables don't give the server's socket.
    fn from_vars(var: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let var = |name| var(name).filter(|value| !value.is_empty());
        let block = var("REX_BLOCK")?;
        let server = if let Some(server) = var("REX_SERVER") {
            // The value is the socket's path, either bare or as a `unix://` URL. A URL
            // percent-encodes the path, so a space in it arrives as `%20`. The path must start
            // with a literal `/` before it is decoded, because the `rex` command rejects a URL
            // whose host is encoded. A server that listens on anything but a Unix socket is
            // another machine's.
            let path = match server.strip_prefix("unix://") {
                Some(path) => path
                    .starts_with('/')
                    .then(|| OsString::from_vec(percent_decode_str(path).collect())),
                None => server.starts_with('/').then(|| OsString::from(server)),
            };
            PathBuf::from(path?)
        } else if let Some(dir) = var("REX_RUNTIME_DIR") {
            PathBuf::from(dir).joined("server.sock")
        } else {
            // A server that no `rex` command started doesn't name itself to its terminals.
            PathBuf::from(var("XDG_RUNTIME_DIR")?).joined("rex").joined("server.sock")
        };
        Some(Self { server, block })
    }
}

/// A Rex terminal and the session that holds it.
struct Block {
    session: String,
    id: String,
}

impl Block {
    /// What a call to one of the terminal's own methods is sent with, when the method is given
    /// `args`.
    fn call(&self, args: &Value) -> Value {
        json!({ "session_id": self.session, "block_id": self.id, "args": args })
    }
}

/// What came of starting a reader for this process's terminal.
enum Started {
    /// A reader follows the terminal and answers on the socket at this path.
    Reader(PathBuf),
    /// No reader follows the terminal, and Rex may run it all the same: Rex did not answer, or
    /// can't hand over a terminal's output.
    Unread,
    /// Rex doesn't run the terminal. For example, a shell in a multiplexer pane inherits the
    /// environment of a Rex terminal, but Rex never sees what the shell prints.
    NotRex,
}

/// Start a reader of this terminal's output for the shell that runs this process. The shell keeps
/// running on the terminal.
///
/// Prints the path of the socket that the reader answers on, if a reader follows the terminal.
/// Returns the status to exit with. It is 1 if Rex doesn't run the terminal, where the shell
/// starts a proxy as it does in any other terminal. It is 0 otherwise, with or without a reader:
/// no proxy may take the place of a shell that Rex started.
pub fn start() -> i32 {
    match start_reader() {
        Started::Reader(socket_path) => {
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(socket_path.as_os_str().as_bytes());
            let _ = stdout.write_all(b"\n");
            0
        }
        Started::Unread => 0,
        Started::NotRex => 1,
    }
}

/// Start a process that reads this terminal's output from Rex. Standard input must be the
/// terminal.
fn start_reader() -> Started {
    // Without a server's address in the environment, no reader can ask Rex about this terminal.
    let (Some(address), Some(tty)) = (Address::from_env(), TtyId::current()) else {
        return Started::NotRex;
    };
    let started = || {
        let socket_path = reader_socket_path(&address.block, tty).ok()?;
        let mut reader = Command::new(std::env::current_exe().ok()?)
            .args(["pty-proxy", "rex-reader"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        // The reader closes its end once it follows the terminal, or when it gives up.
        let mut answer = String::new();
        let _ = reader.stdout.take()?.read_to_string(&mut answer);
        if answer == READY {
            return Some(Started::Reader(socket_path));
        }
        let _ = reader.kill();
        let _ = reader.wait();
        (answer == ELSEWHERE).then_some(Started::NotRex)
    };
    started().unwrap_or(Started::Unread)
}

/// Start this terminal's reader again if the reader has died.
///
/// A shell that started beside a reader goes on marking its commands' output, and nothing reads
/// the marks once the reader is gone. The shell's hook calls this before each command runs.
pub fn revive_reader() {
    let Some(address) = Address::from_env() else {
        return;
    };
    let named = TtyId::current().and_then(|tty| named_socket_path(&address.block, tty));
    let Some(socket_path) = named else {
        return;
    };
    if std::os::unix::net::UnixStream::connect(socket_path).is_err() {
        let _ = start_reader();
    }
}

/// The path of the socket of the reader that follows this process's terminal, if the reader
/// answers.
#[must_use]
pub fn live_socket() -> Option<PathBuf> {
    let block = atuin_common::env::var("REX_BLOCK").ok().filter(|block| !block.is_empty())?;
    let path = reader_socket_path(&block, TtyId::current()?).ok()?;
    std::os::unix::net::UnixStream::connect(&path).ok()?;
    Some(path)
}

/// The path that the environment gives for the socket of the reader of the terminal `tty` of
/// `block`.
///
/// The shell that starts a reader exports the name of the reader's socket, and every shell in the
/// terminal inherits the name. A shell in another terminal may inherit the name too.
fn named_socket_path(block: &str, tty: TtyId) -> Option<PathBuf> {
    let named = PathBuf::from(atuin_common::env::var_os("ATUIN_PTY_PROXY_SOCKET")?);
    is_socket_of(&named, block, tty).then_some(named)
}

/// Whether `path` is the socket of the reader of the terminal `tty` of `block`, in any directory.
fn is_socket_of(path: &Path, block: &str, tty: TtyId) -> bool {
    path.file_name().is_some_and(|name| name == socket_name(block, tty).as_str())
}

/// The name of the socket of the reader that follows the terminal `tty` of the Rex block `block`.
///
/// Rex gives a closed terminal's device to the next terminal that opens, and the closed terminal's
/// reader may still answer then. The name holds the end of the block's ID, so a shell in the next
/// terminal finds no reader. A shell in a multiplexer pane inherits the block of the multiplexer's
/// terminal. The name holds the device, so the pane's shell finds no reader either.
fn socket_name(block: &str, tty: TtyId) -> String {
    let id = block.rsplit(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or_default();
    format!("rex-{id}-{}-{}.sock", tty.dev, tty.rdev)
}

/// The path of the socket that the reader of the terminal `tty` of `block` answers on.
fn reader_socket_path(
    block: &str,
    tty: TtyId,
) -> Result<PathBuf, atuin_common::os::unix::SecureTempDirError> {
    // A shell that the reader's shell started looks for the reader where the reader answered. The
    // shell may keep its temporary files in a directory of its own.
    named_socket_path(block, tty)
        .map_or_else(|| Ok(screen::socket_dir()?.joined(socket_name(block, tty))), Ok)
}

/// Read this terminal's output from Rex until the terminal's program exits.
///
/// Standard input must be the terminal. Once a reader follows the terminal, this process writes
/// [`READY`] to standard output. It then leaves the terminal's session, unless another reader has
/// the terminal already. If Rex doesn't run the terminal, this process writes [`ELSEWHERE`] and
/// exits.
pub fn read(options: RuntimeOptions) {
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(Error::from)
        .and_then(|runtime| runtime.block_on(follow(options)));
    if let Err(e) = result {
        // A terminal that Rex runs ends with its server. With no server, this terminal inherited
        // the environment of one, as a multiplexer's pane does.
        if matches!(e, Error::NoServer | Error::NoBlock | Error::AnotherTerminal) {
            let _ = announce(ELSEWHERE);
        }
        eprintln!("atuin pty-proxy: {e}");
        std::process::exit(1);
    }
}

async fn follow(options: RuntimeOptions) -> Result<(), Error> {
    let address = Address::from_env().ok_or(Error::NotRex)?;
    let deadline = tokio::time::Instant::now() + ATTACH_TIMEOUT;
    let mut control = tokio::time::timeout_at(deadline, Control::connect(&address))
        .await
        .map_err(|_| Error::Timeout)??;
    let result = follow_block(&mut control, &address, deadline, options).await;
    // Rex keeps a client that left without closing its connection, in case the client returns.
    // The connection is closed once Rex has answered the close.
    let close = async {
        let _ = control.socket.close(None).await;
        while let Some(Ok(_)) = control.socket.next().await {}
    };
    let _ = tokio::time::timeout(ATTACH_TIMEOUT, close).await;
    result
}

/// Read the output of the terminal at `address` until the terminal's program exits. The terminal's
/// stream must be open by `deadline`.
async fn follow_block(
    control: &mut Control,
    address: &Address,
    deadline: tokio::time::Instant,
    options: RuntimeOptions,
) -> Result<(), Error> {
    let tty = TtyId::current().ok_or(Error::NotRex)?;
    let socket_path = reader_socket_path(&address.block, tty)?;
    let attach = async {
        let block = control.attach(&address.block).await?;
        if !is_free(control, &block).await? {
            return Ok(None);
        }
        let attached = Attached::new(control, address, block).await?;
        // The emulator starts from the screen that Rex reports here, and takes the screen again
        // once the terminal is quiet.
        let (rows, cols) = attached.size;
        let shown = shown(control, &attached.block, rows, cols).await.unwrap_or_default();
        Ok::<_, Error>(Some((attached, shown)))
    };
    let attached =
        tokio::time::timeout_at(deadline, attach).await.map_err(|_| Error::Timeout)??;
    let Some((attached, shown)) = attached else {
        // The shell can use the reader that follows this terminal already.
        return Ok(announce(READY)?);
    };

    // A reader that had this terminal before may have died without cleaning up.
    let _ = std::fs::remove_file(&socket_path);
    let server = SocketServer::new(&socket_path)?;
    let _socket_path = atuin_common::fs::RemoveOnDropPath(socket_path.clone());

    // The socket is bound, so the shell can go ahead. Nothing starts before this point, because
    // a process that inherited the reader's standard output would keep the shell waiting.
    announce(READY)?;
    // The settings may name paths relative to the directory that the shell started in.
    let command_capture = (options.command_capture)();
    leave_terminal()?;

    let (msg_tx, msg_rx) = mpsc::channel::<Msg>(64);
    let (rows, cols) = attached.size;
    let _emulator = screen::spawn_emulator(rows, cols, msg_rx, EmulatorOptions {
        command_capture,
        debug_markers: false,
    })?;
    let _ = msg_tx.send(Msg::Screen(shown)).await;
    tokio::spawn(server.serve(msg_tx.clone()));
    spawn_socket_updater(socket_path);

    pass_output(control, address, attached, &msg_tx).await;
    Ok(())
}

/// Whether no reader follows `block` yet. `block` must be the terminal on standard input.
async fn is_free(control: &mut Control, block: &Block) -> Result<bool, Error> {
    // The process Rex started in a terminal leads the terminal's session. A shell that
    // inherited a block's environment in another terminal has another session leader.
    let process = control.call("com.superlogical.terminal.process", block.call(&json!({}))).await?;
    let leader = rustix::termios::tcgetsid(rustix::stdio::stdin()).map_err(std::io::Error::from)?;
    if process["child"]["pid"].as_i64() != Some(leader.as_raw_nonzero().get().into()) {
        return Err(Error::AnotherTerminal);
    }
    Ok(live_socket().is_none())
}

/// Send what the terminal at `address` prints to `msg_tx`, until the terminal's program exits or
/// Rex can't be reached.
async fn pass_output(
    control: &mut Control,
    address: &Address,
    mut attached: Attached,
    msg_tx: &mpsc::Sender<Msg>,
) {
    let mut parser = Parser::new();
    let mut reopened = false;
    // Whether the emulator's screen may differ from the terminal's. The emulator starts from a
    // screen that Rex reported after the stream opened, so anything the terminal printed between
    // the two is on that screen and in the stream as well.
    let mut stale = true;
    // The terminal's screen, which Rex reported after the terminal last printed.
    let mut quiet_screen = None;
    loop {
        let opened = tokio::time::Instant::now();
        // Rex may send output in one message with the terminal's size.
        let pieces = attached.pieces.push(&[]);
        if pass_pieces(pieces, &mut parser, &mut attached.size, msg_tx).await {
            return;
        }
        'stream: loop {
            tokio::select! {
                message = attached.stream.next() => match message {
                    Some(Ok(Message::Binary(data))) => {
                        // Rex may have reported the screen with this output on it.
                        quiet_screen = None;
                        let pieces = attached.pieces.push(&data);
                        if pass_pieces(pieces, &mut parser, &mut attached.size, msg_tx).await {
                            return;
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break 'stream,
                },
                // Rex ends the stream when the control connection goes. The connection receives
                // the session's events, and Rex drops a client that lets them pile up.
                message = control.socket.next() => {
                    if !matches!(message, Some(Ok(_))) {
                        return;
                    }
                }
                // The emulator takes the screen that Rex reports between two quiet spells. A
                // screen that Rex reports while the terminal prints may show output that the
                // stream is still to send.
                () = tokio::time::sleep(QUIET), if stale => match quiet_screen.take() {
                    Some(shown) => {
                        let _ = msg_tx.send(Msg::Screen(shown)).await;
                        stale = false;
                    }
                    None => {
                        let (rows, cols) = attached.size;
                        let shown = shown(control, &attached.block, rows, cols);
                        match tokio::time::timeout(ATTACH_TIMEOUT, shown).await {
                            Ok(Ok(shown)) => quiet_screen = Some(shown),
                            _ => stale = false,
                        }
                    }
                },
            }
        }

        // Rex ends a terminal's stream when the terminal's window moves to another session, and
        // the stream opens again through that session. A stream that ends as soon as it opens
        // again is left closed.
        if reopened && opened.elapsed() < Duration::from_secs(1) {
            return;
        }
        reopened = true;
        let again = async {
            let block = control.attach(&address.block).await?;
            Attached::new(control, address, block).await
        };
        let Ok(Ok(again)) = tokio::time::timeout(ATTACH_TIMEOUT, again).await else {
            return;
        };
        let (rows, cols) = again.size;
        let _ = msg_tx.send(Msg::Resize { rows, cols }).await;
        parser = Parser::new();
        // Rex streams nothing of what the terminal printed while its window moved.
        stale = true;
        quiet_screen = None;
        attached = again;
    }
}

/// Send `pieces` of a terminal's stream to `msg_tx` in order, and keep the terminal's `size`.
/// Returns whether the terminal's program exited.
async fn pass_pieces(
    pieces: Vec<Piece>,
    parser: &mut Parser,
    size: &mut (u16, u16),
    msg_tx: &mpsc::Sender<Msg>,
) -> bool {
    for piece in pieces {
        let msg = match piece {
            Piece::Output(output) => Msg::Data(parser.read(output)),
            Piece::Notice(Notice::Resize { rows, cols }) => {
                *size = (rows, cols);
                Msg::Resize { rows, cols }
            }
            Piece::Notice(Notice::ChildExited) => return true,
            Piece::Notice(Notice::Unknown) => continue,
        };
        // Waiting for the emulator holds the stream back, and Rex holds the terminal's program
        // back in turn, as a proxy would.
        let _ = msg_tx.send(msg).await;
    }
    false
}

/// How long a terminal prints nothing before Rex reports its screen, and again after the report,
/// for the emulator to take the reported screen while the terminal's stream is open.
const QUIET: Duration = Duration::from_millis(50);

/// Tell the process that started this one what came of following the terminal: [`READY`] or
/// [`ELSEWHERE`].
fn announce(answer: &str) -> std::io::Result<()> {
    let mut stdout = std::io::stdout();
    stdout.write_all(answer.as_bytes())?;
    stdout.flush()
}

/// The most bytes of a terminal's screen to ask Rex for in one answer. Rex counts the bytes of the
/// JSON string that carries them, and refuses to send an answer of more than 1 MiB.
const SHOWN_BYTES_MAX: u64 = 768 * 1024;

/// What the terminal of `block` shows on its `rows` rows, as escape sequences that draw it on an
/// empty screen. They end with the terminal's scrolling region, the cursor's position and the text
/// style in effect there.
async fn shown(
    control: &mut Control,
    block: &Block,
    rows: u16,
    cols: u16,
) -> Result<Vec<u8>, Error> {
    let format = json!({
        "format": "vt",
        "extra_scrolling_region": true,
        "extra_cursor": true,
        "extra_style": true,
        "max_bytes": SHOWN_BYTES_MAX,
    });
    let mut result = control.call("com.superlogical.terminal.format", block.call(&format)).await?;
    let Value::String(mut screen) = result["content"].take() else {
        return Err(Error::Unreadable);
    };
    if !result["id"].is_null() {
        // Rex formats the scrollback along with the screen, and keeps what one answer can't hold
        // to be read in parts. The screen is the end of the result. A cell that has its own
        // colors takes about 40 bytes.
        let total = result["total"].as_u64().ok_or(Error::Unreadable)?;
        let end = total.saturating_sub(u64::from(rows) * u64::from(cols) * 64 + 64);
        let mut offset = screen.len() as u64;
        if end > offset {
            screen.clear();
            offset = end;
        }
        loop {
            let read =
                json!({ "id": result["id"], "offset": offset, "max_bytes": SHOWN_BYTES_MAX });
            let part =
                control.call("com.superlogical.terminal.blob_read", block.call(&read)).await?;
            let data = part["data"].as_str().ok_or(Error::Unreadable)?;
            let (cut, text) = cut_bytes(data);
            offset += (cut + text.len()) as u64;
            screen.push_str(text);
            // An answer can stop short of the end of the result.
            if data.is_empty() || part["eof"].as_bool() != Some(false) {
                break;
            }
        }
    }
    Ok(last_rows(&screen, rows.into()).as_bytes().to_vec())
}

/// Split what Rex read from the middle of a result into the number of bytes that Rex could not
/// read as text, and the text.
///
/// Rex answers with a replacement character for each byte of a character that the read's offset
/// cut into.
fn cut_bytes(data: &str) -> (usize, &str) {
    let text = data.trim_start_matches(char::REPLACEMENT_CHARACTER);
    ((data.len() - text.len()) / char::REPLACEMENT_CHARACTER.len_utf8(), text)
}

/// The last `rows` rows of a screen that Rex formatted. CRLF joins the rows, and the cursor's
/// position follows the last row.
fn last_rows(screen: &str, rows: usize) -> &str {
    let start = screen
        .rmatch_indices("\r\n")
        .nth(rows.saturating_sub(1))
        .map_or(0, |(at, crlf)| at + crlf.len());
    &screen[start..]
}

/// Leave the terminal's session, so that the reader outlives the shell that started it and gets
/// none of the terminal's signals. Closing standard output tells that shell the reader is ready.
fn leave_terminal() -> std::io::Result<()> {
    rustix::process::setsid()?;
    // The filesystem of the directory that the shell started in can then be unmounted.
    std::env::set_current_dir("/")?;
    let null = std::fs::File::options().read(true).write(true).open("/dev/null")?;
    rustix::stdio::dup2_stdin(&null)?;
    rustix::stdio::dup2_stdout(&null)?;
    rustix::stdio::dup2_stderr(&null)?;
    Ok(())
}

/// A terminal's stream, opened and read up to the terminal's first size.
struct Attached {
    block: Block,
    stream: Socket,
    pieces: Pieces,
    /// The terminal's rows and columns.
    size: (u16, u16),
}

impl Attached {
    /// Open the stream of `block`. `control` must be attached to the block's session.
    async fn new(control: &mut Control, address: &Address, block: Block) -> Result<Self, Error> {
        let ticket = control
            .call(
                "data.connect",
                json!({
                    "session_id": block.session,
                    "block_id": block.id,
                    "data_ref_id": "terminal",
                    "subprotocol": TERMINAL_PROTOCOL,
                }),
            )
            .await?;
        let ticket = ticket["ticket"]
            .as_str()
            .and_then(|ticket| URL_SAFE_NO_PAD.decode(ticket).ok())
            .ok_or(Error::Unreadable)?;

        let mut stream = open(address, "/api/data", TERMINAL_PROTOCOL).await?;
        stream.send(Message::binary([&[0x01], ticket.as_slice()].concat())).await?;
        // A welcome is `0x81` and 31 more bytes. The last eight are the nonce that marks Rex's
        // own messages in the stream.
        let welcome = next_binary(&mut stream).await?;
        let nonce = match welcome.split_first_chunk::<24>() {
            Some(([0x81, ..], nonce)) => nonce.try_into().map_err(|_| Error::Unreadable)?,
            _ => return Err(Error::Unreadable),
        };

        // The stream opens with a snapshot of the terminal, and then the terminal's size.
        let mut pieces = Pieces::new(u64::from_le_bytes(nonce));
        loop {
            let data = next_binary(&mut stream).await?;
            let mut found = pieces.push(&data).into_iter();
            if let Some(Piece::Notice(Notice::Resize { rows, cols })) = found.next() {
                pieces.replay(found);
                return Ok(Self {
                    block,
                    stream,
                    pieces,
                    size: (rows, cols),
                });
            }
        }
    }
}

/// The control connection, which carries every call to the server.
struct Control {
    socket: Socket,
    calls: u64,
    /// The session that this connection is attached to.
    session: Option<String>,
}

impl Control {
    async fn connect(address: &Address) -> Result<Self, Error> {
        let mut socket = open(address, "/api/control", CONTROL_PROTOCOL).await?;
        let hello = json!({
            "type": "hello",
            "api_revision": API_REVISION,
            // A server that speaks only older revisions closes the connection.
            "api_min_revision": API_REVISION,
            // `rex client ls` lists a command line client only when it is asked for every client.
            "client": { "kind": "cli", "name": "atuin", "version": env!("CARGO_PKG_VERSION") },
        });
        socket.send(Message::text(hello.to_string())).await?;
        // The welcome is the server's first message, and names the revision the server chose.
        let welcome = next_json(&mut socket).await?;
        if welcome["type"] != "welcome"
            || welcome["protocol"] != CONTROL_PROTOCOL
            || welcome["api_revision"] != API_REVISION
        {
            return Err(Error::Unreadable);
        }
        Ok(Self {
            socket,
            calls: 0,
            session: None,
        })
    }

    /// Attach to the session that holds the block `id`, and to no other session.
    async fn attach(&mut self, id: &str) -> Result<Block, Error> {
        // Rex tells a terminal's programs which block they run in. The session comes from the
        // server, because a window can move to another session.
        let found =
            self.call("target.resolve", json!({ "kinds": ["block"], "queries": [id] })).await?;
        let session = found["results"][0]["target"]["session_id"].as_str().ok_or(Error::NoBlock)?;
        let block = Block {
            session: session.to_owned(),
            id: id.to_owned(),
        };
        if self.session.as_ref() != Some(&block.session) {
            if let Some(left) = self.session.replace(block.session.clone()) {
                // Rex may have closed the session that the window left.
                let _ = self.call("session.detach", json!({ "session_id": left })).await;
            }
            self.call("session.attach", json!({ "session_id": block.session })).await?;
        }
        Ok(block)
    }

    /// Call `method` and wait for its result.
    async fn call(&mut self, method: &str, payload: Value) -> Result<Value, Error> {
        self.calls += 1;
        let id = self.calls.to_string();
        let request = json!({ "type": "request", "id": id, "method": method, "payload": payload });
        self.socket.send(Message::text(request.to_string())).await?;
        loop {
            let mut message = next_json(&mut self.socket).await?;
            if message["type"] != "response" || message["id"] != id.as_str() {
                continue;
            }
            return match message.get_mut("payload") {
                Some(payload) => Ok(payload.take()),
                None => Err(Error::Refused {
                    method: method.to_owned(),
                    message: message["error"]["message"].as_str().unwrap_or_default().to_owned(),
                }),
            };
        }
    }
}

/// Open a WebSocket to `path` on the server at `address`.
async fn open(address: &Address, path: &str, protocol: &'static str) -> Result<Socket, Error> {
    // Over a Unix socket, the server answers to any host name.
    let mut request = format!("ws://rex{path}").into_client_request()?;
    request.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(protocol));
    let stream = UnixStream::connect(&address.server).await.map_err(|_| Error::NoServer)?;
    let (socket, _) = client_async(request, stream).await?;
    Ok(socket)
}

async fn next_json(socket: &mut Socket) -> Result<Value, Error> {
    loop {
        match socket.next().await.ok_or(Error::Closed)?? {
            Message::Text(text) => {
                return serde_json::from_str(&text).map_err(|_| Error::Unreadable);
            }
            Message::Close(_) => return Err(Error::Closed),
            _ => {}
        }
    }
}

async fn next_binary(socket: &mut Socket) -> Result<Vec<u8>, Error> {
    loop {
        match socket.next().await.ok_or(Error::Closed)?? {
            Message::Binary(data) => return Ok(data.into()),
            Message::Close(_) => return Err(Error::Closed),
            _ => {}
        }
    }
}

/// A message that Rex puts in a terminal's stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Notice {
    Resize {
        rows: u16,
        cols: u16,
    },
    /// The terminal's program exited. No more output follows.
    ChildExited,
    #[serde(other)]
    Unknown,
}

/// A part of a terminal's stream.
#[derive(Debug, PartialEq, Eq)]
enum Piece {
    /// What the terminal's program printed.
    Output(Vec<u8>),
    Notice(Notice),
}

/// Cuts a terminal's stream into the program's output and Rex's messages.
///
/// The stream opens with a snapshot of the terminal in a format of Ghostty's. [`Pieces`] drops
/// everything before Rex's first message, which follows the snapshot.
struct Pieces {
    /// What opens a message of Rex's: `ESC _ rex1;<nonce>;`. A program can't know the nonce, so it
    /// can't print a message that passes for one of Rex's.
    opener: Vec<u8>,
    /// The end of the stream so far, when it may be the start of a message.
    pending: Vec<u8>,
    snapshot_done: bool,
    /// Pieces that were cut before anything asked for them.
    replayed: Vec<Piece>,
}

impl Pieces {
    /// What closes a message of Rex's: `ESC \`.
    const CLOSER: &[u8] = b"\x1b\\";

    fn new(nonce: u64) -> Self {
        Self {
            opener: format!("\x1b_rex1;{nonce};").into_bytes(),
            pending: Vec::new(),
            snapshot_done: false,
            replayed: Vec::new(),
        }
    }

    /// Hand `pieces` out again, ahead of the next read's.
    fn replay(&mut self, pieces: impl Iterator<Item = Piece>) {
        self.replayed.extend(pieces);
    }

    /// Cut `data`, the next bytes of the stream, wherever a message of Rex's starts or ends.
    fn push(&mut self, data: &[u8]) -> Vec<Piece> {
        let mut pieces = std::mem::take(&mut self.replayed);
        self.pending.extend_from_slice(data);
        loop {
            let opener = memchr::memmem::find(&self.pending, &self.opener);
            let closer = opener.and_then(|start| {
                let body = start + self.opener.len();
                Some((body, memchr::memmem::find(&self.pending[body..], Self::CLOSER)?))
            });
            // Output runs up to the message, or up to bytes that may turn out to open one.
            let output_len = opener.unwrap_or_else(|| {
                let unfinished = (1..self.opener.len())
                    .rev()
                    .find(|&len| self.pending.ends_with(&self.opener[..len]))
                    .unwrap_or(0);
                self.pending.len() - unfinished
            });
            let output: Vec<u8> = self.pending.drain(..output_len).collect();
            if self.snapshot_done && !output.is_empty() {
                pieces.push(Piece::Output(output));
            }
            let Some((body, len)) = closer else {
                return pieces;
            };

            let body = body - output_len;
            let notice = serde_json::from_slice(&self.pending[body..body + len]);
            self.pending.drain(..body + len + Self::CLOSER.len());
            self.snapshot_done = true;
            pieces.push(Piece::Notice(notice.unwrap_or(Notice::Unknown)));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;

    use proptest::prelude::*;
    use rstest::rstest;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    use tokio_tungstenite::tungstenite::protocol::Role;

    use super::*;

    const NONCE: u64 = 7_348_493_815_028_501_283;

    fn notice(json: &str) -> String {
        format!("\x1b_rex1;{NONCE};{json}\x1b\\")
    }

    fn resize(rows: u16, cols: u16) -> String {
        notice(&format!(
            r#"{{"type":"resize","cols":{cols},"rows":{rows},"cell_width_px":8,"owner":null}}"#
        ))
    }

    fn output(text: &str) -> Piece {
        Piece::Output(text.as_bytes().to_vec())
    }

    #[rstest]
    #[case::named_by_url(&[("REX_SERVER", "unix:///run/rex.sock")], Some("/run/rex.sock"))]
    #[case::named_by_path(&[("REX_SERVER", "/run/rex.sock")], Some("/run/rex.sock"))]
    #[case::named_by_encoded_url(
        &[("REX_SERVER", "unix:///Library/Application%20Support/rex/server.sock")],
        Some("/Library/Application Support/rex/server.sock")
    )]
    #[case::named_by_path_with_a_space(
        &[("REX_SERVER", "/Library/Application Support/rex/server.sock")],
        Some("/Library/Application Support/rex/server.sock")
    )]
    #[case::named_by_relative_url(&[("REX_SERVER", "unix://run/rex.sock")], None)]
    #[case::named_by_url_with_an_encoded_host(&[("REX_SERVER", "unix://%2Frun/rex.sock")], None)]
    #[case::named_by_path_with_a_percent_sign(
        &[("REX_SERVER", "/run/a%20b/rex.sock")],
        Some("/run/a%20b/rex.sock")
    )]
    #[case::on_another_machine(&[("REX_SERVER", "https://rex.example.ts.net")], None)]
    #[case::its_own_runtime_dir(
        &[("REX_SERVER", ""), ("REX_RUNTIME_DIR", "/rex"), ("XDG_RUNTIME_DIR", "/run/user/7")],
        Some("/rex/server.sock")
    )]
    #[case::the_users_runtime_dir(
        &[("XDG_RUNTIME_DIR", "/run/user/7")],
        Some("/run/user/7/rex/server.sock")
    )]
    #[case::nowhere(&[], None)]
    fn the_server_is_found_as_the_rex_command_finds_it(
        #[case] vars: &[(&str, &str)],
        #[case] server: Option<&str>,
    ) {
        let var = |name: &str| {
            let vars = vars.iter().chain(&[("REX_BLOCK", "block:1")]);
            vars.clone().find(|(var, _)| *var == name).map(|(_, value)| (*value).to_owned())
        };
        let found = Address::from_vars(var).map(|address| address.server);
        assert_eq!(found, server.map(PathBuf::from));
    }

    #[rstest]
    #[case::the_directory_the_socket_was_made_in("/tmp/atuin-7/rex-06d3d6fe-24-12.sock", true)]
    // A nested shell may keep its temporary files in a directory of its own.
    #[case::another_directory("/tmp/nix-shell-1/atuin-7/rex-06d3d6fe-24-12.sock", true)]
    // A shell in a multiplexer pane inherits the name of the socket of the pane's terminal.
    #[case::another_terminal("/tmp/atuin-7/rex-06d3d6fe-24-19.sock", false)]
    // A closed terminal's device goes to the next terminal that opens.
    #[case::another_block("/tmp/atuin-7/rex-77aa01bc-24-12.sock", false)]
    #[case::a_proxy_of_this_terminal("/tmp/atuin-7/pty-proxy-24-12.sock", false)]
    #[case::no_file_name("/", false)]
    fn a_readers_socket_is_known_by_its_name_in_any_directory(
        #[case] path: &str,
        #[case] is_readers: bool,
    ) {
        let tty = TtyId { dev: 24, rdev: 12 };

        assert_eq!(is_socket_of(Path::new(path), "block:01a23e03-a2cb-06d3d6fe", tty), is_readers);
    }

    #[rstest]
    fn an_encoded_byte_that_is_not_utf8_is_kept() {
        let var = |name: &str| match name {
            "REX_SERVER" => Some("unix:///run/%FF.sock".to_owned()),
            "REX_BLOCK" => Some("block:1".to_owned()),
            _ => None,
        };
        let found = Address::from_vars(var).map(|address| address.server);
        assert_eq!(found, Some(PathBuf::from(OsString::from_vec(b"/run/\xFF.sock".to_vec()))));
    }

    #[rstest]
    fn a_terminal_outside_rex_has_no_address() {
        let var = |name: &str| (name == "REX_SERVER").then(|| "/run/rex.sock".to_owned());
        assert!(Address::from_vars(var).is_none());
    }

    #[rstest]
    #[case::scrollback_above_the_screen("old\r\none\r\ntwo\x1b[2;4H", 2, "one\r\ntwo\x1b[2;4H")]
    #[case::the_screen_alone("one\r\ntwo\x1b[2;4H", 2, "one\r\ntwo\x1b[2;4H")]
    #[case::fewer_rows_than_the_screen("one\x1b[1;4H", 2, "one\x1b[1;4H")]
    #[case::blank_rows("old\r\n\r\n\r\n\x1b[1;1H", 3, "\r\n\r\n\x1b[1;1H")]
    fn the_screen_is_the_last_rows_of_what_rex_formats(
        #[case] formatted: &str,
        #[case] rows: usize,
        #[case] screen: &str,
    ) {
        assert_eq!(last_rows(formatted, rows), screen);
    }

    #[rstest]
    #[case::read_from_between_characters("いう", 0, "いう")]
    #[case::read_from_inside_a_character("\u{fffd}\u{fffd}いう", 2, "いう")]
    #[case::nothing_read("", 0, "")]
    fn the_bytes_of_a_cut_character_are_counted_and_left_out(
        #[case] data: &str,
        #[case] cut: usize,
        #[case] text: &str,
    ) {
        assert_eq!(cut_bytes(data), (cut, text));
    }

    /// The rows that an emulator shows, without trailing blanks, and the emulator's cursor.
    fn drawn(emulator: &vt100::Parser) -> (Vec<String>, (u16, u16)) {
        let screen = emulator.screen();
        let rows =
            screen.rows(0, screen.size().1.into()).map(|row| row.trim_end().to_owned()).collect();
        (rows, screen.cursor_position())
    }

    #[rstest]
    fn a_formatted_screen_draws_the_screen_it_was_formatted_from() {
        // Rex ends each styled run with a reset, and writes a row that fills the width without a
        // wrap of its own.
        let formatted = "scrolled away\r\n\x1b[0m\x1b[1mbold\x1b[0m\r\n0123456789\r\nlast\x1b[3;5H";
        let mut emulator = vt100::Parser::new(
            NonZeroU16::new(3).expect("nonzero"),
            NonZeroU16::new(10).expect("nonzero"),
            0,
        );
        emulator.process(last_rows(formatted, 3).as_bytes());

        assert_eq!(
            drawn(&emulator),
            (vec!["bold".into(), "0123456789".into(), "last".into()], (2, 4))
        );
    }

    /// The pieces of `stream` when it arrives in reads that end at each of `cuts`.
    fn pieces(stream: &[u8], cuts: &[usize]) -> Vec<Piece> {
        let mut pieces = Pieces::new(NONCE);
        let mut found = Vec::new();
        let mut start = 0;
        for &cut in cuts.iter().chain([&stream.len()]) {
            found.extend(pieces.push(&stream[start..cut.max(start)]));
            start = cut.max(start);
        }
        // Reads may cut a run of output anywhere, so join the runs before comparing.
        found.into_iter().fold(Vec::new(), |mut joined, piece| {
            match (joined.last_mut(), piece) {
                (Some(Piece::Output(run)), Piece::Output(more)) => run.extend(more),
                (_, piece) => joined.push(piece),
            }
            joined
        })
    }

    #[rstest]
    fn the_snapshot_is_dropped_and_the_output_after_it_is_kept() {
        let stream = format!("GHOSTSNP\x01binary{}{}prompt% ", resize(24, 80), notice("{}"));

        assert_eq!(pieces(stream.as_bytes(), &[]), [
            Piece::Notice(Notice::Resize { rows: 24, cols: 80 }),
            Piece::Notice(Notice::Unknown),
            output("prompt% "),
        ]);
    }

    #[rstest]
    #[case::resize(&resize(50, 120), Notice::Resize { rows: 50, cols: 120 })]
    #[case::child_exited(&notice(r#"{"type":"child_exited","exit_code":0}"#), Notice::ChildExited)]
    #[case::theme(&notice(r#"{"type":"theme","palette":["1=#c6242c"]}"#), Notice::Unknown)]
    #[case::not_json(&notice("resize"), Notice::Unknown)]
    fn a_message_is_cut_out_of_the_output_around_it(#[case] message: &str, #[case] said: Notice) {
        let stream = format!("{}before{message}after", resize(24, 80));

        assert_eq!(pieces(stream.as_bytes(), &[]), [
            Piece::Notice(Notice::Resize { rows: 24, cols: 80 }),
            output("before"),
            Piece::Notice(said),
            output("after"),
        ]);
    }

    #[rstest]
    fn a_message_with_another_nonce_is_output() {
        // Only Rex knows the nonce, so this one came from a program.
        let forged = "\x1b_rex1;1;{\"type\":\"child_exited\"}\x1b\\";
        let stream = format!("{}{forged}", resize(24, 80));

        assert_eq!(pieces(stream.as_bytes(), &[]), [
            Piece::Notice(Notice::Resize { rows: 24, cols: 80 }),
            output(forged),
        ]);
    }

    #[rstest]
    #[case::the_readers_revision("welcome", "rex.control.v1", 12, true)]
    // A server that speaks only older revisions answers at the newest of them.
    #[case::an_older_revision("welcome", "rex.control.v1", 11, false)]
    #[case::another_protocol("welcome", "rex.control.v2", 12, false)]
    #[case::not_a_welcome("goodbye", "rex.control.v1", 12, false)]
    #[tokio::test]
    async fn a_server_is_used_only_at_the_readers_revision(
        #[case] kind: &str,
        #[case] protocol: &str,
        #[case] revision: u32,
        #[case] used: bool,
    ) {
        let dir = tempfile::tempdir().expect("a directory");
        let address = Address {
            server: dir.path().to_path_buf().joined("server.sock"),
            block: "block:1".to_owned(),
        };
        let listener = tokio::net::UnixListener::bind(&address.server).expect("a socket");
        let rex = async {
            let (stream, _) = listener.accept().await.expect("a connection");
            #[expect(clippy::result_large_err, reason = "tungstenite sets the callback's type")]
            let named = |_: &Request, mut response: Response| {
                let protocol = HeaderValue::from_static(CONTROL_PROTOCOL);
                response.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, protocol);
                Ok(response)
            };
            let mut rex = accept_hdr_async(stream, named).await.expect("a handshake");
            let hello = next_json(&mut rex).await.expect("a hello");
            let welcome = json!({ "type": kind, "protocol": protocol, "api_revision": revision });
            rex.send(Message::text(welcome.to_string())).await.expect("a welcome sent");
            (hello, rex)
        };

        let (connected, (hello, _rex)) = tokio::join!(Control::connect(&address), rex);

        assert_eq!(hello["api_min_revision"], API_REVISION);
        assert_eq!(connected.is_ok(), used);
    }

    /// Both ends of a WebSocket.
    async fn sockets() -> (Socket, Socket) {
        let (near, far) = UnixStream::pair().expect("a pair of sockets");
        (
            WebSocketStream::from_raw_socket(near, Role::Client, None).await,
            WebSocketStream::from_raw_socket(far, Role::Server, None).await,
        )
    }

    #[rstest]
    #[tokio::test]
    async fn output_in_one_message_with_the_size_is_passed_on_before_the_next_message() {
        let (control, _rex_control) = sockets().await;
        let (stream, _rex_stream) = sockets().await;
        // Rex sends nothing after the message that `Attached::new` reads.
        let mut pieces = Pieces::new(NONCE);
        let mut found = pieces.push(format!("snapshot{}done", resize(24, 80)).as_bytes());
        pieces.replay(found.drain(1..));
        let attached = Attached {
            block: Block {
                session: "session:1".to_owned(),
                id: "block:1".to_owned(),
            },
            stream,
            pieces,
            size: (24, 80),
        };
        let mut control = Control {
            socket: control,
            calls: 0,
            session: None,
        };
        let address = Address {
            server: PathBuf::from("/rex.sock"),
            block: "block:1".to_owned(),
        };
        let (msg_tx, mut msg_rx) = mpsc::channel(8);

        let passed = tokio::select! {
            () = pass_output(&mut control, &address, attached, &msg_tx) => None,
            passed = tokio::time::timeout(Duration::from_secs(2), msg_rx.recv()) => passed.ok(),
        };

        assert!(matches!(passed, Some(Some(Msg::Data(output))) if output.data() == b"done"));
    }

    proptest! {
        #[rstest]
        fn reads_may_cut_the_stream_anywhere(cuts in prop::collection::vec(0..200_usize, 0..8)) {
            let stream = format!(
                "snapshot{}one\x1b_rex1;\x1b]0;title\x07{}two\x1b",
                resize(24, 80),
                resize(30, 100),
            );
            let mut cuts: Vec<_> = cuts.into_iter().map(|cut| cut.min(stream.len())).collect();
            cuts.sort_unstable();

            prop_assert_eq!(pieces(stream.as_bytes(), &cuts), [
                Piece::Notice(Notice::Resize { rows: 24, cols: 80 }),
                output("one\x1b_rex1;\x1b]0;title\x07"),
                Piece::Notice(Notice::Resize { rows: 30, cols: 100 }),
                // The last byte may open a message, so it waits for the next read.
                output("two"),
            ]);
        }
    }
}
