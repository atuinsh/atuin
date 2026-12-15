//! MCP tools over the desktop capture store that the daemon keeps: `atuin_desktop_activity`,
//! `atuin_desktop_read`, and `atuin_desktop_search`.

mod activity;
mod read;
mod search;

use std::fmt::{self, Write as _};
use std::sync::LazyLock;
use std::time::Duration;

use atuin_client::settings::Settings;
use atuin_common::string::StrExt as _;
use atuin_common::time::UnixMillisDisplay;
use atuin_daemon::client::FromSettingsError;
use atuin_daemon::grpc::desktop_capture::pb::{Segment, SegmentKind};
use atuin_daemon::service::ActiveService;
use atuin_daemon::{DaemonStatusError, DesktopCaptureClient};
use jiff::tz::TimeZone;
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::Deserialize;

use self::activity::{AtuinDesktopActivityToolCall, PreparedActivity};
use self::read::AtuinDesktopReadToolCall;
use self::search::{AtuinDesktopSearchToolCall, PreparedSearch};
use crate::tools::{ToolOutcome, parse_arguments};

/// How long locating and connecting to the daemon may take before failing.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long one desktop-tool RPC may take before failing.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// What the tool descriptions say about the store and when to use the tools.
macro_rules! description_scope {
    () => {
        "Desktop capture holds what the user's desktop showed: active windows with their titles, \
         URLs, and text, plus dialogs, notifications, and windows that stayed in the background. \
         Use these tools when the user refers to something on screen, or to something that they \
         read, saw, or changed recently."
    };
}

/// The definitions of the desktop capture tools, built once for `tools/list` and error messages.
static DEFINITIONS: LazyLock<[Tool; 3]> = LazyLock::new(build_definitions);

/// Returns whether the desktop capture tools are listed: they are, once the daemon has made the
/// store.
fn is_listed(settings: &Settings) -> bool {
    atuin_daemon::store_exists(&settings.desktop_capture_dir())
}

/// The desktop capture tools, with one connection to the daemon that their calls share.
#[derive(Default)]
pub struct DesktopTools {
    cache: parking_lot::Mutex<ClientCache>,
}

/// The shared connection to the daemon, if one is open.
#[derive(Default)]
struct ClientCache {
    client: Option<CachedClient>,
    /// The generation of the most recently opened connection.
    generation: u64,
}

/// A connection to the daemon, with the generation that tells it apart from the connections that
/// replace it.
#[derive(Clone)]
struct CachedClient {
    client: DesktopCaptureClient,
    generation: u64,
}

/// A validated desktop capture tool call, ready to send to the daemon.
enum PreparedCall {
    Activity(PreparedActivity),
    Read(AtuinDesktopReadToolCall),
    Search(PreparedSearch),
}

impl PreparedCall {
    const fn action(&self) -> &'static str {
        match self {
            Self::Activity(_) => "Listing desktop activity",
            Self::Read(_) => "Reading the segment",
            Self::Search(_) => "Searching desktop capture",
        }
    }

    /// Sends the call over `client`, bounded by [`CALL_TIMEOUT`].
    async fn execute(
        &self,
        client: DesktopCaptureClient,
        tz: &TimeZone,
    ) -> Result<String, RpcError> {
        let rpc = async {
            match self {
                Self::Activity(call) => call.execute(client, tz).await,
                Self::Read(call) => call.execute(client, tz).await,
                Self::Search(call) => call.execute(client, tz).await,
            }
        };
        tokio::time::timeout(CALL_TIMEOUT, rpc).await.unwrap_or(Err(RpcError::TimedOut {
            action: self.action(),
        }))
    }
}

/// Error from a desktop-capture daemon RPC.
#[derive(Debug, thiserror::Error)]
enum RpcError {
    #[error("{action} failed: {source}")]
    Daemon {
        action: &'static str,
        source: DaemonStatusError,
    },
    #[error("{action} timed out")]
    TimedOut {
        action: &'static str,
    },
}

impl RpcError {
    /// Whether the call failed because the transport dropped or the daemon became unavailable.
    fn is_transport_error(&self) -> bool {
        match self {
            Self::Daemon { source, .. } => source.is_transport_error(),
            Self::TimedOut { .. } => false,
        }
    }

    /// Whether the connection that the call used is unfit for another call: its transport
    /// dropped, or the call timed out.
    fn breaks_connection(&self) -> bool {
        matches!(self, Self::TimedOut { .. }) || self.is_transport_error()
    }
}

impl DesktopTools {
    fn cached(&self) -> Option<CachedClient> {
        self.cache.lock().client.clone()
    }

    /// Caches `client` as the newest connection.
    fn cache(&self, client: DesktopCaptureClient) -> CachedClient {
        let mut cache = self.cache.lock();
        cache.generation = cache.generation.wrapping_add(1);
        let cached = CachedClient {
            client,
            generation: cache.generation,
        };
        cache.client = Some(cached.clone());
        cached
    }

    /// Drops the cached connection if it is still the connection of `generation`. A call that
    /// failed on an old connection then leaves a newer connection cached.
    fn evict(&self, generation: u64) {
        let mut cache = self.cache.lock();
        if cache.client.as_ref().is_some_and(|cached| cached.generation == generation) {
            cache.client = None;
        }
    }

    /// Runs `call` over `cached`, or over a new connection if `cached` is `None`.
    ///
    /// A call that fails because the cached connection dropped runs once more over a new
    /// connection.
    async fn run(
        &self,
        call: &PreparedCall,
        cached: Option<CachedClient>,
        settings: &Settings,
        tz: &TimeZone,
    ) -> ToolOutcome {
        if let Some(cached) = cached {
            match self.attempt(call, cached, tz).await {
                Err(err) if err.is_transport_error() => {}
                result => return result.map_err(|err| err.to_string()),
            }
        }
        let fresh = match self.cached() {
            Some(cached) => cached,
            None => self.cache(connect_fresh(settings).await?),
        };
        self.attempt(call, fresh, tz).await.map_err(|err| err.to_string())
    }

    /// Runs `call` over `cached`, and evicts `cached` if the failure of the call shows that the
    /// connection is broken.
    async fn attempt(
        &self,
        call: &PreparedCall,
        cached: CachedClient,
        tz: &TimeZone,
    ) -> Result<String, RpcError> {
        let result = call.execute(cached.client, tz).await;
        if let Err(err) = &result
            && err.breaks_connection()
        {
            self.evict(cached.generation);
        }
        result
    }
}

/// Locates and connects to the daemon off the async executor, bounded by [`CONNECT_TIMEOUT`].
async fn connect_fresh(settings: &Settings) -> Result<DesktopCaptureClient, String> {
    let daemon = settings.daemon.clone();
    let connect = async {
        let address = tokio::task::spawn_blocking(move || ActiveService::locate(&daemon))
            .await
            .map_err(|err| format!("locating the daemon failed: {err}"))?
            .map_err(FromSettingsError::from)
            .map_err(|err| err.to_string())?;
        DesktopCaptureClient::new(address)
            .await
            .map_err(FromSettingsError::from)
            .map_err(|err| err.to_string())
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
        Ok(Ok(client)) => Ok(client),
        Ok(Err(err)) => {
            Err(format!("desktop capture needs the Atuin daemon: {err}. Run `atuin daemon start`."))
        }
        Err(_) => Err("desktop capture needs the Atuin daemon: connecting timed out. Run `atuin \
                       daemon start`."
            .to_owned()),
    }
}

/// Which desktop capture tool a call names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesktopTool {
    Activity,
    Read,
    Search,
}

impl DesktopTool {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "atuin_desktop_activity" => Some(Self::Activity),
            "atuin_desktop_read" => Some(Self::Read),
            "atuin_desktop_search" => Some(Self::Search),
            _ => None,
        }
    }

    /// Validates `arguments` for the tool `name`, which names this tool.
    fn prepare(
        self,
        name: &str,
        arguments: JsonObject,
        tz: &TimeZone,
        settings: &Settings,
    ) -> Result<PreparedCall, String> {
        match self {
            Self::Activity => parse::<AtuinDesktopActivityToolCall>(name, arguments)
                .and_then(|call| call.prepare(tz, settings))
                .map(PreparedCall::Activity),
            Self::Read => {
                parse::<AtuinDesktopReadToolCall>(name, arguments).map(PreparedCall::Read)
            }
            Self::Search => parse::<AtuinDesktopSearchToolCall>(name, arguments)
                .and_then(|call| call.prepare(tz, settings))
                .map(PreparedCall::Search),
        }
    }
}

/// Parses `arguments` for desktop tool `tool`, including its input schema on error.
fn parse<T: serde::de::DeserializeOwned>(tool: &str, arguments: JsonObject) -> Result<T, String> {
    parse_arguments(&*DEFINITIONS, tool, arguments)
}

impl DesktopTools {
    /// Runs the desktop capture tool `name` with `arguments`. Returns `None` when `name` isn't a
    /// desktop capture tool.
    pub async fn call(
        &self,
        name: &str,
        arguments: JsonObject,
        settings: &Settings,
    ) -> Option<ToolOutcome> {
        let tool = DesktopTool::from_name(name)?;
        // A cached connection skips the check for the store.
        let cached = self.cached();
        if cached.is_none() && !is_listed(settings) {
            return Some(Err("Desktop capture hasn't stored anything, because it is off or \
                             hasn't captured yet. See `atuin desktop-capture status`."
                .to_owned()));
        }
        let tz = settings.timezone.time_zone();
        Some(match tool.prepare(name, arguments, &tz, settings) {
            Ok(call) => self.run(&call, cached, settings, &tz).await,
            Err(err) => Err(err),
        })
    }

    /// The tools to list with `settings`: all of them once the daemon has made the store, and
    /// none before.
    #[must_use]
    pub fn listed(settings: &Settings) -> &'static [Tool] {
        if is_listed(settings) {
            Self::definitions()
        } else {
            &[]
        }
    }

    /// The definitions of the desktop capture tools.
    #[must_use]
    pub fn definitions() -> &'static [Tool] {
        &*DEFINITIONS
    }
}

fn build_definitions() -> [Tool; 3] {
    [
        Tool::new(
            "atuin_desktop_activity",
            concat!(
                "List the windows, dialogs, and notifications that desktop capture saw in a time \
                 range, oldest first. The range defaults to the last 24 hours. ",
                description_scope!(),
                " Each line gives the segment id, application, kind, title, URL, and local start \
                 and end times. The kind is active, dialog, notification, or background. Pass the \
                 id to atuin_desktop_read to read the text, which for a notification is its body. \
                 Windows that stayed in the background are left out unless kinds names them. \
                 Requires the Atuin daemon."
            ),
            schema_for_type::<AtuinDesktopActivityToolCall>(),
        )
        .annotate(ToolAnnotations::with_title("List desktop activity").read_only(true)),
        Tool::new(
            "atuin_desktop_read",
            concat!(
                "Read the text of a captured window, dialog, or notification by segment id or \
                 snapshot id from atuin_desktop_activity or atuin_desktop_search. ",
                description_scope!(),
                " The snapshot argument chooses the first snapshot, the latest snapshot by \
                 default, or a snapshot id from atuin_desktop_search. To see what changed in a \
                 window, pass snapshot \"changes\". Passing \"changes\" starts with the first \
                 snapshot's line count and lists each later snapshot whose text changed. If the \
                 output reaches 32 KiB, \"changes\" stops and lists the remaining snapshot ids. \
                 For example, \"changes\" shows the settings that the user toggled, including \
                 changes on pages that the window no longer shows. A text longer than 32 KiB \
                 keeps its beginning and its end. Requires the Atuin daemon."
            ),
            schema_for_type::<AtuinDesktopReadToolCall>(),
        )
        .annotate(
            ToolAnnotations::with_title("Read a captured window, dialog, or notification")
                .read_only(true),
        ),
        Tool::new(
            "atuin_desktop_search",
            concat!(
                "Full-text search over the text of every captured window, dialog, and \
                 notification, including background windows. ",
                description_scope!(),
                " Use this tool when you know words from a window, dialog, or notification and \
                 want to find the matching segment. Narrow the search to a time range, an \
                 application, or segment kinds. Each hit gives the segment id, application, kind, \
                 title, the id and time of the snapshot that matched, and a snippet. To read the \
                 text that matched, pass the segment id as id and the snapshot id as snapshot to \
                 atuin_desktop_read. Requires the Atuin daemon."
            ),
            schema_for_type::<AtuinDesktopSearchToolCall>(),
        )
        .annotate(
            ToolAnnotations::with_title("Search captured windows and notifications")
                .read_only(true),
        ),
    ]
}

/// The kind of a segment: a window, a dialog, or a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Kind {
    /// A window that the user looked at.
    Active,
    /// A dialog.
    Dialog,
    /// A window that stayed in the background.
    Background,
    /// A notification.
    Notification,
}

impl From<Kind> for SegmentKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Active => Self::Active,
            Kind::Dialog => Self::Dialog,
            Kind::Background => Self::Background,
            Kind::Notification => Self::Notification,
        }
    }
}

/// The segment kinds of `kinds` as the daemon client's requests take them.
fn segment_kinds(kinds: impl IntoIterator<Item = Kind>) -> Vec<SegmentKind> {
    kinds.into_iter().map(SegmentKind::from).collect()
}

/// Writes `value` into a new string pre-sized to `capacity`.
///
/// A `Display` that fails leaves the text that it wrote before the failure.
fn rendered_with_capacity(capacity: usize, value: impl fmt::Display) -> String {
    let mut text = String::with_capacity(capacity);
    let _ = write!(text, "{value}");
    text
}

/// The most characters of a title or a URL that a reply shows. A page chooses its own title,
/// and a long one would fill the agent's context.
const MAX_FIELD_CHARS: usize = 200;

/// A title or a URL, escaped as `Debug` escapes a string, and cut to [`MAX_FIELD_CHARS`]
/// characters and an ellipsis.
struct Field<'a>(&'a str);

impl fmt::Display for Field<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cut = self.0.truncate_chars(MAX_FIELD_CHARS);
        for c in cut.chars() {
            if c == '\'' {
                f.write_char(c)?;
            } else {
                write!(f, "{}", c.escape_debug())?;
            }
        }
        if cut.len() < self.0.len() {
            f.write_char('…')?;
        }
        Ok(())
    }
}

/// Writes one line that names the segment: its id, application, kind, title, URL, and times.
struct SegmentLine<'a> {
    segment: &'a Segment,
    tz: &'a TimeZone,
}

impl fmt::Display for SegmentLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Segment {
            id,
            app,
            title,
            url,
            started_ms,
            ended_ms,
            ..
        } = self.segment;
        let kind = self.segment.kind().name();
        write!(f, "{id} | {app} | {kind} | \"{}\" | ", Field(title))?;
        if let Some(url) = url {
            write!(f, "{} | ", Field(url))?;
        }
        write!(f, "{}", UnixMillisDisplay::ymd_hm(*started_ms, self.tz))?;
        match ended_ms {
            Some(ended_ms) => {
                write!(f, " to {}", UnixMillisDisplay::ymd_hm(*ended_ms, self.tz))
            }
            None => f.write_str(" to now"),
        }
    }
}

#[cfg(test)]
mod tests {
    use atuin_daemon::grpc::desktop_capture::pb::SegmentKind;
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::*;

    fn json_object(value: Value) -> JsonObject {
        match value {
            Value::Object(map) => map,
            other => panic!("expected JSON object, got {other}"),
        }
    }

    #[cfg(unix)]
    struct StoppedDaemonHarness {
        _dir: tempfile::TempDir,
        settings: Settings,
        tools: DesktopTools,
    }

    #[cfg(unix)]
    async fn cached_tools_with_stopped_daemon() -> StoppedDaemonHarness {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("d.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let mut settings = Settings::utc();
        // The pidfile names the socket of a running daemon, so the test keeps one of its own.
        settings.daemon.pidfile_path = dir.path().join("atuin-daemon.pid").try_into().unwrap();
        settings.daemon.socket_path = Some(socket.clone().try_into().unwrap());
        settings.daemon.systemd_socket = false;
        let connect = DesktopCaptureClient::new(socket.clone());
        let client = tokio::time::timeout(Duration::from_secs(5), connect).await.unwrap().unwrap();
        drop(listener);
        fs_err::remove_file(&socket).unwrap();
        let tools = DesktopTools::default();
        tools.cache(client);
        StoppedDaemonHarness {
            _dir: dir,
            settings,
            tools,
        }
    }

    /// A call over the connection of a daemon that stopped since the last call evicts the cached
    /// client, fails to reconnect, and reports the underlying connection error.
    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn a_stopped_daemon_gets_the_message_that_it_has_to_run() {
        let harness = cached_tools_with_stopped_daemon().await;

        let outcome = harness
            .tools
            .call("atuin_desktop_activity", json_object(json!({})), &harness.settings)
            .await
            .unwrap();

        let err = outcome.unwrap_err();
        assert!(err.starts_with("desktop capture needs the Atuin daemon: "), "{err}");
        assert!(err.ends_with(". Run `atuin daemon start`."), "{err}");
        assert!(harness.tools.cached().is_none());
    }

    /// Invalid arguments fail before any daemon RPC runs and never evict a healthy cached client.
    #[cfg(unix)]
    #[rstest]
    #[case::bad_time("atuin_desktop_activity", json!({"after": "soon"}))]
    #[case::backwards_range(
        "atuin_desktop_search",
        json!({"query": "x", "after": "1h", "before": "2h"})
    )]
    #[case::empty_range(
        "atuin_desktop_activity",
        json!({"after": "yesterday", "before": "yesterday"})
    )]
    #[case::unknown_field("atuin_desktop_read", json!({"id": RECORD, "extra": 1}))]
    #[tokio::test]
    async fn invalid_arguments_keep_the_cached_client(#[case] tool: &str, #[case] args: Value) {
        let harness = cached_tools_with_stopped_daemon().await;

        let outcome = harness.tools.call(tool, json_object(args), &harness.settings).await.unwrap();

        let err = outcome.unwrap_err();
        assert!(err.starts_with("Invalid arguments: "), "{err}");
        assert!(harness.tools.cached().is_some());
    }

    /// JSON schema errors on desktop tools still include the tool's input schema.
    #[rstest]
    fn desktop_parse_error_includes_input_schema() {
        let err = parse::<AtuinDesktopReadToolCall>(
            "atuin_desktop_read",
            json_object(json!({"id": RECORD, "unknown": true})),
        )
        .unwrap_err();
        assert!(err.contains("unknown") && err.contains("input schema"), "{err}");
        assert!(err.contains("\"snapshot\""), "{err}");
    }

    /// When there is no store and no cached connection, `call` refuses before parsing arguments.
    #[rstest]
    #[tokio::test]
    async fn unlisted_store_refuses_before_parsing_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::utc();
        settings.data_dir = dir.path().to_path_buf().try_into().unwrap();
        let tools = DesktopTools::default();

        let err = tools
            .call("atuin_desktop_read", json_object(json!({"not_a_field": 1})), &settings)
            .await
            .unwrap()
            .unwrap_err();

        assert!(err.contains("Desktop capture hasn't stored anything"), "{err}");
    }

    /// A failure that shows a broken connection evicts the connection only while the connection
    /// is still the one in the cache. A newer connection that another call opened stays cached.
    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn eviction_spares_a_newer_connection() {
        let harness = cached_tools_with_stopped_daemon().await;
        let tools = &harness.tools;
        let old = tools.cached().unwrap();
        let new = tools.cache(old.client.clone());

        tools.evict(old.generation);
        assert_eq!(tools.cached().map(|cached| cached.generation), Some(new.generation));

        tools.evict(new.generation);
        assert!(tools.cached().is_none());
    }

    /// A dropped transport is retried over a new connection. A timeout evicts the connection
    /// without a retry, which would wait through a second timeout. A refusal keeps the connection.
    #[rstest]
    #[case::refusal(daemon_error(tonic::Status::not_found("gone")), false, false)]
    #[case::failure(daemon_error(tonic::Status::internal("oops")), false, false)]
    #[case::unavailable_from_the_daemon(
        daemon_error(tonic::Status::unavailable("the store isn't open")),
        false,
        false
    )]
    #[case::timeout(RpcError::TimedOut { action: "Reading the segment" }, false, true)]
    fn failures_decide_retry_and_eviction(
        #[case] error: RpcError,
        #[case] retried: bool,
        #[case] evicted: bool,
    ) {
        assert_eq!(error.is_transport_error(), retried);
        assert_eq!(error.breaks_connection(), evicted);
    }

    fn daemon_error(status: tonic::Status) -> RpcError {
        RpcError::Daemon {
            action: "Reading the segment",
            source: status.into(),
        }
    }

    /// The error of a call over the connection of a stopped daemon counts as a dropped transport.
    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn a_stopped_daemon_drops_the_transport() {
        let harness = cached_tools_with_stopped_daemon().await;
        let mut client = harness.tools.cached().unwrap().client;
        let source =
            client.list_segments(atuin_daemon::SegmentsFilter::default()).await.unwrap_err();

        let error = RpcError::Daemon {
            action: "Listing desktop activity",
            source,
        };
        assert!(error.is_transport_error(), "{error:?}");
    }

    /// A stop alone creates the store's directory, to hold the stop file, and doesn't make a
    /// store.
    #[rstest]
    #[case::with_the_store(&["db-1"], true)]
    #[case::with_only_a_stop(&["stopped"], false)]
    #[case::without_the_store(&[], false)]
    fn listed_only_when_the_store_exists(#[case] files: &[&str], #[case] listed: bool) {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::utc();
        settings.data_dir = dir.path().to_path_buf().try_into().unwrap();
        let store = settings.desktop_capture_dir();
        if !files.is_empty() {
            fs_err::create_dir_all(&store).unwrap();
        }
        for file in files {
            fs_err::write(store.join(file), "").unwrap();
        }

        assert_eq!(is_listed(&settings), listed);
    }

    const RECORD: &str = "018f0000-0000-7000-8000-000000000000";

    /// The kinds that the tools take have the names that the tools' own output gives them.
    #[rstest]
    #[case::active(Kind::Active)]
    #[case::dialog(Kind::Dialog)]
    #[case::background(Kind::Background)]
    #[case::notification(Kind::Notification)]
    fn kinds_have_the_names_of_the_output(#[case] kind: Kind) {
        let name = SegmentKind::from(kind).name();
        assert_eq!(serde_json::from_value::<Kind>(serde_json::json!(name)).unwrap(), kind);
    }

    /// A time outside the range of `Timestamp` still gives a whole line, since a failing `Display`
    /// would panic in `to_string`.
    #[rstest]
    fn a_segment_line_survives_a_time_out_of_range() {
        let segment = Segment {
            id: RECORD.to_owned(),
            app: "Settings".to_owned(),
            started_ms: 253_402_300_799_000,
            ended_ms: Some(i64::MAX),
            ..Segment::default()
        };
        let line = SegmentLine {
            segment: &segment,
            tz: &TimeZone::fixed(jiff::tz::Offset::constant(3)),
        }
        .to_string();
        assert!(line.ends_with("| --:-- to --:--"), "{line}");
    }

    #[rstest]
    #[case::short("Display", "\"Display\"")]
    #[case::escaped("say \"hi\"\n\x1b", r#""say \"hi\"\n\u{1b}""#)]
    #[case::apostrophe("Taylor's notes", "\"Taylor's notes\"")]
    fn a_segment_line_quotes_the_title(#[case] title: &str, #[case] quoted: &str) {
        let segment = Segment {
            id: RECORD.to_owned(),
            title: title.to_owned(),
            ..Segment::default()
        };
        let line = SegmentLine {
            segment: &segment,
            tz: &TimeZone::UTC,
        }
        .to_string();
        assert!(line.contains(&format!(" | {quoted} | ")), "{line}");
    }

    /// A page chooses its own title and URL, so a line shows only the start of a long one.
    #[rstest]
    fn a_segment_line_cuts_a_long_title_and_url() {
        let segment = Segment {
            id: RECORD.to_owned(),
            title: "t".repeat(10_000),
            url: Some(format!("https://example.com/{}", "u".repeat(10_000))),
            ..Segment::default()
        };
        let line = SegmentLine {
            segment: &segment,
            tz: &TimeZone::UTC,
        }
        .to_string();
        let title = format!("\"{}…\"", "t".repeat(MAX_FIELD_CHARS));
        let url = format!("https://example.com/{}…", "u".repeat(MAX_FIELD_CHARS - 20));
        assert!(line.contains(&format!(" | {title} | {url} | ")), "{line}");
    }

    #[rstest]
    #[case::open(None, "to now")]
    #[case::closed(Some(1_700_000_100_000), "to 2023-11-14 22:15")]
    fn a_segment_line_names_everything_needed_to_read_it(
        #[case] ended_ms: Option<i64>,
        #[case] ending: &str,
    ) {
        let segment = Segment {
            id: RECORD.to_owned(),
            kind: SegmentKind::Dialog.into(),
            app: "Settings".to_owned(),
            title: "Display".to_owned(),
            url: Some("https://example.com/".to_owned()),
            started_ms: 1_700_000_000_000,
            ended_ms,
            snapshots: 2,
        };
        let line = SegmentLine {
            segment: &segment,
            tz: &TimeZone::UTC,
        }
        .to_string();
        assert_eq!(
            line,
            format!(
                "{RECORD} | Settings | dialog | \"Display\" | https://example.com/ | 2023-11-14 \
                 22:13 {ending}"
            )
        );
    }
}
