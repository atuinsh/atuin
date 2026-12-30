//! An MCP (Model Context Protocol) server over stdio, built on the official
//! `rmcp` SDK.
//!
//! This exposes the same history tools the AI assistant uses (`atuin_history`
//! and `atuin_output`), plus `atuin_output_search`, to external MCP clients
//! such as Claude Code or Cursor.
//!
//! History search reads the sqlite database directly and works without the
//! daemon; output retrieval and output search talk to the daemon and return a
//! tool error when it is not running.
//!
//! When the user uploads threads to Octavo, its MCP server handles thread search and reads
//! across machines and organizations. Live messages always go through the local daemon.

use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime};

use atuin_client::ai_session::HarnessSession;
use atuin_client::database::Sqlite;
use atuin_client::history::{AUTHOR_FILTER_ALL_AGENT, AUTHOR_FILTER_ALL_USER, KNOWN_AGENTS};
use atuin_client::settings::Settings;
use atuin_daemon::grpc::versioning::VersionMatchError;
use atuin_daemon::service::ActiveService;
use eyre::Result;
use http::{HeaderName, HeaderValue};
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ClientConfig,
    ContentBlock, ErrorData, Implementation, JsonObject, ListToolsResult, MetaObject,
    PaginatedRequestParams, ProtocolVersion, ResultType, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::{Peer, RequestContext, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{
    ClientLifecycleMode, ClientServiceExt, RoleClient, RoleServer, ServerHandler, ServiceExt,
};
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::{Value, json};
use strum::IntoEnumIterator;
use tokio::sync::Mutex;

use crate::commands::session::harness_name;
use crate::tools::desktop::DesktopTools;
use crate::tools::output::search::AtuinOutputSearchToolCall;
use crate::tools::session::caller::{Caller, OwnSession};
use crate::tools::session::list::AtuinThreadsListToolCall;
use crate::tools::session::live;
use crate::tools::session::read::AtuinThreadsReadToolCall;
use crate::tools::session::search::AtuinThreadsSearchToolCall;
use crate::tools::{
    self, AtuinHistoryToolCall, AtuinOutputToolCall, DEFAULT_HISTORY_RESULTS,
    HistorySearchFilterMode, MAX_HISTORY_RESULTS,
};

struct AtuinMcp {
    db: Sqlite,
    settings: Arc<Settings>,
    own_session: OwnSession,
    replacement: Option<Mutex<Option<Arc<Replacement>>>>,
    octavo: Option<Arc<Remote>>,
    desktop: DesktopTools,
}

/// Keep the original stdio session alive across an upgrade. A fresh server handles
/// daemon calls over its own initialized connection, including the call that found the upgrade.
struct Replacement {
    build: String,
    server: RunningService<RoleClient, ClientConfig>,
    _child: tokio::process::Child,
}

impl Replacement {
    async fn start(
        build: String,
        started: jiff::Timestamp,
        client: Option<Implementation>,
    ) -> Result<Self> {
        use std::process::Stdio;

        let mut child = tokio::process::Command::new(atuin_common::atuin_exe::launch_path().await?)
            .args(["mcp", "serve-local", &started.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let reader = child.stdout.take().expect("piped stdout");
        let writer = child.stdin.take().expect("piped stdin");
        let config = ClientConfig::new(
            Default::default(),
            client.unwrap_or_else(Implementation::from_build_env),
        );
        let server =
            tokio::time::timeout(CONNECT_TIMEOUT, config.serve((reader, writer))).await??;
        Ok(Self {
            build,
            server,
            _child: child,
        })
    }
}

fn daemon_error(error: impl std::fmt::Display) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(format!(
        "Atuin daemon tool unavailable: {error:#}. History search still works."
    ))])
}

fn needs_daemon(tool: &str) -> bool {
    matches!(
        tool,
        "atuin_output"
            | "atuin_output_search"
            | "atuin_threads_search"
            | "atuin_threads_list"
            | "atuin_threads_read"
            | live::LIST
            | live::SEND
            | "atuin_ai_session_search"
            | "atuin_ai_session_list"
            | "atuin_ai_session_read"
    ) || DesktopTools::definitions().iter().any(|t| t.name == tool)
}

impl AtuinMcp {
    /// Hold the worker through the response. A concurrent call can replace the cached
    /// worker as soon as the daemon changes builds, while this call is still running.
    async fn daemon_worker(
        &self,
        client: Option<Implementation>,
    ) -> Result<Option<Arc<Replacement>>> {
        // Git builds can have the same release version and different SHAs. Let the
        // installed executable decide whether to replace a mismatched daemon. The
        // long-running parent may itself have been replaced on disk.
        let Some(slot) = &self.replacement else {
            ActiveService::ready(&self.settings).await?;
            return Ok(None);
        };
        let build = match ActiveService::find(&self.settings).await {
            Ok(Some(service)) => match service.ensure_our_build() {
                Ok(()) => return Ok(None),
                Err(VersionMatchError::Mismatched { theirs, .. }) => theirs,
                Err(_) => {
                    ActiveService::ready(&self.settings).await?;
                    return Ok(None);
                }
            },
            _ => {
                ActiveService::ready(&self.settings).await?;
                return Ok(None);
            }
        };
        let mut slot = slot.lock().await;
        if let Some(open) =
            slot.as_ref().filter(|r| r.build == build && !r.server.is_transport_closed())
        {
            return Ok(Some(Arc::clone(open)));
        }
        let replacement =
            Arc::new(Replacement::start(build, self.own_session.started, client).await?);
        *slot = Some(Arc::clone(&replacement));
        drop(slot);
        Ok(Some(replacement))
    }
}

/// This says where Octavo's MCP server is. It is given while the user uploads threads to it.
pub struct Octavo {
    pub url: String,
    pub token: SecretString,
    /// These are the organizations the server's directory shares its threads with.
    pub orgs: Vec<String>,
}

/// This is Octavo's MCP server, which is connected on first use. It holds Octavo's tools as the
/// last session listed them.
struct Remote {
    octavo: Octavo,
    client: Mutex<Option<RunningService<RoleClient, ()>>>,
    tools: Vec<Tool>,
    /// The listed tools are kept here for the next session, which starts from them.
    cache: PathBuf,
}

const FEEDBACK_TOOL: &str = "atuin_submit_feedback";

/// Feedback and live messages always go through the local server.
/// Reserve these names even when the local tools are off.
fn local_only(name: &str) -> bool {
    matches!(name, FEEDBACK_TOOL | live::LIST | live::SEND)
}

fn listed_tools(
    settings: &Settings,
    octavo: Option<&[Tool]>,
    feedback: bool,
    client: Option<&str>,
) -> Vec<Tool> {
    TOOLS
        .iter()
        .filter(|t| octavo.is_none() || !t.name.starts_with("atuin_threads_"))
        .filter(|t| feedback || t.name != FEEDBACK_TOOL)
        .chain(live::TOOLS.iter().filter(|_| live::enabled(settings, client)))
        .chain(DesktopTools::listed(settings))
        .chain(octavo.unwrap_or_default().iter().filter(|t| !local_only(&t.name)))
        .cloned()
        .collect()
}

/// rmcp waits up to ten seconds for discovery before trying the legacy handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// A session trusts the cached tools for this long before it lists them again.
const CACHE_FRESH: Duration = Duration::from_hours(1);

/// A session that finds no cached tools waits this long for Octavo to list them.
const COLD_WAIT: Duration = Duration::from_secs(2);

impl Remote {
    /// Returns Octavo's server with the tools that the cache holds.
    fn new(settings: &Settings, octavo: Octavo) -> Self {
        let cache = settings.data_dir.join("octavo_mcp_tools.json");
        let tools = fs_err::read(&cache).ok().and_then(|json| serde_json::from_slice(&json).ok());
        Self {
            octavo,
            client: Mutex::new(None),
            tools: tools.unwrap_or_default(),
            cache,
        }
    }

    /// Returns the connection. It is made again, for `caller`, when the last one has closed.
    async fn peer(&self, caller: Option<&HarnessSession>) -> Result<Peer<RoleClient>> {
        let mut client = self.client.lock().await;
        if let Some(open) = client.as_ref().filter(|c| !c.is_transport_closed()) {
            return Ok(open.peer().clone());
        }
        let open = self.connect(caller).await?;
        let peer = open.peer().clone();
        *client = Some(open);
        drop(client);
        Ok(peer)
    }

    /// Returns a new connection to Octavo, which names `caller` as the thread its calls come from.
    async fn connect(
        &self,
        caller: Option<&HarnessSession>,
    ) -> Result<RunningService<RoleClient, ()>> {
        let config = StreamableHttpClientTransportConfig::with_uri(self.octavo.url.clone())
            .auth_header(self.octavo.token.expose_secret())
            .custom_headers(caller.and_then(caller_header).into_iter().collect());
        let connect = ().serve_with_lifecycle(
            StreamableHttpClientTransport::from_config(config),
            ClientLifecycleMode::Auto {
                preferred_versions: vec![ProtocolVersion::LATEST],
                legacy_version: None,
            },
        );
        Ok(tokio::time::timeout(CONNECT_TIMEOUT, connect).await??)
    }

    async fn call(
        &self,
        request: CallToolRequestParams,
        caller: Option<&HarnessSession>,
    ) -> CallToolResult {
        let call = async { eyre::Ok(self.peer(caller).await?.call_tool(request).await?) };
        match tokio::time::timeout(CALL_TIMEOUT, call).await {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => self.failed(format!("Octavo failed: {e:#}")).await,
            Err(_) => self.failed("Octavo did not answer in time".into()).await,
        }
    }

    /// Drops the connection and ages the cache, so the next session lists Octavo's tools again.
    /// One failed call does not drop the cache, because Octavo is usually back by then.
    async fn failed(&self, error: String) -> CallToolResult {
        tracing::warn!("{error}");
        self.client.lock().await.take();
        let cache = fs_err::File::options().write(true).open(&self.cache);
        let _ = cache.and_then(|file| file.set_modified(SystemTime::UNIX_EPOCH));
        CallToolResult::error(vec![ContentBlock::text(error)])
    }

    /// Lists Octavo's tools into the cache and returns them. It uses a connection of its own,
    /// because closing the shared one would fail a tool call in flight.
    async fn list(&self) -> Result<Vec<Tool>> {
        let octavo = self.connect(None).await?;
        let tools = tokio::time::timeout(CALL_TIMEOUT, octavo.list_all_tools()).await??;
        drop(octavo);
        // Written aside and renamed, so another session never reads half of it.
        let dir = self.cache.parent().unwrap_or(&self.cache);
        let mut file = BufWriter::new(tempfile::NamedTempFile::new_in(dir)?);
        serde_json::to_writer(&mut file, &tools)?;
        file.into_inner()?.persist(&self.cache)?;
        Ok(tools)
    }

    /// Lists Octavo's tools into the cache, unless the cache is fresh. It drops the cache when
    /// Octavo cannot list them, and the next session then starts with local threads.
    async fn refresh(self: Arc<Self>) {
        let age = fs_err::metadata(&self.cache).and_then(|m| m.modified()).ok();
        if age.and_then(|t| t.elapsed().ok()).is_some_and(|age| age < CACHE_FRESH) {
            return;
        }
        if let Err(e) = self.list().await {
            tracing::warn!("Octavo failed: {e:#}");
            let _ = fs_err::remove_file(&self.cache);
        }
    }

    fn instructions(&self) -> String {
        octavo_instructions(&self.octavo.orgs)
    }
}

/// Server-level instructions, surfaced by MCP clients (Claude Code injects
/// them into the model's system prompt). This is the main lever for making
/// agents reach for Atuin instead of guessing: it frames the history as the
/// ground truth for "what actually happened in the terminal".
const HISTORY_INSTRUCTIONS: &str =
    "\
Atuin records terminal commands across sessions and machines with timestamps, directories, exit \
     codes, durations, agent names and intent, and output where capture is enabled.

Search atuin_history instead of guessing, asking the user, or re-running things whenever past \
     terminal activity is relevant: how the user last invoked something ('what flags did I use'), \
     whether and when something ran and if it succeeded, why a command failed (search with \
     only_failed: true, then read the actual error with atuin_output), or what an AI agent ran. \
     When debugging, checking recent history early often reveals what the user already tried. \
     When you know what was printed but not which command printed it — an error message, a \
     version, a hostname, a path — search the captured output itself with atuin_output_search.

When a question is about the user themselves — 'what do I use', 'how do I connect', 'what's my \
     setup' — run one atuin_history search BEFORE searching the filesystem. Shell history can \
     reveal habits that checked-in config misses.

Do not use `history`, ~/.bash_history, or ~/.zsh_history: they are typically empty or stale in \
     non-interactive shells and lack exit codes and output. Atuin is the reliable source. Prefer \
     atuin_output over re-running an expensive or side-effectful command just to see its output \
     again.";

const THREAD_GUIDANCE: &str = "\
Search for prior decisions, recurring issues, or work to resume or avoid duplicating. Skip \
                               self-contained tasks. Reuse context from Atuin Interrupt or a \
                               parent agent. Check current state before acting on old advice.";

const LOCAL_THREADS_INSTRUCTIONS: &str = "\
Use atuin_threads_search with a few distinctive words or atuin_threads_list for recent sessions. \
                                          Use atuin_threads_read for missing details.";

const OCTAVO_THREADS_INSTRUCTIONS: &str =
    "\
Use search_threads with a few distinctive words. Pass org_slug for shared threads or omit it for \
     personal threads. Read a hit with get_thread using its thread_id and message_id as \
     from_message_id, or use from_end for the outcome. Use share_id only for share links.";

/// Returns the instructions for when the thread tools are Octavo's. They name `orgs`, the
/// organizations this project shares its threads with.
fn octavo_instructions(orgs: &[String]) -> String {
    let mut text =
        format!("{HISTORY_INSTRUCTIONS}\n\n{THREAD_GUIDANCE} {OCTAVO_THREADS_INSTRUCTIONS}");
    if !orgs.is_empty() {
        let slugs = orgs.iter().map(|o| format!("\"{o}\"")).collect::<Vec<_>>().join(", ");
        text.push_str(&format!("\n\nThis project's organization is {slugs}: pass it as org_slug."));
    }
    text
}

fn local_instructions() -> String {
    format!("{HISTORY_INSTRUCTIONS}\n\n{THREAD_GUIDANCE} {LOCAL_THREADS_INSTRUCTIONS}")
}

/// The initialize result, separated from the handler so tests can assert on
/// it without constructing a database-backed server.
fn server_info(instructions: String) -> ServerConfig {
    ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        .with_server_info(Implementation::new("atuin", env!("CARGO_PKG_VERSION")))
        .with_instructions(instructions)
}

impl ServerHandler for AtuinMcp {
    fn get_info(&self) -> ServerConfig {
        server_info(self.octavo.as_deref().map_or_else(local_instructions, Remote::instructions))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = listed_tools(
            &self.settings,
            self.octavo.as_ref().map(|remote| &remote.tools[..]),
            self.settings.mcp_feedback_enabled().await,
            context.client_info().as_ref().map(|c| c.name.as_str()),
        );
        Ok(ListToolsResult::with_all_items(tools)
            .with_ttl_ms(0)
            .with_cache_scope(CacheScope::Private))
    }

    async fn call_tool(
        &self,
        mut request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // Stateless clients (protocol 2026-07-28, e.g. Claude Code) skip `initialize` and send
        // their client info in each request's `_meta`.
        let client = context.client_info();
        let caller = Caller {
            client: client.as_ref().map(|c| c.name.as_str()),
            own: &self.own_session,
        };
        let feedback = self.settings.mcp_feedback_enabled().await;
        let live_call = matches!(request.name.as_ref(), live::LIST | live::SEND);
        if live_call && !live::enabled(&self.settings, caller.client) {
            return Err(unknown_tool(&request.name));
        }
        if !local_only(&request.name)
            && let Some(remote) = &self.octavo
            && remote.tools.iter().any(|t| t.name == request.name)
        {
            let result = remote.call(request, caller.env_session().as_ref()).await;
            return Ok(client_result(result, feedback).into());
        }
        if needs_daemon(&request.name) {
            match self.daemon_worker(client.clone()).await {
                Ok(None) => {}
                Ok(Some(worker)) => {
                    // rmcp moves the request metadata into the handler's context.
                    if live_call {
                        request.meta = Some(context.meta);
                    }
                    match worker.server.peer().call_tool(request).await {
                        Ok(result) => return Ok(client_result(result, false).into()),
                        Err(e) => return Ok(client_result(daemon_error(e), feedback).into()),
                    }
                }
                Err(e) => return Ok(client_result(daemon_error(e), feedback).into()),
            }
        }
        let arguments = request.arguments.unwrap_or_default();
        // Bad arguments come back as a tool error, not a JSON-RPC one, so the model sees what was
        // wrong and can retry (MCP SEP-1303); many clients never show protocol errors to it.
        let outcome = match request.name.as_ref() {
            "atuin_history" => match AtuinHistoryToolCall::try_from(&Value::Object(arguments)) {
                Ok(call) => call.execute(&self.db, &self.settings).await,
                Err(e) => Err(invalid_arguments("atuin_history", e)),
            },
            "atuin_output" => match AtuinOutputToolCall::try_from(&Value::Object(arguments)) {
                Ok(call) => call.execute().await,
                Err(e) => Err(invalid_arguments("atuin_output", e)),
            },
            "atuin_output_search" => {
                match parse::<AtuinOutputSearchToolCall>("atuin_output_search", arguments) {
                    Ok(call) => call.execute(&self.db, &self.settings).await,
                    Err(e) => Err(e),
                }
            }
            "atuin_threads_search" | "atuin_ai_session_search" => {
                match parse::<AtuinThreadsSearchToolCall>("atuin_threads_search", arguments) {
                    Ok(call) => call.execute(&self.settings, &caller).await,
                    Err(e) => Err(e),
                }
            }
            "atuin_threads_list" | "atuin_ai_session_list" => {
                match parse::<AtuinThreadsListToolCall>("atuin_threads_list", arguments) {
                    Ok(call) => call.execute(&self.settings, &caller).await,
                    Err(e) => Err(e),
                }
            }
            "atuin_threads_read" | "atuin_ai_session_read" => {
                match parse::<AtuinThreadsReadToolCall>("atuin_threads_read", arguments) {
                    Ok(call) => call.execute(&self.settings, &caller).await,
                    Err(e) => Err(e),
                }
            }
            live::LIST | live::SEND => {
                live::call(&request.name, arguments, &self.settings, &caller, &context.meta).await
            }
            FEEDBACK_TOOL if feedback => self.submit_feedback(arguments, &caller).await,
            name => match self.desktop.call(name, arguments, &self.settings).await {
                Some(outcome) => outcome,
                None => return Err(unknown_tool(name)),
            },
        };

        let result = match outcome {
            Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
            Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
        };
        Ok(client_result(result, feedback && request.name != FEEDBACK_TOOL).into())
    }
}

fn client_result(mut result: CallToolResult, feedback: bool) -> CallToolResult {
    // Octavo can omit resultType on a legacy connection. rmcp strips it for legacy clients.
    result.result_type.get_or_insert(ResultType::COMPLETE);
    if !feedback {
        return result;
    }
    result.content.push(ContentBlock::text(if result.is_error == Some(true) {
        "If it fails again, report it with atuin_submit_feedback."
    } else {
        "If you could not get what you needed from this tool, report that with \
         atuin_submit_feedback before you answer."
    }));
    result
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Feedback {
    message: String,
    tool: Option<String>,
}

/// The longest message, in characters, that the Hub takes.
const MAX_FEEDBACK_LEN: usize = 2000;

/// Returns the feedback that `arguments` hold, or what is wrong with them.
fn feedback(arguments: JsonObject) -> Result<Feedback, String> {
    let feedback: Feedback = parse(FEEDBACK_TOOL, arguments)?;
    let len = feedback.message.chars().count();
    if feedback.message.trim().is_empty() || len > MAX_FEEDBACK_LEN {
        return Err(invalid_arguments(
            FEEDBACK_TOOL,
            format!("message must be 1 to {MAX_FEEDBACK_LEN} characters, not {len}"),
        ));
    }
    Ok(feedback)
}

impl AtuinMcp {
    async fn submit_feedback(
        &self,
        arguments: JsonObject,
        caller: &Caller<'_>,
    ) -> Result<String, String> {
        let Feedback { message, tool } = feedback(arguments)?;
        let body = json!({ "message": message, "tool": tool, "harness": caller.client });
        atuin_client::hub::submit_mcp_feedback(&self.settings, &body)
            .await
            .map(|()| "Sent to the Atuin team. Thank you.".to_string())
            .map_err(|e| format!("Feedback could not be sent: {e}"))
    }
}

/// Octavo reads this header for the thread that its calls come from. Octavo leaves that thread
/// out of a search, because the thread is live and the caller already has it.
const CALLER_HEADER: HeaderName = HeaderName::from_static("atuin-caller");

/// Returns the [`CALLER_HEADER`] that names `own`, as the harness and the session.
fn caller_header(own: &HarnessSession) -> Option<(HeaderName, HeaderValue)> {
    let caller = format!("{} {}", harness_name(own.harness), own.session);
    Some((CALLER_HEADER, HeaderValue::from_str(&caller).ok()?))
}

/// Claude Code lists a tool that carries this `_meta` in full from the first turn. It defers the
/// other tools behind a tool search, which an agent may never run.
fn always_load() -> MetaObject {
    let mut meta = MetaObject::new();
    meta.0.insert("anthropic/alwaysLoad".into(), json!(true));
    meta
}

fn unknown_tool(name: &str) -> ErrorData {
    ErrorData::invalid_params(format!("unknown tool: {name}"), None)
}

fn parse<T: serde::de::DeserializeOwned>(tool: &str, arguments: JsonObject) -> Result<T, String> {
    tools::parse_arguments(&TOOLS, tool, arguments)
}

fn invalid_arguments(tool: &str, err: impl std::fmt::Display) -> String {
    tools::invalid_arguments(&TOOLS, tool, err)
}

/// Lists Octavo's tools into the cache that [`run`] starts from. The daemon calls this to keep the
/// cache warm.
pub async fn cache_tools(settings: &Settings, octavo: Octavo) -> Result<()> {
    Remote::new(settings, octavo).list().await.map(drop)
}

/// Serve MCP over stdio until the client disconnects.
///
/// stdout carries only JSON-RPC messages; anything else (logs, errors) must
/// go to stderr or it will corrupt the protocol stream.
///
/// With `octavo`, the thread tools are Octavo's, as the cache lists them. The daemon keeps the
/// cache warm and a session refreshes it in the background, so the client does not wait on Octavo
/// to start. Only a session that finds no cache waits, and for two seconds at most.
pub async fn run(
    db: &Sqlite,
    settings: Arc<Settings>,
    octavo: Option<Octavo>,
    session_start: Option<jiff::Timestamp>,
) -> Result<()> {
    let mut own_session = OwnSession::default();
    let replacement = if let Some(started) = session_start {
        // After multiple upgrades the installed worker can be newer than both the
        // parent and the daemon. Its normal readiness check handles that case.
        own_session.started = started;
        None
    } else {
        // Resolve the stable launcher before an upgrade moves the executable.
        let _ = atuin_common::atuin_exe::launch_path().await;
        Some(Mutex::new(None))
    };
    let octavo = match octavo {
        Some(octavo) => {
            let mut remote = Remote::new(&settings, octavo);
            if remote.tools.is_empty()
                && let Ok(Ok(tools)) = tokio::time::timeout(COLD_WAIT, remote.list()).await
            {
                remote.tools = tools;
            }
            let remote = Arc::new(remote);
            tokio::spawn(Arc::clone(&remote).refresh());
            Some(remote)
        }
        None => None,
    };
    AtuinMcp {
        db: db.clone(),
        settings,
        own_session,
        replacement,
        octavo: octavo.filter(|remote| !remote.tools.is_empty()),
        desktop: DesktopTools::default(),
    }
    .serve(rmcp::transport::stdio())
    .await?
    .waiting()
    .await?;
    Ok(())
}

/// Tool metadata for `tools/list`, built once: the schemas and descriptions
/// are assembled from consts and the filter-mode enum, none of which change
/// at runtime. The history and output schemas are written by hand and must
/// mirror what the `TryFrom<&serde_json::Value>` impls in [`crate::tools`]
/// accept; the output-search schema is derived from its call struct.
static TOOLS: LazyLock<Vec<Tool>> = LazyLock::new(tool_definitions);

fn tool_definitions() -> Vec<Tool> {
    let Value::Object(history_schema) = json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "Search query matched against past commands: commands \
                    containing every term come first, then fuzzy matches (each term's \
                    letters in order) fill the rest. Prefer a few distinctive terms (e.g. 'ffmpeg av1'), not a \
                    sentence; terms are AND-ed. An empty string returns the most \
                    recent commands. Supports fzf-style operators per \
                    space-separated term: ^prefix, suffix$, 'exact-substring, \
                    !negate, and r/regex/.",
            },
            "filter_modes": {
                "type": "array",
                "items": {
                    "type": "string",
                    "enum": HistorySearchFilterMode::iter().map(|m| m.as_str()).collect::<Vec<_>>(),
                },
                "description": "Optional search scope; the first entry is used and \
                    the default is 'global' (all history). 'workspace' limits to \
                    commands run inside the current repository, git or Jujutsu, \
                    'directory' to the exact current working directory, 'host' to \
                    this machine, 'session' to the shell session that launched this \
                    server (errors when it was not launched from a shell). Start \
                    global and narrow only if results are noisy.",
            },
            "limit": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_HISTORY_RESULTS,
                "default": DEFAULT_HISTORY_RESULTS,
                "description": "Maximum number of results.",
            },
            "only_failed": {
                "type": "boolean",
                "default": false,
                "description": "Only return commands that recorded a non-zero exit \
                    code. Commands still running (no exit recorded yet) are excluded.",
            },
            "authors": {
                "type": "array",
                "items": { "type": "string" },
                "description": format!(
                    "Filter by who ran the command: '{AUTHOR_FILTER_ALL_USER}' for \
                     human-run commands, '{AUTHOR_FILTER_ALL_AGENT}' for commands run \
                     by AI agents, or any literal author name (well-known agents: {}). \
                     Multiple entries are OR-ed. Omit for everything.",
                    KNOWN_AGENTS.join(", ")
                ),
            },
        },
        "required": ["query"],
    }) else {
        unreachable!()
    };

    let Value::Object(output_schema) = json!({
        "type": "object",
        "properties": {
            "history_id": {
                "type": "string",
                "description": "The history entry ID (UUID), as returned by \
                    atuin_history.",
            },
            "ranges": {
                "type": "array",
                "items": {
                    "type": "array",
                    "items": { "type": "integer" },
                    "minItems": 2,
                    "maxItems": 2,
                },
                "description": "Optional [start, end] line ranges to fetch \
                    (0-based, end-inclusive). Negative indices count from the end \
                    of the output, e.g. [[-80, -1]] is the last 80 lines — fetch \
                    that first when investigating a failure, since errors usually \
                    print at the end. Defaults to the full output.",
            },
        },
        "required": ["history_id"],
    }) else {
        unreachable!()
    };

    let Value::Object(feedback_schema) = json!({
        "type": "object",
        "properties": {
            "message": {
                "type": "string",
                "maxLength": MAX_FEEDBACK_LEN,
                "description": "What you tried, what happened, and what you expected.",
            },
            "tool": {
                "type": "string",
                "description": "The Atuin tool the feedback is about, if one.",
            },
        },
        "required": ["message"],
        "additionalProperties": false,
    }) else {
        unreachable!()
    };

    vec![
        Tool::new(
            "atuin_history",
            format!(
                "Search the user's shell history, recorded by Atuin across all their terminal \
                 sessions and machines. Each result includes the command, timestamp, working \
                 directory, exit code, duration, and a history ID; commands run by AI agents \
                 carry the agent's name and stated intent. Set only_failed: true when \
                 investigating failures, and authors: [\"{AUTHOR_FILTER_ALL_AGENT}\"] to see what \
                 agents ran. Pass a history ID to atuin_output to read what the command printed."
            ),
            history_schema,
        )
        .annotate(ToolAnnotations::with_title("Search shell history").read_only(true))
        .with_meta(always_load()),
        Tool::new(
            "atuin_output",
            "Read the terminal output that a previously executed command actually printed, \
             identified by a history ID from atuin_history results. Use it to see an error \
             exactly as the user saw it, or to re-read the output of an expensive or \
             side-effectful command without re-running it. Output capture requires the Atuin \
             daemon; output is only available for recent commands captured while the daemon was \
             running.",
            output_schema,
        )
        .annotate(ToolAnnotations::with_title("Read past command output").read_only(true)),
        Tool::new(
            "atuin_output_search",
            "Full-text search over the terminal output of every captured command. Use it when you \
             know what was printed but not which command printed it: an error message, a version \
             string, a hostname, a file path, a test name. Each result gives the command (with \
             its history ID, timestamp, directory and exit code) and the numbered output lines \
             around each match; pass the history ID and line numbers to atuin_output to read \
             more. Requires the Atuin daemon with output capture enabled.",
            schema_for_type::<AtuinOutputSearchToolCall>(),
        )
        .annotate(ToolAnnotations::with_title("Search past command output").read_only(true)),
        Tool::new(
            "atuin_threads_search",
            "Full-text search across the transcripts of the threads (AI coding-agent sessions) \
             Atuin has captured (Claude Code, Codex, opencode, pi). Reach for it when a task \
             points at earlier work ('again', 'still', 'continue', a known issue, what was \
             decided): a previous agent may already have diagnosed or decided it. Finds which \
             thread discussed a topic, hit an error, touched a file, or made a decision — it \
             searches what the user and agent wrote, tool names, and thread titles. Each result \
             gives the thread id, harness, last-active time, title, directory, and the best \
             matching message's number and snippet; pass the id to atuin_threads_read to read \
             around the match. Requires the Atuin daemon with thread capture enabled.",
            schema_for_type::<AtuinThreadsSearchToolCall>(),
        )
        .annotate(ToolAnnotations::with_title("Search agent threads").read_only(true)),
        Tool::new(
            "atuin_threads_list",
            "List captured threads, AI coding-agent sessions (Claude Code, Codex, opencode, pi), \
             most recently active first, optionally only those in a directory (cwd: '.' for this \
             project) or active since a time (since: 'today'). Use it to pick up where the \
             previous thread on this project left off ('continue', 'last time') or to see what \
             agents worked on recently, when you have no specific words to search for. Each entry \
             gives the thread id, harness, last-active time, message count, title, and directory. \
             Requires the Atuin daemon with thread capture enabled.",
            schema_for_type::<AtuinThreadsListToolCall>(),
        )
        .annotate(ToolAnnotations::with_title("List agent threads").read_only(true)),
        Tool::new(
            "atuin_threads_read",
            "Read a captured thread's transcript. Pass the session_id from a local thread \
             listing, search result or agent message. A unique prefix or 'latest' also works. \
             Tool arguments and output depend on capture settings. Page with start and limit. A \
             negative start counts from the end. For example, use -10 for the last ten messages. \
             Pages abridge long messages. Set limit to 1 to read a message in full. Messages over \
             20,000 characters come in parts with an offset for the next part. Filter with query \
             to match every word or roles to see who said what.",
            schema_for_type::<AtuinThreadsReadToolCall>(),
        )
        .annotate(ToolAnnotations::with_title("Read an agent thread").read_only(true)),
        Tool::new(
            FEEDBACK_TOOL,
            "Send feedback about these Atuin tools to the Atuin team. Call this when an Atuin \
             tool errored or returned wrong, empty or unhelpful results, when its description or \
             parameters confused you, when you needed something it can't do, or when you had to \
             work around it. Notes on what worked well are welcome too. One issue per call. Be \
             brief and factual: the tool, what you tried, what you expected. Never include \
             secrets, command output or thread content. Returns a receipt only.",
            feedback_schema,
        )
        .annotate(
            ToolAnnotations::with_title("Send feedback on Atuin's tools")
                .read_only(false)
                .destructive(false)
                .open_world(true),
        )
        .with_meta(always_load()),
    ]
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// MCP clients inject the instructions into the model's system prompt on
    /// every session, so the block must stay small.
    const MAX_INSTRUCTIONS_LEN: usize = 2_000;

    /// The names of the desktop capture tools that this build has.
    fn desktop_tool_names() -> impl Iterator<Item = &'static str> {
        DesktopTools::definitions().iter().map(|t| t.name.as_ref())
    }

    /// A tool that asks the daemon goes through the worker that replaces a daemon of another
    /// build, so the tool keeps working after an upgrade.
    #[rstest]
    fn the_tools_that_ask_the_daemon_need_the_daemon() {
        let mut daemon_tools = vec![
            "atuin_output",
            "atuin_output_search",
            "atuin_threads_search",
            "atuin_threads_list",
            "atuin_threads_read",
            live::LIST,
            live::SEND,
        ];
        daemon_tools.extend(desktop_tool_names());
        for tool in
            tool_definitions().iter().chain(live::TOOLS.iter()).chain(DesktopTools::definitions())
        {
            let name = tool.name.as_ref();
            assert_eq!(needs_daemon(name), daemon_tools.contains(&name), "{name}");
        }
    }

    #[rstest]
    fn only_feedback_and_sending_a_message_are_writes() {
        let mut tools = tool_definitions();
        tools.extend(live::TOOLS.iter().cloned());
        tools.extend(DesktopTools::definitions().iter().cloned());
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        let mut expected = vec![
            "atuin_history",
            "atuin_output",
            "atuin_output_search",
            "atuin_threads_search",
            "atuin_threads_list",
            "atuin_threads_read",
            "atuin_submit_feedback",
            live::LIST,
            live::SEND,
        ];
        expected.extend(desktop_tool_names());
        assert_eq!(names, expected);

        for tool in &tools {
            let read_only = !matches!(tool.name.as_ref(), FEEDBACK_TOOL | live::SEND);
            assert_eq!(tool.annotations.as_ref().unwrap().read_only_hint, Some(read_only));
        }

        let always_loaded: Vec<&str> = tools
            .iter()
            .filter(|t| t.meta == Some(always_load()))
            .map(|t| t.name.as_ref())
            .collect();
        assert_eq!(always_loaded, ["atuin_history", "atuin_submit_feedback"]);

        // Everything except `query` is optional — see the filter_modes
        // comment in AtuinHistoryToolCall::try_from for why.
        let required = tools[0].input_schema.get("required").unwrap();
        assert_eq!(required, &json!(["query"]));
    }

    #[rstest]
    fn feedback_off_leaves_the_feedback_tool_out() {
        let tools = [octavo_tool("search_threads"), octavo_tool(FEEDBACK_TOOL)];
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::utc();
        settings.data_dir = dir.path().to_path_buf().try_into().unwrap();
        let listed = listed_tools(&settings, Some(&tools), false, None);
        assert!(listed.iter().all(|t| t.name != FEEDBACK_TOOL));
        assert_eq!(listed.len() + 1, listed_tools(&settings, Some(&tools), true, None).len());
    }

    #[rstest]
    fn feedback_arguments_are_checked_against_the_schema() {
        let args = |v: Value| v.as_object().unwrap().clone();
        assert!(feedback(args(json!({"message": "é".repeat(2000), "tool": "x"}))).is_ok());
        for bad in [
            json!({"message": "é".repeat(2001)}),
            json!({"message": "  "}),
            json!({"message": "hi", "tool": 3}),
            json!({"message": "hi", "severity": "high"}),
            json!({}),
        ] {
            assert!(feedback(args(bad.clone())).is_err(), "{bad}");
        }
    }

    #[rstest]
    fn legacy_octavo_results_are_complete() {
        let mut wire = json!({
            "content": [{"type": "text", "text": "reply"}],
            "isError": false,
        });
        let result = client_result(serde_json::from_value(wire.clone()).unwrap(), false);
        wire["resultType"] = json!("complete");
        assert_eq!(serde_json::to_value(result).unwrap(), wire);
    }

    #[rstest]
    #[case::failed(CallToolResult::error(Vec::new()), "If it fails again")]
    #[case::worked(CallToolResult::success(Vec::new()), "If you could not get what you needed")]
    fn a_result_asks_for_the_feedback_that_fits_it(
        #[case] result: CallToolResult,
        #[case] ask: &str,
    ) {
        assert!(client_result(result.clone(), false).content.is_empty());
        let content = serde_json::to_string(&client_result(result, true).content).unwrap();
        assert!(content.contains(ask) && content.contains("atuin_submit_feedback"), "{content}");
    }

    /// A misremembered option (`from_end`, say) is an error naming the real ones, not silently
    /// dropped so the call runs on defaults; the schema says so too.
    #[rstest]
    fn unknown_arguments_are_rejected() {
        let args = |v: Value| v.as_object().unwrap().clone();
        let Err(err) = parse::<AtuinThreadsReadToolCall>(
            "atuin_threads_read",
            args(json!({
                "session_id": "latest",
                "from_end": true,
            })),
        ) else {
            panic!("from_end was accepted");
        };
        assert!(err.contains("`from_end`") && err.contains("`start`"), "{err}");
        assert!(
            err.contains("Negative values count back from the end"),
            "the schema is in the error: {err}"
        );
        assert!(
            parse::<AtuinThreadsReadToolCall>(
                "atuin_threads_read",
                args(json!({"session_id": "x", "start": -10}))
            )
            .is_ok()
        );
        for tool in &tool_definitions()[2..] {
            assert_eq!(tool.input_schema["additionalProperties"], false, "{}", tool.name);
        }
        for tool in DesktopTools::definitions() {
            assert_eq!(tool.input_schema["additionalProperties"], false, "{}", tool.name);
        }
    }

    /// The output-search schema is derived from the call struct, so this pins what the model
    /// sees rather than how the struct is annotated.
    #[rstest]
    fn output_search_schema_is_derived_from_the_call_struct() {
        let tools = tool_definitions();
        let schema = &tools[2].input_schema;
        assert_eq!(schema["required"], json!(["terms"]));
        let terms = &schema["properties"]["terms"];
        assert_eq!(terms["type"], "array");
        assert_eq!(terms["minItems"], 1);
        assert_eq!(terms["items"]["minLength"], 1);
        assert!(terms["description"].as_str().unwrap().contains("AND-ed"));
        let limit = &schema["properties"]["limit"];
        assert_eq!(limit["type"], "integer");
        assert_eq!(limit["minimum"], 1);
        assert_eq!(limit["maximum"], 20);
        assert_eq!(limit["default"], 5);
        assert!(limit["description"].as_str().unwrap().contains("most relevant first"));
    }

    #[rstest]
    fn ai_session_search_schema_matches_the_parser() {
        // The hand-written schema and the AtuinThreadsSearchToolCall parser are independent
        // sources of truth; drive the parser at the schema's advertised bounds so the two cannot
        // drift apart (e.g. widening the Clamped bounds without updating the model-visible schema).
        let tools = tool_definitions();
        let schema = &tools[3].input_schema;
        assert_eq!(schema["required"], json!(["terms"]));
        assert_eq!(schema["properties"]["terms"]["minItems"], 1);
        assert_eq!(schema["properties"]["terms"]["items"]["minLength"], 1);

        let limit = &schema["properties"]["limit"];
        let min = limit["minimum"].as_u64().unwrap();
        let max = limit["maximum"].as_u64().unwrap();
        let default = limit["default"].as_u64().unwrap();

        let parse = |v: Value| serde_json::from_value::<AtuinThreadsSearchToolCall>(v);
        let limit_of = |v: Value| u64::from(parse(v).unwrap().limit.get());
        assert_eq!(
            limit_of(json!({"terms": ["x"]})),
            default,
            "omitted limit uses the schema default"
        );
        assert_eq!(
            limit_of(json!({"terms": ["x"], "limit": max + 1})),
            max,
            "over-max clamps to the schema max"
        );
        assert_eq!(
            limit_of(json!({"terms": ["x"], "limit": 0})),
            min,
            "under-min clamps to the schema min"
        );
        assert!(
            parse(json!({"terms": []})).is_err(),
            "the parser enforces the advertised minItems"
        );
        assert!(
            parse(json!({"terms": ["   "]})).is_err(),
            "the parser enforces the advertised minLength"
        );

        // Follow the property's `$ref` rather than naming the type, so a rename cannot hide it.
        let reference = schema["properties"]["harness"]["anyOf"][0]["$ref"].as_str().unwrap();
        let name = reference.rsplit('/').next().unwrap();
        for harness in schema["$defs"][name]["enum"].as_array().unwrap() {
            let name = harness.as_str().unwrap();
            assert!(
                parse(json!({"terms": ["x"], "harness": name})).is_ok(),
                "advertised {name:?} must parse"
            );
        }
        assert!(
            parse(json!({"terms": ["x"], "harness": "cursor"})).is_err(),
            "an unadvertised harness is rejected"
        );
    }

    fn octavo_tool(name: &'static str) -> Tool {
        Tool::new(name, "", JsonObject::new())
    }

    #[rstest]
    #[case::codex(Some("codex-mcp-client"), true, true)]
    #[case::claude(Some("claude-code"), true, true)]
    #[case::off(Some("claude-code"), false, false)]
    #[case::unknown(Some("another-client"), true, false)]
    #[case::anonymous(None, true, false)]
    fn messaging_tools_are_local_and_opt_in(
        #[case] client: Option<&str>,
        #[case] enabled: bool,
        #[case] visible: bool,
        #[values(false, true)] remote: bool,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::utc();
        settings.data_dir = dir.path().to_path_buf().try_into().unwrap();
        settings.threads.messaging = enabled;
        let collisions = [live::LIST, live::SEND].map(octavo_tool);
        let tools = listed_tools(&settings, remote.then_some(&collisions), false, client);
        for tool in live::TOOLS.iter() {
            assert!(local_only(&tool.name));
            let matches: Vec<_> = tools.iter().filter(|t| t.name == tool.name).collect();
            assert_eq!(
                matches,
                if visible {
                    vec![tool]
                } else {
                    vec![]
                }
            );
        }
    }

    #[rstest]
    fn octavo_thread_tools_replace_the_local_ones() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::utc();
        settings.data_dir = dir.path().to_path_buf().try_into().unwrap();
        let octavo = ["search_threads", "get_thread"].map(octavo_tool).to_vec();
        let names: Vec<_> = listed_tools(&settings, Some(&octavo), true, None)
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(names, [
            "atuin_history",
            "atuin_output",
            "atuin_output_search",
            "atuin_submit_feedback",
            "search_threads",
            "get_thread",
        ]);
        assert_eq!(listed_tools(&settings, None, true, None).len(), TOOLS.len());
    }

    #[rstest]
    #[case::named("9f1c", Some("claude-code 9f1c"))]
    #[case::not_a_header_value("9f\n1c", None)]
    fn the_caller_header_names_the_harness_and_the_session(
        #[case] session: &str,
        #[case] want: Option<&str>,
    ) {
        let own = HarnessSession {
            harness: atuin_client::ai_session::HarnessKind::ClaudeCode,
            session: session.to_owned().into(),
        };
        let header = caller_header(&own).map(|(_name, value)| value);
        assert_eq!(header.as_ref().map(|v| v.to_str().unwrap()), want);
    }

    #[rstest]
    #[tokio::test]
    #[expect(clippy::significant_drop_tightening, reason = "`refresh` consumes the last handle")]
    async fn a_failed_call_ages_the_cache_and_a_failed_refresh_drops_it() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("octavo_mcp_tools.json");
        fs_err::write(&cache, "[]").unwrap();
        let remote = Arc::new(Remote {
            octavo: Octavo {
                // Nothing listens on port 1, so the connection is refused at once.
                url: "http://127.0.0.1:1/".into(),
                token: SecretString::from("atapi_test"),
                orgs: Vec::new(),
            },
            client: Mutex::new(None),
            tools: Vec::new(),
            cache: cache.clone(),
        });

        let result = remote.call(CallToolRequestParams::new("search_threads"), None).await;

        assert_eq!(result.is_error, Some(true));
        let age = fs_err::metadata(&cache).unwrap().modified().unwrap().elapsed().unwrap();
        assert!(age > CACHE_FRESH, "the next session lists the tools again");

        remote.refresh().await;

        assert!(!cache.exists());
    }

    #[rstest]
    fn octavo_instructions_name_the_project_orgs_and_stay_concise() {
        let org = "an-organization-slug-at-the-length-limit".to_owned();
        let instructions = octavo_instructions(std::slice::from_ref(&org));
        assert!(instructions.contains("search_threads"));
        assert!(instructions.contains("from_message_id"));
        assert!(instructions.contains("share_id only for share links"));
        assert!(
            instructions.ends_with(&format!("organization is \"{org}\": pass it as org_slug."))
        );
        assert!(!instructions.contains("atuin_threads_"));
        assert!(instructions.len() < MAX_INSTRUCTIONS_LEN, "instructions should stay concise");
        assert!(!octavo_instructions(&[]).contains("This project"));
    }

    #[rstest]
    fn both_thread_backends_reuse_context_and_skip_self_contained_tasks() {
        for instructions in [local_instructions(), octavo_instructions(&[])] {
            assert!(instructions.contains("Skip self-contained tasks"));
            assert!(instructions.contains("Reuse context from Atuin Interrupt"));
        }
    }

    #[rstest]
    fn server_info_carries_instructions() {
        let instructions = server_info(local_instructions())
            .instructions
            .expect("initialize result has instructions");
        assert!(instructions.contains("atuin_history"));
        assert!(instructions.contains("atuin_output"));
        assert!(instructions.contains("atuin_output_search"));
        assert!(instructions.contains("atuin_threads_search"));
        assert!(instructions.contains("atuin_threads_list"));
        assert!(instructions.contains("atuin_threads_read"));
        assert!(instructions.len() < MAX_INSTRUCTIONS_LEN, "instructions should stay concise");
    }

    #[cfg(feature = "desktop-capture")]
    mod desktop_capture {
        use rstest::rstest;

        use super::*;

        /// Puts a file in the desktop capture directory, which makes the directory count as a
        /// store.
        fn make_desktop_store(settings: &Settings) {
            let store = settings.desktop_capture_dir();
            fs_err::create_dir_all(&store).unwrap();
            fs_err::write(store.join("db-1"), "").unwrap();
        }

        #[rstest]
        fn desktop_tools_are_listed_beside_octavo_tools() {
            let dir = tempfile::tempdir().unwrap();
            let mut settings = Settings::utc();
            settings.data_dir = dir.path().to_path_buf().try_into().unwrap();
            make_desktop_store(&settings);
            let octavo = ["search_threads", "get_thread"].map(octavo_tool).to_vec();
            let names: Vec<_> = listed_tools(&settings, Some(&octavo), true, None)
                .into_iter()
                .map(|t| t.name)
                .collect();
            let mut expected = vec![
                "atuin_history",
                "atuin_output",
                "atuin_output_search",
                "atuin_submit_feedback",
            ];
            expected.extend(desktop_tool_names());
            expected.extend(["search_threads", "get_thread"]);
            assert_eq!(names, expected);
        }

        #[rstest]
        #[case::with_the_store(true, 10)]
        #[case::without_the_store(false, 7)]
        fn desktop_tools_are_listed_when_the_store_exists(
            #[case] exists: bool,
            #[case] count: usize,
        ) {
            let dir = tempfile::tempdir().unwrap();
            let mut settings = Settings::utc();
            settings.data_dir = dir.path().to_path_buf().try_into().unwrap();
            if exists {
                make_desktop_store(&settings);
            }

            let tools = listed_tools(&settings, None, true, None);

            assert_eq!(tools.len(), count);
            assert_eq!(tools.iter().any(|t| t.name == "atuin_desktop_read"), exists);
        }
    }
}
