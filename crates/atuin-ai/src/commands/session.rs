//! `atuin threads` -- a client for the daemon's `ai.session.AiSession` service, and resume.
//!
//! Thin wrappers around [`AiClient`] plus rendering. Every subcommand resolves a selector to a
//! thread, calls the matching RPC, decodes what the daemon streams into the domain types, and
//! renders them either as human-readable text or as JSON/NDJSON for scripting.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, IsTerminal, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::pin::Pin;

use atuin_client::ai_session::{
    AtuinSessionId, HarnessKind, HarnessSession, Message, MessageRole, SearchTerms, Session,
    SessionFilter, SessionMatch,
};
use atuin_client::settings::Settings;
use atuin_common::harnesstools::session::model::reasoning_label;
use atuin_common::harnesstools::session::pushed::PushedMessage;
use atuin_common::harnesstools::session::{Content, ParentKind, Role, StopReason, Usage};
use atuin_common::path::AbsPathBuf;
use atuin_common::string::highlighted::HighlightedString;
use atuin_common::time::{DurationExt as _, TimestampExt as _};
use atuin_common::userio;
use atuin_daemon::AiClient;
use atuin_daemon::grpc::ai::session::pb::{
    ImportSessionsEvent, import_sessions_event, tail_sessions_event,
};
use atuin_daemon::session_capture::Origin;
use atuin_domain::record::HostId;
use clap::{Args, Subcommand, ValueEnum};
use eyre::{Result, eyre};
use futures::{Stream, StreamExt, TryStreamExt};
use jiff::Timestamp;
use jiff::tz::{Offset, TimeZone};
use serde::Serialize;
use strum_macros::IntoStaticStr;

mod delete;
pub(super) mod octavo;

/// How a subcommand's output is rendered.
#[derive(Args, Debug)]
pub struct Output {
    /// How output is rendered.
    #[arg(long, value_enum, default_value_t = Style::Auto)]
    style: Style,
}

impl Output {
    pub(super) fn style(&self) -> Style {
        self.style.resolve()
    }
}

/// Filters shared by `threads list` and `threads search`.
#[derive(Args, Debug, Default)]
pub struct ThreadFilters {
    /// Only threads whose working directory is at or under this one.
    #[arg(long, value_name = "DIR")]
    workspace: Option<PathBuf>,

    /// Only threads active at or after this time, as RFC 3339 (`2026-11-27T18:00:00Z`).
    #[arg(long, value_name = "TIME")]
    since: Option<Timestamp>,

    /// Leave out the threads of subagents.
    #[arg(long)]
    exclude_subagents: bool,

    /// Only threads captured on this machine, with those from before atuin recorded where
    /// each was, which can only be this machine's.
    #[arg(long)]
    this_host: bool,
}

impl ThreadFilters {
    async fn into_session_filter(
        self,
        settings: &Settings,
        harness: Option<HarnessArg>,
        roles: Vec<RoleArg>,
    ) -> Result<SessionFilter> {
        let host = if self.this_host {
            Some(settings.host_id().await?)
        } else {
            None
        };
        self.build_filter(host, harness, roles)
    }

    fn build_filter(
        self,
        host: Option<HostId>,
        harness: Option<HarnessArg>,
        roles: Vec<RoleArg>,
    ) -> Result<SessionFilter> {
        Ok(SessionFilter {
            // The daemon compares it with the absolute directories threads ran in, as the
            // shell names them: `..` folded, symlinks kept.
            workspace: self
                .workspace
                .map(|dir| {
                    AbsPathBuf::from_current_dir(dir)
                        .map(|dir| dir.normalize_lexically().into_path_buf())
                })
                .transpose()?,
            host,
            or_unrecorded: self.this_host,
            harness: harness.map(HarnessKind::from),
            updated_since: self.since,
            exclude_subagents: self.exclude_subagents,
            roles: roles.into_iter().map(MessageRole::from).collect(),
            ..SessionFilter::default()
        })
    }
}

/// `atuin threads`.
#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// List captured threads, newest first.
    List {
        #[command(flatten)]
        filters: ThreadFilters,

        /// At most this many threads, the most recently active.
        #[arg(long, value_name = "N")]
        limit: Option<NonZeroUsize>,

        #[command(flatten)]
        output: Output,
    },

    /// Show a thread and its messages. Accepts an id, a harness id or `latest`.
    Show {
        /// Id (its last 8 digits, as `list` shows them, are enough) or harness id (a unique prefix
        /// is enough), or `latest` for the most recently active thread.
        #[arg(value_name = "ID|latest")]
        thread: String,

        #[command(flatten)]
        output: Output,
    },

    /// Delete personal threads or one message. Devices that sync Threads receive the deletion.
    ///
    /// A deleted thread stays deleted if the agent writes more lines to it. Agent files and
    /// existing Hub copies stay in place. Encrypted sync history can still contain the data.
    Delete(delete::Delete),

    /// Show whether a thread is captured, and who can open it on Atuin Hub.
    Status {
        #[arg(value_name = "ID|latest")]
        thread: String,

        #[command(flatten)]
        output: Output,
    },

    #[command(about = "Full-text search across captured threads, most relevant first.")]
    Search {
        #[arg(
            value_name = "QUERY",
            required = true,
            help = "Words to look for in thread titles, message text, reasoning, and tool calls; \
                    all must appear. Quote words to find them together, in that order. Use `--` \
                    before a query that starts with `-`"
        )]
        query: Vec<String>,
        #[arg(long, value_enum, help = "Only search threads from this harness")]
        harness: Option<HarnessArg>,
        #[command(flatten)]
        filters: ThreadFilters,
        #[arg(
            long,
            value_enum,
            value_name = "ROLE",
            value_delimiter = ',',
            help = "Only match messages from these roles (repeat or comma-separate for several)"
        )]
        role: Vec<RoleArg>,
        #[arg(
            long,
            default_value_t = 10,
            value_name = "N",
            help = "Maximum threads to return; 0 for unbounded"
        )]
        limit: u32,

        #[command(flatten)]
        output: Output,
    },

    /// Follow threads and messages as they are recorded (until interrupted).
    Tail {
        #[command(flatten)]
        output: Output,
    },

    /// Import every thread the agents have on this machine, including those capture leaves
    /// alone: the ones nobody has gone on with since it was turned on.
    Import {
        /// Only import threads from this harness.
        #[arg(long, value_enum)]
        harness: Option<HarnessArg>,

        #[command(flatten)]
        output: Output,
    },

    /// Capture messages an agent hands over, one JSON object per line on stdin, as capture does
    /// its transcript's. Messages already captured are skipped.
    #[command(after_long_help = PUSH_FORMAT)]
    Push {
        /// The harness the thread is from.
        #[arg(long, value_enum)]
        harness: HarnessArg,

        /// The thread's id, as its harness names it.
        #[arg(long)]
        session: String,
    },

    /// Pick a captured thread and resume it.
    Resume(super::resume::Cmd),

    /// What `atuin threads enable` did before `atuin setup` did it, kept so that the scripts still
    /// running it say what to run instead.
    #[command(hide = true)]
    Enable,
}

/// A harness named on the command line (`--harness`, `--in`) or in an MCP tool call, so every
/// place that takes one accepts the same names: the ones [`harness_name`] shows, with `claude`
/// as a hidden synonym of `claude-code`.
///
/// Only harnesses a capture path can actually produce are offered (see `AnyHarness`): advertising
/// one without a capture source would return empty for every query.
#[derive(
    Copy, Clone, Debug, PartialEq, Eq, ValueEnum, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessArg {
    #[value(alias = "claude")]
    #[serde(alias = "claude")]
    ClaudeCode,
    Codex,
    Copilot,
    #[value(alias = "grok-build")]
    #[serde(alias = "grok-build")]
    Grok,
    #[value(alias = "hermes-agent")]
    #[serde(alias = "hermes-agent")]
    Hermes,
    #[value(alias = "kiro-cli")]
    #[serde(alias = "kiro-cli")]
    Kiro,
    Opencode,
    Pi,
    Omp,
    Amp,
    #[value(alias = "mistral-vibe")]
    #[serde(alias = "mistral-vibe")]
    Vibe,
    #[value(alias = "agy")]
    #[serde(alias = "agy")]
    Antigravity,
    #[value(alias = "kimi-code")]
    #[serde(alias = "kimi-code")]
    Kimi,
}

impl From<HarnessArg> for HarnessKind {
    fn from(value: HarnessArg) -> Self {
        match value {
            HarnessArg::ClaudeCode => Self::ClaudeCode,
            HarnessArg::Codex => Self::Codex,
            HarnessArg::Copilot => Self::Copilot,
            HarnessArg::Grok => Self::Grok,
            HarnessArg::Hermes => Self::Hermes,
            HarnessArg::Kiro => Self::Kiro,
            HarnessArg::Opencode => Self::Opencode,
            HarnessArg::Pi => Self::Pi,
            HarnessArg::Omp => Self::Omp,
            HarnessArg::Amp => Self::Amp,
            HarnessArg::Vibe => Self::Vibe,
            HarnessArg::Antigravity => Self::Antigravity,
            HarnessArg::Kimi => Self::Kimi,
        }
    }
}

/// Who a message is from, as `--role` and MCP `roles` filter it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    ValueEnum,
    serde::Deserialize,
    schemars::JsonSchema,
    IntoStaticStr,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum RoleArg {
    User,
    Assistant,
    Tool,
    Harness,
}

impl From<RoleArg> for MessageRole {
    fn from(value: RoleArg) -> Self {
        match value {
            RoleArg::User => Self::User,
            RoleArg::Assistant => Self::Assistant,
            RoleArg::Tool => Self::Tool,
            RoleArg::Harness => Self::Harness,
        }
    }
}

#[derive(Copy, Clone, Debug, ValueEnum)]
pub(super) enum Style {
    /// Pretty when writing to a terminal, plain otherwise.
    Auto,
    Plain,
    Pretty,
    /// A single JSON document.
    Json,
    /// Newline-delimited JSON: one object per line.
    Ndjson,
}

impl Style {
    /// Resolve `Auto` against whether stdout is a terminal.
    fn resolve(self) -> Self {
        match self {
            Self::Auto if io::stdout().is_terminal() => Self::Pretty,
            Self::Auto => Self::Plain,
            other => other,
        }
    }

    fn is_json(self) -> bool {
        matches!(self, Self::Json | Self::Ndjson)
    }
}

pub async fn run(cmd: Cmd, settings: Settings) -> Result<()> {
    let style = match cmd {
        Cmd::Resume(cmd) => return super::resume::run(cmd, settings).await,
        Cmd::Enable => {
            return Err(eyre!(
                "`atuin threads enable` is now part of `atuin setup`: run `atuin setup --only \
                 --threads --daemon`"
            ));
        }
        Cmd::List { ref output, .. }
        | Cmd::Show { ref output, .. }
        | Cmd::Status { ref output, .. }
        | Cmd::Search { ref output, .. }
        | Cmd::Tail { ref output }
        | Cmd::Import { ref output, .. } => output.style.resolve(),
        Cmd::Push { .. } if !settings.threads.enabled => {
            return Err(eyre!(
                "thread capture is off; `atuin setup --only --threads --daemon` turns it on"
            ));
        }
        Cmd::Push { .. } | Cmd::Delete(_) => Style::Plain,
    };

    // `status` reports capture itself.
    if !settings.threads.enabled && !matches!(cmd, Cmd::Status { .. }) {
        userio::log::warn!("threads-capture-off");
    }

    let mut client = AiClient::from_settings(&settings).await?;

    // Right after the daemon starts, and when a store command asks it to, it rebuilds its AI
    // sessions and refuses reads until done, rather than answer from a partial set. Tail only
    // streams what happens from now on.
    if !matches!(cmd, Cmd::Tail { .. }) {
        wait_for_sessions(&mut client).await?;
    }

    let result = match cmd {
        Cmd::List { filters, limit, .. } => {
            let filter = filters.into_session_filter(&settings, None, Vec::new()).await?;
            list(&mut client, &filter, limit, style).await
        }
        Cmd::Show { thread, .. } => show(&mut client, &thread, style).await,
        Cmd::Delete(delete) => delete.run(&mut client).await,
        Cmd::Status { thread, .. } => octavo::status(&settings, &mut client, &thread, style).await,
        Cmd::Search {
            query,
            harness,
            filters,
            role,
            limit,
            ..
        } => {
            let filter = filters.into_session_filter(&settings, harness, role).await?;
            let query = query.iter().map(String::as_str);
            search(&mut client, query, &filter, limit, style).await
        }
        Cmd::Tail { .. } => tail(&mut client, style).await,
        Cmd::Import { harness, .. } => {
            import(&mut client, harness.map(HarnessKind::from), style, &mut io::stdout()).await
        }
        Cmd::Push { harness, session } => push(&mut client, harness.into(), session).await,
        Cmd::Resume(_) | Cmd::Enable => unreachable!("returned above"),
    };

    // A downstream reader that closes the pipe (e.g. `atuin threads list | head`) makes the next
    // write fail with BrokenPipe. That's a clean end of output, not an error, so swallow it rather
    // than print a scary message and exit non-zero.
    match result {
        Err(err) if is_broken_pipe(&err) => Ok(()),
        result => result,
    }
}

/// True when `err`'s cause chain is a broken-pipe I/O error, whether raised directly by a
/// `write!`/`writeln!` or wrapped inside a `serde_json::to_writer` failure.
/// Wait for the daemon to finish rebuilding its AI sessions, reporting progress to the user.
pub(super) async fn wait_for_sessions(client: &mut AiClient) -> Result<()> {
    let mut reported = None;
    client
        .wait_for_sessions(|progress| {
            if reported.is_none() {
                userio::log::info!("threads-rebuilding");
            }
            let (replayed, pending) = progress;
            if reported != Some(progress) && pending > 0 {
                userio::log::info!(
                    "threads-rebuild-progress",
                    replayed = replayed,
                    pending = pending
                );
            }
            reported = Some(progress);
        })
        .await
}

fn is_broken_pipe(err: &eyre::Report) -> bool {
    err.chain().any(|cause| {
        if let Some(io) = cause.downcast_ref::<io::Error>() {
            io.kind() == io::ErrorKind::BrokenPipe
        } else if let Some(json) = cause.downcast_ref::<serde_json::Error>() {
            json.io_error_kind() == Some(io::ErrorKind::BrokenPipe)
        } else {
            false
        }
    })
}

// --- subcommands --------------------------------------------------------------------------------

/// Print the threads `filter` passes, newest first, at most `limit` of them.
async fn list(
    client: &mut AiClient,
    filter: &SessionFilter,
    limit: Option<NonZeroUsize>,
    style: Style,
) -> Result<()> {
    let sessions: Vec<Session> = client
        .list_sessions(filter)
        .await
        .map_err(|e| eyre!("{e}"))?
        .take(limit.map_or(usize::MAX, NonZeroUsize::get))
        .map(|session| {
            let session = session.map_err(|e| eyre!("{}", e.message()))?;
            Session::try_from(session).map_err(|e| eyre!("{e}"))
        })
        .try_collect()
        .await?;

    let stdout = io::stdout();
    let mut out = stdout.lock();

    match style {
        Style::Json => {
            let records: Vec<SessionJson> = sessions.iter().map(session_json).collect();
            serde_json::to_writer(&mut out, &records)?;
            writeln!(out)?;
        }
        Style::Ndjson => {
            for s in &sessions {
                serde_json::to_writer(&mut out, &session_json(s))?;
                writeln!(out)?;
            }
        }
        _ => {
            if sessions.is_empty() {
                writeln!(out, "No threads captured yet.")?;
                return Ok(());
            }
            writeln!(out, "{:<8} {:<12} {:<16} {:>5}  TITLE", "ID", "HARNESS", "UPDATED", "MSGS")?;
            for s in &sessions {
                writeln!(
                    out,
                    "{:<8} {:<12} {:<16} {:>5}  {}",
                    s.atuin_id.short(),
                    harness_name(s.handle.harness),
                    age(s.updated_at),
                    s.message_count,
                    one_line(title_of(s), 80),
                )?;
            }
        }
    }

    Ok(())
}

async fn show(client: &mut AiClient, selector: &str, style: Style) -> Result<()> {
    let handle = resolve(client, selector).await?;

    let (session, messages, _) =
        crate::tools::session::read::read_session(client, handle, None).await?;

    let stdout = io::stdout();
    let mut out = stdout.lock();

    match style {
        Style::Json => {
            let detail = SessionDetailJson {
                session: session_json(&session),
                messages: messages.iter().map(message_json).collect(),
            };
            serde_json::to_writer(&mut out, &detail)?;
            writeln!(out)?;
        }
        Style::Ndjson => {
            serde_json::to_writer(&mut out, &ShowEventJson::Session(&session_json(&session)))?;
            writeln!(out)?;
            for m in &messages {
                serde_json::to_writer(&mut out, &ShowEventJson::Message(&message_json(m)))?;
                writeln!(out)?;
            }
        }
        _ => {
            write_session_header(&mut out, &session)?;
            for m in &messages {
                write_message_text(&mut out, m)?;
            }
        }
    }

    Ok(())
}

async fn search(
    client: &mut AiClient,
    query: impl IntoIterator<Item = &str>,
    filter: &SessionFilter,
    limit: u32,
    style: Style,
) -> Result<()> {
    let query: Vec<&str> = query.into_iter().collect();
    let matches: Vec<SessionMatch> = client
        .search_sessions(
            SearchTerms::All(query.iter().copied().map(str::to_owned).collect()),
            filter,
            limit,
        )
        .await?
        .map(|m| Ok::<_, eyre::Report>(SessionMatch::try_from(m?)?))
        .try_collect()
        .await?;

    let stdout = io::stdout();
    let mut out = stdout.lock();

    match style {
        Style::Json => {
            let records: Vec<SearchMatchJson> = matches.iter().map(SearchMatchJson::from).collect();
            serde_json::to_writer(&mut out, &records)?;
            writeln!(out)?;
        }
        Style::Ndjson => {
            for m in &matches {
                serde_json::to_writer(&mut out, &SearchMatchJson::from(m))?;
                writeln!(out)?;
            }
        }
        _ => {
            if matches.is_empty() {
                writeln!(out, "No threads matched `{}`.", query.join(" "))?;
                return Ok(());
            }
            writeln!(out, "{:<8} {:<12} {:<16}  MATCH", "ID", "HARNESS", "UPDATED")?;
            for m in &matches {
                let title = m.title.to_plain().text;
                let label = if title.trim().is_empty() {
                    m.preview.to_plain().text
                } else {
                    title
                };
                writeln!(
                    out,
                    "{:<8} {:<12} {:<16}  {}",
                    m.session.atuin_id.short(),
                    harness_name(m.session.handle.harness),
                    age(m.session.updated_at),
                    one_line(&label, 80),
                )?;
            }
        }
    }

    Ok(())
}

async fn tail(client: &mut AiClient, style: Style) -> Result<()> {
    let mut stream = client.tail_sessions(None).await?;

    // The daemon streams session-state deltas (Started/Updated) alongside messages. We fold the
    // deltas into a metadata cache used for headers but never print them: the human tail is a
    // message log grouped by session, not an echo of every state change. Each event re-locks
    // stdout and flushes so the terminal shows activity as it arrives.
    // Keyed by the full handle: a native id is only unique within a harness, so two harnesses can
    // share one and must not collapse into the same header.
    let mut sessions: HashMap<HarnessSession, Session> = HashMap::new();
    let mut active: Option<HarnessSession> = None;

    // Color only in the pretty (terminal) view, and never when NO_COLOR is set.
    let color = matches!(style, Style::Pretty) && atuin_common::env::var_os("NO_COLOR").is_none();

    while let Some(event) = stream.next().await {
        let Some(event) = event?.event else {
            continue;
        };
        let stdout = io::stdout();
        let mut out = stdout.lock();

        if style.is_json() {
            let record = match event {
                tail_sessions_event::Event::SessionStarted(s) => {
                    TailEventJson::SessionStarted(session_json(&s.try_into()?))
                }
                tail_sessions_event::Event::SessionUpdated(s) => {
                    TailEventJson::SessionUpdated(session_json(&s.try_into()?))
                }
                tail_sessions_event::Event::Message(m) => {
                    TailEventJson::Message(message_json(&m.try_into()?))
                }
                tail_sessions_event::Event::Lagged(l) => {
                    TailEventJson::Lagged { dropped: l.dropped }
                }
            };
            serde_json::to_writer(&mut out, &record)?;
            writeln!(out)?;
            out.flush()?;
            continue;
        }

        match event {
            tail_sessions_event::Event::SessionStarted(s)
            | tail_sessions_event::Event::SessionUpdated(s) => {
                let s = Session::try_from(s)?;
                sessions.insert(s.handle.clone(), s);
            }
            tail_sessions_event::Event::Message(m) => {
                let m = Message::try_from(m)?;
                // Skip content-less records (meta/summary lines) so the tail stays legible.
                let Some(summary) = message_summary(&m) else {
                    continue;
                };
                let (role_text, role_ansi) = display_role(&m, &summary);
                if let Style::Plain = style {
                    writeln!(
                        out,
                        "{}  {:<12}  {:<11}  {:<9}  {}",
                        clock(m.timestamp),
                        short_id(m.session.session.as_ref()),
                        harness_name(m.session.harness),
                        role_text,
                        summary.render(false),
                    )?;
                } else {
                    if active.as_ref() != Some(&m.session) {
                        if active.is_some() {
                            writeln!(out)?;
                        }
                        writeln!(
                            out,
                            "{}",
                            tail_header(&m.session, sessions.get(&m.session), color)
                        )?;
                        active = Some(m.session.clone());
                    }
                    let time = paint(&clock(m.timestamp), Ansi::Dim, color);
                    let role = paint(&format!("{role_text:<9}"), role_ansi, color);
                    writeln!(out, "  {time}  {role}  {}", summary.render(color))?;
                }
            }
            tail_sessions_event::Event::Lagged(l) => {
                writeln!(out, "! lagged (dropped {} events)", l.dropped)?;
            }
        }

        out.flush()?;
    }

    Ok(())
}

/// Import every agent's sessions on this machine through the daemon, its progress on `out`: one
/// line rewritten when `live` (a terminal), a line per session otherwise.
pub async fn import_all(
    settings: &Settings,
    out: &mut (dyn Write + Send),
    live: bool,
) -> Result<()> {
    let mut client = AiClient::from_settings(settings).await?;
    // A daemon just started rebuilds its sessions first, and refuses an import until done.
    client.wait_for_sessions(|_| {}).await?;
    let style = if live {
        Style::Pretty
    } else {
        Style::Plain
    };
    import(&mut client, None, style, out).await
}

/// A thread as `atuin setup` lists the latest: who, how long ago and what about.
pub struct Recent {
    pub harness: HarnessKind,
    pub age: String,
    pub title: String,
}

/// The latest threads that `atuin setup` lists.
pub enum RecentThreads {
    /// The daemon is rebuilding its threads index.
    Rebuilding,
    /// The latest threads, newest first.
    Found(Vec<Recent>),
}

/// The `n` most recently active threads, leaving out subagents.
///
/// Returns [`RecentThreads::Rebuilding`] at once if the daemon is rebuilding its threads index,
/// because the rebuild can take a while.
pub async fn recent(settings: &Settings, n: usize) -> Result<RecentThreads> {
    let mut client = AiClient::from_settings(settings).await?;
    let filter = SessionFilter {
        roots_only: true,
        ..SessionFilter::default()
    };
    let Some(sessions) = client.list_sessions_unless_rebuilding(&filter).await? else {
        return Ok(RecentThreads::Rebuilding);
    };
    // Newest first, so only as many as are shown.
    sessions
        .take(n)
        .map(|s| {
            let s = Session::try_from(s?)?;
            Ok(Recent {
                harness: s.handle.harness,
                age: age(s.updated_at),
                title: one_line(title_of(&s), 200),
            })
        })
        .try_collect()
        .await
        .map(RecentThreads::Found)
}

async fn import(
    client: &mut AiClient,
    harness: Option<HarnessKind>,
    style: Style,
    out: &mut (dyn Write + Send),
) -> Result<()> {
    if harness == Some(HarnessKind::Amp) {
        return print_import(Box::pin(import_amp(client)), style, out).await;
    }
    let stream = client.import_sessions(harness).await?.map_err(eyre::Report::from);
    print_import(Box::pin(stream), style, out).await
}

/// Import every Amp thread, from Amp's servers (`amp threads export`), as the plugin pushes a
/// turn: what is already stored is skipped. Amp's threads aren't on this machine for the daemon
/// to read, and `amp` is logged in as the user running this, so it runs here.
fn import_amp(client: &mut AiClient) -> impl Stream<Item = Result<ImportSessionsEvent>> + '_ {
    use atuin_common::harnesstools::amp::export;
    use atuin_daemon::grpc::ai::session::pb::{ImportSessionsProgress, ImportSessionsSummary};

    async_stream::try_stream! {
        let threads = export::threads().await?;
        let (mut imported, mut skipped, mut failed) = (0, 0, 0);
        for id in &threads {
            let pushed = async {
                let lines = export::export(id)
                    .await?
                    .iter()
                    .map(serde_json::to_string)
                    .collect::<Result<Vec<_>, _>>()?;
                let handle = HarnessSession {
                    harness: HarnessKind::Amp,
                    session: id.clone().into(),
                };
                client.push_messages(handle, batches(lines), Origin::Import).await
            }
            .await;
            let reply = match pushed {
                Ok(reply) => reply,
                Err(err) => {
                    failed += 1;
                    userio::log::warn!("threads-import-failed", thread = id.as_str(), error = format!("{err:#}"));
                    continue;
                }
            };
            (imported, skipped) = (imported + reply.pushed, skipped + reply.duplicates);
            yield ImportSessionsEvent {
                event: Some(import_sessions_event::Event::Progress(ImportSessionsProgress {
                    harness: HarnessKind::Amp as i32,
                    session_id: id.clone(),
                    imported: reply.pushed,
                    skipped: reply.duplicates,
                })),
            };
        }
        yield ImportSessionsEvent {
            event: Some(import_sessions_event::Event::Summary(ImportSessionsSummary {
                sessions: threads.len() as u64,
                imported,
                skipped,
                failed,
            })),
        };
    }
}

/// Write an import's progress and summary as `style` says.
async fn print_import(
    mut stream: Pin<Box<dyn Stream<Item = Result<ImportSessionsEvent>> + Send + '_>>,
    style: Style,
    out: &mut (dyn Write + Send),
) -> Result<()> {
    // `--style json` is one document, so its per-session progress and final summary are collected
    // and written once at the end; `--style ndjson` and the human styles stream event by event.
    let mut json_sessions: Vec<serde_json::Value> = Vec::new();
    let mut json_summary: Option<serde_json::Value> = None;
    let (mut sessions, mut imported, mut skipped) = (0u64, 0u64, 0u64);

    while let Some(event) = stream.next().await {
        let event = match event {
            Ok(event) => event,
            Err(e) => {
                if sessions > 0 && matches!(style, Style::Pretty) {
                    // Finish the progress line so the error starts on its own.
                    writeln!(out)?;
                }
                return Err(e);
            }
        };
        let Some(event) = event.event else {
            continue;
        };

        if style.is_json() {
            let record = match &event {
                import_sessions_event::Event::Progress(p) => serde_json::json!({
                    "kind": "progress",
                    "harness": harness_name(p.harness()),
                    "session_id": p.session_id,
                    "imported": p.imported,
                    "skipped": p.skipped,
                }),
                import_sessions_event::Event::Summary(s) => serde_json::json!({
                    "kind": "summary",
                    "sessions": s.sessions,
                    "imported": s.imported,
                    "skipped": s.skipped,
                    "failed": s.failed,
                }),
            };
            match &event {
                import_sessions_event::Event::Progress(_) if matches!(style, Style::Json) => {
                    json_sessions.push(record);
                }
                import_sessions_event::Event::Summary(_) if matches!(style, Style::Json) => {
                    json_summary = Some(record);
                }
                _ => {
                    // ndjson: one value per line.
                    serde_json::to_writer(&mut *out, &record)?;
                    writeln!(out)?;
                    out.flush()?;
                }
            }
            continue;
        }

        match &event {
            // On a terminal, one line rewritten in place; otherwise a log line per session.
            import_sessions_event::Event::Progress(p) if matches!(style, Style::Pretty) => {
                sessions += 1;
                imported += p.imported;
                skipped += p.skipped;
                write!(
                    out,
                    "\r\x1b[2Kimporting… {sessions} sessions, {imported} imported, {skipped} \
                     skipped"
                )?;
                // Not a whole line, so stdout would hold it back.
                out.flush()?;
            }
            import_sessions_event::Event::Progress(p) => {
                writeln!(
                    out,
                    "{:<14} {:<12} imported {:>5}  skipped {:>5}",
                    short_id(&p.session_id),
                    harness_name(p.harness()),
                    p.imported,
                    p.skipped,
                )?;
            }
            import_sessions_event::Event::Summary(s) => {
                if matches!(style, Style::Pretty) {
                    write!(out, "\r\x1b[2K")?;
                }
                writeln!(
                    out,
                    "done: {} threads, {} imported, {} skipped, {} failed",
                    s.sessions, s.imported, s.skipped, s.failed,
                )?;
            }
        }
        out.flush()?;
    }

    if matches!(style, Style::Json) {
        let doc = serde_json::json!({ "sessions": json_sessions, "summary": json_summary });
        serde_json::to_writer(&mut *out, &doc)?;
        writeln!(out)?;
    }

    Ok(())
}

// --- selector resolution ------------------------------------------------------------------------

/// Use the daemon's narrow lookup when possible. Older daemons return the full listing.
async fn listing(
    client: &mut AiClient,
    filter: &SessionFilter,
    selector: Option<&str>,
) -> Result<Vec<Session>> {
    let stream = match selector {
        Some(id) => client.session_candidates(id).await?,
        None => client.list_sessions(filter).await?,
    };
    let latest = selector.is_some_and(|id| id.eq_ignore_ascii_case("latest"));
    stream
        .take(if latest {
            1
        } else {
            usize::MAX
        })
        .map(|s| Ok::<_, eyre::Report>(Session::try_from(s?)?))
        .try_collect()
        .await
}

/// The sessions whose harness session id is exactly `selector`, newest first.
///
/// A harness gives each of its sessions an id of its own, so this finds the session a full id
/// names without listing every captured session, which takes seconds once a store holds tens of
/// thousands and the harness integrations resolve an id on every turn.
async fn by_session_id(client: &mut AiClient, selector: &str) -> Result<Vec<Session>> {
    let filter = SessionFilter {
        session_id: Some(selector.to_owned()),
        ..SessionFilter::default()
    };
    client
        .list_sessions(&filter)
        .await?
        .map(|session| Ok::<_, eyre::Report>(Session::try_from(session?)?))
        .try_collect()
        .await
}

/// The session `selector` names when it is a full harness session id: [`None`] when no session
/// has that id, or when several harnesses share it, so that `select_session` words that error.
async fn one_by_session_id(client: &mut AiClient, selector: &str) -> Result<Option<Session>> {
    if selector.eq_ignore_ascii_case("latest") {
        return Ok(None);
    }
    let mut sessions = by_session_id(client, selector).await?;
    Ok(if sessions.len() == 1 {
        sessions.pop()
    } else {
        None
    })
}

/// Turn a `latest`/id selector into a full session handle by matching it against the session list
/// (the harness is only known from the listing, so an id alone cannot address a session).
pub(super) async fn resolve(client: &mut AiClient, selector: &str) -> Result<HarnessSession> {
    if let Some(session) = one_by_session_id(client, selector).await? {
        return Ok(session.handle);
    }
    let sessions = listing(client, &SessionFilter::default(), Some(selector)).await?;
    select_session(sessions, selector).map_err(|e| match e {
        SelectError::NotFound(_) => eyre!("{e}. Run `atuin threads list`."),
        e => eyre!(e),
    })
}

/// Find the session matching `selector`, or [`None`] if no captured session matches.
pub(super) async fn find(client: &mut AiClient, selector: &str) -> Result<Option<Session>> {
    if let Some(session) = one_by_session_id(client, selector).await? {
        return Ok(Some(session));
    }
    let sessions = listing(client, &SessionFilter::default(), Some(selector)).await?;
    let handle = match select_session(&sessions, selector) {
        Ok(handle) => handle,
        Err(SelectError::NoSessions | SelectError::NotFound(_)) => return Ok(None),
        Err(err) => return Err(eyre!(err)),
    };
    Ok(sessions.into_iter().find(|session| session.handle == handle))
}

/// Why a selector matched no single session. Callers word the next step themselves: the CLI
/// points at `atuin threads list`, the MCP tool at its own list tool.
#[derive(Debug, thiserror::Error)]
pub enum SelectError {
    #[error("no threads captured yet")]
    NoSessions,
    #[error("no thread with id `{0}`")]
    NotFound(String),
    #[error("id `{0}` matches more than one thread; use a longer or full id")]
    Ambiguous(String),
    /// Several agents' sessions have the id (a session continued in another agent can keep it).
    #[error("id `{id}` names a thread in more than one agent; use its id:{choices}")]
    Shared {
        id: String,
        choices: String,
    },
}

/// Pure selector logic, split out from the RPC so it can be tested directly.
pub fn select_session(
    sessions: impl AsRef<[Session]>,
    selector: &str,
) -> std::result::Result<HarnessSession, SelectError> {
    select_candidates(sessions.as_ref().iter(), selector)
}

fn select_candidates<'a>(
    mut sessions: impl Iterator<Item = &'a Session>,
    selector: &str,
) -> std::result::Result<HarnessSession, SelectError> {
    if selector.is_empty() {
        return Err(SelectError::NotFound(String::new()));
    }
    if selector.eq_ignore_ascii_case("latest") {
        // The daemon lists newest-first, so the first entry is the most recent.
        return sessions.next().map(|s| s.handle.clone()).ok_or(SelectError::NoSessions);
    }

    // Accept a unique prefix of either id, or the end of the atuin id, as well as a full one.
    // An id given whole names its session, whatever longer ids it is a prefix of.
    let atuin_id = selector.parse::<AtuinSessionId>().ok();
    let prefix = AtuinSessionId::prefix_range(selector).map(|(low, high)| low..=high);
    let suffix = AtuinSessionId::is_suffix(selector).then(|| selector.to_ascii_lowercase());
    let (exact, prefixed): (Vec<&Session>, Vec<&Session>) = sessions
        .filter(|s| {
            s.handle.session.as_ref().starts_with(selector)
                || atuin_id == Some(s.atuin_id)
                || prefix.as_ref().is_some_and(|range| range.contains(&s.atuin_id))
                || suffix.as_ref().is_some_and(|end| s.atuin_id.to_string().ends_with(end))
        })
        .partition(|s| s.handle.session.as_ref() == selector || atuin_id == Some(s.atuin_id));
    match (exact.as_slice(), prefixed.as_slice()) {
        ([one], _) | ([], [one]) => Ok(one.handle.clone()),
        ([], []) => Err(SelectError::NotFound(selector.to_owned())),
        ([], _) => Err(SelectError::Ambiguous(selector.to_owned())),
        (several, _) => Err(SelectError::Shared {
            id: selector.to_owned(),
            choices: several
                .iter()
                .map(|s| {
                    format!("\n  {:<12} {}", harness_name(s.handle.harness), s.atuin_id.short())
                })
                .collect(),
        }),
    }
}

// --- human rendering ----------------------------------------------------------------------------

fn write_session_header(out: &mut dyn Write, s: &Session) -> io::Result<()> {
    writeln!(out, "id          {}", s.atuin_id)?;
    writeln!(out, "harness id  {}", sanitize(s.handle.session.as_ref()))?;
    writeln!(out, "harness     {}", harness_name(s.handle.harness))?;
    if let Some(title) = &s.title {
        writeln!(out, "title       {}", sanitize(title))?;
    }
    if let Some(cwd) = &s.cwd {
        writeln!(out, "cwd         {}", sanitize(&cwd.to_string_lossy()))?;
    }
    if let Some(branch) = &s.git_branch {
        writeln!(out, "branch      {}", sanitize(branch))?;
    }
    if let Some(model) = &s.model {
        writeln!(out, "model       {}", sanitize(model))?;
    }
    // Links by id, for the stored sessions they name.
    if let Some(parent) = s.parent_atuin_id {
        writeln!(out, "parent      {parent}")?;
    }
    if let Some(root) = s.root_atuin_id {
        writeln!(out, "root        {root}")?;
    }
    if !s.child_atuin_ids.is_empty() {
        let children: Vec<String> = s.child_atuin_ids.iter().map(ToString::to_string).collect();
        writeln!(out, "children    {}", children.join(", "))?;
    }
    writeln!(out, "started     {}", age(s.started_at))?;
    writeln!(out, "updated     {}", age(s.updated_at))?;
    writeln!(out, "messages    {}", s.message_count)?;
    writeln!(
        out,
        "tokens      in {} / out {} / cache {}+{}",
        s.usage.input.unwrap_or_default(),
        s.usage.output.unwrap_or_default(),
        s.usage.cache_read.unwrap_or_default(),
        s.usage.cache_write.unwrap_or_default()
    )?;
    writeln!(out)
}

/// `m` as `show` prints it: nothing for a row with nothing to read (an attachment, session
/// context, usage alone), which JSON output still holds.
fn write_message_text(out: &mut dyn Write, m: &Message) -> io::Result<()> {
    if message_summary(m).is_none() {
        return Ok(());
    }
    let id = m.id.0.simple().to_string();
    writeln!(out, "── {} · {} · {} ──", message_role(m), age(m.timestamp), &id[24..])?;
    for block in &m.content {
        match block {
            Content::Text(t) => writeln!(out, "{}", sanitize(t))?,
            // Capture never stores reasoning text or raw blocks. A block of a kind that this build
            // doesn't know has nothing to show.
            Content::Reasoning(_) | Content::Other(_) | Content::Unknown(_) => {}
            Content::ReasoningSummary { tokens } => {
                let tokens = tokens.or(m.usage.and_then(|u| u.reasoning));
                writeln!(out, "[thinking] {}", reasoning_label(tokens))?;
            }
            Content::Summary(t) => writeln!(out, "[summary] {}", sanitize(t))?,
            Content::Error(t) => writeln!(out, "[error] {}", sanitize(t))?,
            // A null input or an absent or empty output means capture did not keep it; print the
            // tag alone.
            Content::ToolUse(tu) => {
                write!(out, "[tool-call {}]", sanitize(&tu.name))?;
                if !tu.input.is_null() {
                    write!(out, " {}", sanitize(&input_text(&tu.input)))?;
                }
                writeln!(out)?;
            }
            Content::ToolResult(tr) => {
                let tag = if tr.error {
                    "tool-error"
                } else {
                    "tool-result"
                };
                write!(out, "[{tag}]")?;
                if let Some(output) = tr.output_text().filter(|output| !output.is_empty()) {
                    write!(out, " {}", sanitize(&output))?;
                }
                writeln!(out)?;
            }
            Content::Patch(patch) => {
                writeln!(out, "[patch] {}", sanitize(&patch.summary()))?;
                for file in patch.files.iter().filter(|file| !file.hunks.is_empty()) {
                    write!(out, "{}", sanitize(&file.unified()))?;
                }
            }
        }
    }
    writeln!(out)
}

/// A call's input as text: a string (a Codex call's arguments, a freeform tool's input) as it
/// is, any other JSON as encoded.
fn input_text(input: &serde_json::Value) -> Cow<'_, str> {
    input.as_str().map_or_else(|| Cow::Owned(input.to_string()), Cow::Borrowed)
}

fn short_id(session_id: &str) -> &str {
    session_id.get(..12).unwrap_or(session_id)
}

fn title_of(s: &Session) -> &str {
    s.title.as_deref().or(s.preview.as_deref()).unwrap_or("")
}

const SUMMARY_WIDTH: usize = 80;

/// The renderable essence of a message line, kept color-free so `message_summary` stays pure and
/// testable; color is applied only in [`Summary::render`].
enum Summary {
    /// Prose: assistant/user/system text.
    Text(String),
    /// Assistant reasoning / thinking.
    Thinking(String),
    /// A tool invocation, by name.
    ToolCall(String),
    /// A failed or aborted model call.
    Error(String),
    /// A tool result and whether it errored.
    ToolResult {
        is_error: bool,
        body: String,
    },
    /// The files a tool call changed.
    Patch(String),
}

impl Summary {
    /// The display string, with ANSI color when `color` is set.
    fn render(&self, color: bool) -> String {
        match self {
            Self::Text(t) => t.clone(),
            Self::Thinking(t) => format!("{} {t}", paint("»", Ansi::Dim, color)),
            Self::ToolCall(name) => format!("{} {name}", paint("⚙", Ansi::Blue, color)),
            Self::Error(body) => format!("{} {body}", paint("✗", Ansi::Red, color)),
            Self::Patch(files) => format!("{} {files}", paint("±", Ansi::Yellow, color)),
            Self::ToolResult { is_error, body } => {
                let mark = if *is_error {
                    paint("✗", Ansi::Red, color)
                } else {
                    paint("✓", Ansi::Green, color)
                };
                if body.is_empty() {
                    mark
                } else {
                    format!("{mark} {body}")
                }
            }
        }
    }
}

/// A one-line summary of a message for the `tail` log, or `None` when the message carries nothing
/// worth a line (meta/summary records with no renderable content) so the caller can skip it.
fn message_summary(m: &Message) -> Option<Summary> {
    for block in &m.content {
        match block {
            Content::Text(t) | Content::Summary(t) => {
                let line = one_line(t, SUMMARY_WIDTH);
                if !line.is_empty() {
                    return Some(Summary::Text(line));
                }
            }
            // Capture never stores reasoning text or raw blocks. A block of a kind that this build
            // doesn't know has nothing to show.
            Content::Reasoning(_) | Content::Other(_) | Content::Unknown(_) => {}
            Content::ReasoningSummary { tokens } => {
                let tokens = tokens.or(m.usage.and_then(|u| u.reasoning));
                return Some(Summary::Thinking(reasoning_label(tokens)));
            }
            Content::Error(t) => {
                return Some(Summary::Error(one_line(t, SUMMARY_WIDTH)));
            }
            Content::ToolUse(tu) => {
                // Fold like the sibling arms: the tool name is captured content and must not carry
                // control chars into the `tail` view.
                return Some(Summary::ToolCall(one_line(&tu.name, SUMMARY_WIDTH)));
            }
            Content::ToolResult(tr) => {
                return Some(Summary::ToolResult {
                    is_error: tr.error,
                    body: tr
                        .output_text()
                        .map(|output| one_line(&output, SUMMARY_WIDTH))
                        .unwrap_or_default(),
                });
            }
            Content::Patch(patch) => {
                return Some(Summary::Patch(one_line(&patch.summary(), SUMMARY_WIDTH)));
            }
        }
    }
    None
}

/// The role label to display: the harness's own string when the enum cannot name it (e.g. codex
/// `developer`), otherwise the standard role name.
pub fn message_role(m: &Message) -> String {
    // The harness's own role is free-form captured text, so strip any control chars before it
    // reaches the `tail` view; the fixed names (role_name) need no such care.
    match &m.role {
        Role::Other(label) if !label.is_empty() => sanitize(label).into_owned(),
        role => role_name(role).to_owned(),
    }
}

/// The role text and its color for a rendered `tail` line. A tool result is labelled `tool`
/// whatever the envelope role, since some harnesses model tool output as a user turn.
fn display_role(m: &Message, summary: &Summary) -> (String, Ansi) {
    if matches!(summary, Summary::ToolResult { .. }) {
        ("tool".to_owned(), role_color(&Role::Tool))
    } else {
        (message_role(m), role_color(&m.role))
    }
}

/// The session-group header line printed the first time a session appears in the pretty `tail`
/// view and whenever the active session changes. Names the session by its id once its metadata
/// has arrived.
fn tail_header(handle: &HarnessSession, session: Option<&Session>, color: bool) -> String {
    let bullet = paint("●", harness_color(handle.harness), color);
    let id = session
        .map_or_else(|| short_id(handle.session.as_ref()).to_owned(), |s| s.atuin_id.short());
    let id = paint(&id, Ansi::Bold, color);
    let harness_label = paint(harness_name(handle.harness), Ansi::Dim, color);
    let title = session.map(title_of).map(|t| one_line(t, SUMMARY_WIDTH)).unwrap_or_default();
    if title.is_empty() {
        format!("{bullet} {id} · {harness_label}")
    } else {
        format!("{bullet} {id} · {harness_label} · {title}")
    }
}

/// Local wall-clock `HH:MM:SS`, for live `tail` lines.
fn clock(ts: Timestamp) -> String {
    TimeZone::system().to_datetime(ts).strftime("%H:%M:%S").to_string()
}

// --- color --------------------------------------------------------------------------------------

/// A minimal ANSI palette. `tail` uses raw codes rather than a dependency, applies them only in the
/// pretty (terminal) view, and suppresses them when `NO_COLOR` is set.
#[derive(Clone, Copy)]
enum Ansi {
    Dim,
    Bold,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
}

impl Ansi {
    fn code(self) -> &'static str {
        match self {
            Self::Dim => "2",
            Self::Bold => "1",
            Self::Red => "31",
            Self::Green => "32",
            Self::Yellow => "33",
            Self::Blue => "34",
            Self::Magenta => "35",
            Self::Cyan => "36",
            Self::White => "37",
        }
    }
}

/// Wrap `text` in an ANSI style when `color` is set, otherwise return it unchanged.
fn paint(text: &str, style: Ansi, color: bool) -> String {
    if color {
        format!("\x1b[{}m{text}\x1b[0m", style.code())
    } else {
        text.to_owned()
    }
}

fn role_color(role: &Role) -> Ansi {
    match role {
        Role::Assistant => Ansi::Cyan,
        Role::User => Ansi::Yellow,
        Role::System => Ansi::Magenta,
        Role::Tool => Ansi::Blue,
        Role::Other(_) => Ansi::Dim,
    }
}

const PUSH_FORMAT: &str = r#"Each line is a message, for example:

  {"v":1,"id":"m2","parent":"m1","role":"assistant","time":"2026-10-16T10:00:04Z",
   "content":[{"type":"text","text":"Running the tests."},
              {"type":"tool_use","id":"t1","name":"Bash","input":{"cmd":"cargo test"}}]}

`v` (always 1, the version of this shape) and `role` are required; `role` is
user, assistant, system, tool, or the agent's own.
  id, parent       the message's id and the id of the one it follows. A message
                   without an id is keyed on its content, so give it a `time`
                   that stays the same each time it is pushed
  time             RFC 3339
  cwd, branch, model
  provider         who served the model
  turn             the model call it came from; its usage counts once
  usage            {"input","output","cache_read","cache_write","reasoning"}
                   token counts; `input` leaves out the cached tokens
  stop             end_turn, max_tokens, tool_use, stop_sequence, refusal,
                   aborted, error, or the agent's own
  title            {"text":"..."|null,"source":"named|generated|summary|agent"}
  parent_session   the thread this one was spawned or forked from, with
  parent_kind      subagent, fork or continuation

Content blocks, by `type`:
  text, reasoning, summary, error   {"text":"..."}; a reasoning block may
                                    have only {"tokens":N}
  tool_use       {"id","name","input"}
  tool_result    {"id","output","error":bool}
  patch          {"id","files":[{"path","change":"add|update|delete",
                  "moved_to","diff":"@@ -1,2 +1,3 @@\n..."}]}
A block of any other type is kept as it is."#;

/// About how many bytes of lines one message of a push carries: a line longer than this (a large
/// tool result) is a message of its own.
const PUSH_BATCH: usize = 1 << 20;

/// `lines` in batches of about [`PUSH_BATCH`] bytes, each a message of a push.
fn batches(lines: Vec<String>) -> Vec<Vec<String>> {
    let mut batches: Vec<Vec<String>> = vec![Vec::new()];
    let mut size = 0;
    for line in lines {
        if size > 0 && size + line.len() > PUSH_BATCH {
            batches.push(Vec::new());
            size = 0;
        }
        size += line.len();
        batches.last_mut().expect("a batch").push(line);
    }
    batches
}

/// Push stdin's lines for `session` of `harness`, every line checked first.
async fn push(client: &mut AiClient, harness: HarnessKind, session: String) -> Result<()> {
    let mut lines = Vec::new();
    for (n, line) in io::stdin().lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        serde_json::from_str::<PushedMessage>(&line).map_err(|e| eyre!("line {}: {e}", n + 1))?;
        lines.push(line);
    }
    let handle = HarnessSession {
        harness,
        session: session.into(),
    };
    let reply = client.push_messages(handle, batches(lines), Origin::Live).await?;
    let (pushed, duplicates) = (reply.pushed, reply.duplicates);
    println!("pushed {pushed}, already had {duplicates}");
    Ok(())
}

fn harness_color(harness: HarnessKind) -> Ansi {
    match harness {
        HarnessKind::ClaudeCode => Ansi::Magenta,
        HarnessKind::Codex => Ansi::Green,
        HarnessKind::Copilot | HarnessKind::Grok => Ansi::Blue,
        HarnessKind::Kiro => Ansi::White,
        HarnessKind::Hermes => Ansi::Yellow,
        HarnessKind::Vibe => Ansi::Red,
        HarnessKind::Antigravity => Ansi::Blue,
        HarnessKind::Kimi => Ansi::Cyan,
        HarnessKind::Opencode => Ansi::Cyan,
        HarnessKind::Pi => Ansi::Yellow,
        HarnessKind::Omp => Ansi::Red,
        HarnessKind::Amp => Ansi::Green,
        HarnessKind::Unknown => Ansi::Dim,
    }
}

/// Collapse all whitespace (including embedded newlines) to single spaces and truncate to `max`
/// characters with an ellipsis. Session titles/previews are captured from multi-line prompts, so the
/// human table and `tail` views must flatten them or a single entry spills across many rows.
#[must_use]
pub fn one_line(text: &str, max: usize) -> String {
    // Whitespace-fold, then drop any control chars left over (ESC, BEL, C1): captured session
    // content is untrusted and must not emit terminal escape sequences into the compact views.
    let collapsed: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if collapsed.chars().count() > max {
        format!("{}…", collapsed.chars().take(max).collect::<String>())
    } else {
        collapsed
    }
}

/// Replace terminal control characters in captured session content with spaces, so a recorded
/// session can never emit escape sequences (colour, cursor moves, a window-title change) when it is
/// printed to a TTY. `\n`/`\t` are kept so multi-line bodies still lay out; the compact
/// `list`/`search`/`tail` views fold whitespace through [`one_line`] instead.
fn sanitize(text: &str) -> Cow<'_, str> {
    let is_escape = |c: char| c.is_control() && c != '\n' && c != '\t';
    if text.contains(is_escape) {
        Cow::Owned(
            text.chars()
                .map(|c| {
                    if is_escape(c) {
                        ' '
                    } else {
                        c
                    }
                })
                .collect(),
        )
    } else {
        Cow::Borrowed(text)
    }
}

/// A humanized age, such as `2 hours ago`.
fn age(ts: Timestamp) -> String {
    Timestamp::now().saturating_duration_since(ts).display().ago().to_string()
}

/// `ts` in RFC 3339, in UTC: `2024-01-22T14:35:07+00:00`.
fn rfc3339(ts: Timestamp) -> String {
    ts.display_with_offset(Offset::UTC).to_string()
}

/// The kebab display label for a harness. Kept exhaustive over every `HarnessKind` (including ones
/// no capture path yet produces) so a stored value always renders. Shared with the MCP
/// session-search renderer.
pub fn harness_name(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::ClaudeCode => "claude-code",
        HarnessKind::Codex => "codex",
        HarnessKind::Copilot => "copilot",
        HarnessKind::Grok => "grok",
        HarnessKind::Kiro => "kiro",
        HarnessKind::Hermes => "hermes",
        HarnessKind::Vibe => "vibe",
        HarnessKind::Antigravity => "antigravity",
        HarnessKind::Kimi => "kimi",
        HarnessKind::Opencode => "opencode",
        HarnessKind::Pi => "pi",
        HarnessKind::Omp => "omp",
        HarnessKind::Amp => "amp",
        HarnessKind::Unknown => "unknown",
    }
}

fn role_name(role: &Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::System => "system",
        Role::Tool => "tool",
        Role::Other(_) => "unknown",
    }
}

fn stop_reason_name(stop_reason: Option<&StopReason>) -> &'static str {
    match stop_reason {
        Some(StopReason::EndTurn) => "end_turn",
        Some(StopReason::ToolUse) => "tool_use",
        Some(StopReason::MaxTokens) => "max_tokens",
        Some(StopReason::Aborted) => "aborted",
        Some(StopReason::Error) => "error",
        Some(StopReason::StopSequence) => "stop_sequence",
        Some(StopReason::Refusal) => "refusal",
        Some(StopReason::Other(_)) | None => "unknown",
    }
}

// --- JSON view structs --------------------------------------------------------------------------
//
// The domain types' serde shape is the record store's, so JSON output goes through these owned
// views with a stable, documented shape.

#[derive(Serialize)]
struct HandleJson {
    harness: String,
    session_id: String,
}

#[derive(Serialize)]
struct SessionJson {
    harness: String,
    session_id: String,
    atuin_id: String,
    /// The recording host's id, as 32 hex digits.
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<HandleJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_kind: Option<&'static str>,
    /// The atuin ids of the parent, root and children, for those stored.
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_atuin_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    root_atuin_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    children_atuin_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    git_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    started_at: String,
    updated_at: String,
    message_count: u64,
    tokens: Usage,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_reply: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ContentJson {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    Summary {
        text: String,
    },
    Error {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        input: String,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
    Patch {
        tool_use_id: String,
        files: Vec<FilePatchJson>,
    },
}

#[derive(Serialize)]
struct FilePatchJson {
    path: String,
    change: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    moved_to: Option<String>,
    additions: usize,
    deletions: usize,
    /// The file's hunks as a unified diff; empty when capture kept the file but not its lines.
    diff: String,
}

#[derive(Serialize)]
struct MessageJson {
    id: String,
    role: String,
    timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    git_branch: Option<String>,
    content: Vec<ContentJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<Usage>,
    stop_reason: String,
}

#[derive(Serialize)]
struct SessionDetailJson {
    session: SessionJson,
    messages: Vec<MessageJson>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ShowEventJson<'a> {
    Session(&'a SessionJson),
    Message(&'a MessageJson),
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum TailEventJson {
    SessionStarted(SessionJson),
    SessionUpdated(SessionJson),
    Message(MessageJson),
    Lagged {
        dropped: u64,
    },
}

#[derive(Serialize)]
struct HighlightJson {
    text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    matches: Vec<[usize; 2]>,
}

#[derive(Serialize)]
struct SearchMatchJson {
    session: SessionJson,
    score: f64,
    title: HighlightJson,
    preview: HighlightJson,
    /// Position of the best-matching message in the session holding it (`session`, else
    /// `matched`), as numbered by `show`.
    message_index: u64,
    /// The session holding the best-matching message, when it is not `session`.
    #[serde(skip_serializing_if = "Option::is_none")]
    matched: Option<MatchedJson>,
}

#[derive(Serialize)]
struct MatchedJson {
    session: HandleJson,
    title: HighlightJson,
}

impl From<&HighlightedString> for HighlightJson {
    fn from(highlighted: &HighlightedString) -> Self {
        let plain = highlighted.to_plain();
        Self {
            text: plain.text.into_owned(),
            matches: plain.ranges.iter().map(|r| [r.start, r.end]).collect(),
        }
    }
}

impl From<&SessionMatch> for SearchMatchJson {
    fn from(m: &SessionMatch) -> Self {
        Self {
            session: session_json(&m.session),
            score: m.score,
            title: HighlightJson::from(&m.title),
            preview: HighlightJson::from(&m.preview),
            message_index: m.message_index,
            matched: m.matched.as_ref().map(|matched| MatchedJson {
                session: handle_json(&matched.handle),
                title: HighlightJson::from(&matched.title),
            }),
        }
    }
}

fn handle_json(handle: &HarnessSession) -> HandleJson {
    HandleJson {
        harness: harness_name(handle.harness).to_owned(),
        session_id: handle.session.to_string(),
    }
}

fn session_json(s: &Session) -> SessionJson {
    SessionJson {
        harness: harness_name(s.handle.harness).to_owned(),
        session_id: s.handle.session.to_string(),
        atuin_id: s.atuin_id.to_string(),
        host: s.host.map(|h| h.0.as_simple().to_string()),
        parent: s.parent.as_ref().map(handle_json),
        parent_kind: s.parent_kind.map(|kind| match kind {
            ParentKind::Subagent => "subagent",
            ParentKind::Fork => "fork",
            ParentKind::Continuation => "continuation",
        }),
        parent_atuin_id: s.parent_atuin_id.map(|id| id.to_string()),
        root_atuin_id: s.root_atuin_id.map(|id| id.to_string()),
        children_atuin_ids: s.child_atuin_ids.iter().map(ToString::to_string).collect(),
        cwd: s.cwd.as_ref().map(|cwd| cwd.to_string_lossy().into_owned()),
        git_branch: s.git_branch.clone(),
        model: s.model.clone(),
        started_at: rfc3339(s.started_at),
        updated_at: rfc3339(s.updated_at),
        message_count: s.message_count,
        tokens: s.usage,
        title: s.title.clone(),
        preview: s.preview.clone(),
        last_reply: s.last_reply.clone(),
    }
}

/// `reasoning` is the message's reasoning token count, for a summary block that lacks its own.
/// `None` for what capture never stores (reasoning text, raw blocks). Also `None` for a block of
/// a kind that this build doesn't know.
fn content_json(block: &Content, reasoning: Option<u64>) -> Option<ContentJson> {
    Some(match block {
        Content::Text(t) => ContentJson::Text { text: t.clone() },
        Content::Reasoning(_) | Content::Other(_) | Content::Unknown(_) => return None,
        Content::ReasoningSummary { tokens } => ContentJson::Thinking {
            text: reasoning_label(tokens.or(reasoning)),
        },
        Content::Summary(t) => ContentJson::Summary { text: t.clone() },
        Content::Error(t) => ContentJson::Error { text: t.clone() },
        Content::ToolUse(tu) => ContentJson::ToolCall {
            id: tu.id.to_string(),
            name: tu.name.clone(),
            input: if tu.input.is_null() {
                String::new()
            } else {
                input_text(&tu.input).into_owned()
            },
        },
        Content::ToolResult(tr) => ContentJson::ToolResult {
            tool_use_id: tr.call.to_string(),
            content: tr.output_text().unwrap_or_default().into_owned(),
            is_error: tr.error,
        },
        Content::Patch(patch) => ContentJson::Patch {
            tool_use_id: patch.call.to_string(),
            files: patch
                .files
                .iter()
                .map(|file| FilePatchJson {
                    path: file.path.clone(),
                    change: file.change.as_str(),
                    moved_to: file.moved_to.clone(),
                    additions: file.additions(),
                    deletions: file.deletions(),
                    diff: file.hunks_text(),
                })
                .collect(),
        },
    })
}

fn message_json(m: &Message) -> MessageJson {
    let reasoning = m.usage.and_then(|u| u.reasoning);
    MessageJson {
        id: m.id.0.to_string(),
        role: message_role(m),
        timestamp: rfc3339(m.timestamp),
        model: m.model.clone(),
        cwd: m.cwd.as_ref().map(|cwd| cwd.to_string_lossy().into_owned()),
        git_branch: m.git_branch.clone(),
        content: m.content.iter().filter_map(|block| content_json(block, reasoning)).collect(),
        tokens: m.usage,
        stop_reason: match &m.stop_reason {
            Some(StopReason::Other(label)) => label.clone(),
            reason => stop_reason_name(reason.as_ref()).to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use atuin_client::ai_session::{AtuinSessionId, NativeSessionId, SourceId};
    use atuin_common::harnesstools::session::{ToolCallId, ToolResult, ToolUse};
    use atuin_common::string::highlighted::TextHighlighter;
    use atuin_domain::record::{HostId, RecordId};
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::*;

    /// A push's batches stay about [`PUSH_BATCH`] bytes, a line longer than that one of its own.
    #[rstest]
    fn lines_are_batched_by_size() {
        let line = |n: usize| "x".repeat(n);
        let sizes = |lines: Vec<String>| -> Vec<Vec<usize>> {
            batches(lines).into_iter().map(|b| b.iter().map(String::len).collect()).collect()
        };
        let half = PUSH_BATCH / 2;
        assert_eq!(sizes(vec![line(half), line(half), line(1)]), [vec![half, half], vec![1]]);
        assert_eq!(sizes(vec![line(1), line(PUSH_BATCH * 3), line(1)]), [
            vec![1],
            vec![PUSH_BATCH * 3],
            vec![1]
        ]);
    }

    fn handle(harness: HarnessKind, id: &str) -> HarnessSession {
        HarnessSession {
            harness,
            session: NativeSessionId::from(id.to_owned()),
        }
    }

    fn session(harness: HarnessKind, id: &str) -> Session {
        Session::builder()
            .handle(handle(harness, id))
            .atuin_id(AtuinSessionId::from(uuid::Uuid::from_u128(xxhash_rust::xxh3::xxh3_128(
                format!("{harness:?}:{id}").as_bytes(),
            ))))
            .started_at(Timestamp::UNIX_EPOCH)
            .updated_at(Timestamp::UNIX_EPOCH)
            .usage(Usage::default())
            .build()
    }

    /// The name a listing shows for a harness is the name the command line takes for it.
    #[rstest]
    #[case(HarnessKind::ClaudeCode)]
    #[case(HarnessKind::Codex)]
    #[case(HarnessKind::Copilot)]
    #[case(HarnessKind::Grok)]
    #[case(HarnessKind::Kiro)]
    #[case(HarnessKind::Opencode)]
    #[case(HarnessKind::Pi)]
    #[case(HarnessKind::Omp)]
    fn a_harness_is_named_as_listed(#[case] kind: HarnessKind) {
        use clap::ValueEnum;
        let parsed = HarnessArg::from_str(harness_name(kind), false).unwrap();
        assert_eq!(HarnessKind::from(parsed), kind);
    }

    #[rstest]
    fn batch_deletion_resolves_the_same_ids_as_show_once_each() {
        let sessions = vec![
            session(HarnessKind::ClaudeCode, "newest"),
            session(HarnessKind::Pi, "native"),
            session(HarnessKind::Codex, "native-longer"),
            session(HarnessKind::Pi, "other"),
        ];
        let id = sessions[3].atuin_id.to_string();
        let ids = vec![
            uuid::Uuid::parse_str(&id).unwrap().to_string(),
            sessions[2].atuin_id.short().to_uppercase(),
            "native".into(),
            "latest".into(),
            id[..20].to_owned(),
            "other".to_owned(),
        ];
        let picked = delete::selection(&sessions, &ids, None).unwrap();
        assert_eq!(picked.len(), sessions.len());
        for (a, b) in picked.into_iter().zip(&sessions) {
            assert_eq!(a.handle, b.handle);
        }
        for id in ["", "nativ", "NATIVE", "missing"] {
            assert!(delete::selection(&sessions, &["latest".into(), id.into()], None).is_err());
        }
    }

    #[rstest]
    fn deletion_cannot_shadow_a_displayed_id_with_a_native_id() {
        let first = session(HarnessKind::Codex, "one");
        let shown = first.atuin_id.short();
        let full = first.atuin_id.to_string();
        let sessions = [first, session(HarnessKind::Pi, &shown)];
        assert!(delete::selection(&sessions, std::slice::from_ref(&shown), None).is_err());
        assert!(delete::selection(&sessions, &["one".into(), shown], None).is_err());
        assert_eq!(
            delete::selection(&sessions, &[full], None).unwrap()[0].handle,
            sessions[0].handle
        );
    }

    #[rstest]
    fn a_batch_cannot_guess_the_harness_of_a_shared_id() {
        let sessions = vec![session(HarnessKind::Codex, "same"), session(HarnessKind::Pi, "same")];
        assert!(delete::selection(&sessions, &["latest".into(), "same".into()], None).is_err());
    }

    #[rstest]
    fn a_deletion_cutoff_excludes_the_instant_it_names() {
        let mut sessions = vec![session(HarnessKind::Pi, "at"), session(HarnessKind::Pi, "before")];
        sessions[0].updated_at = Timestamp::from_second(1).unwrap();
        let picked = delete::selection(&sessions, &[], Some(sessions[0].updated_at)).unwrap();
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].handle, sessions[1].handle);
    }

    #[rstest]
    fn latest_picks_the_first_listed() {
        let sessions = vec![session(HarnessKind::Codex, "newest"), session(HarnessKind::Pi, "old")];
        assert_eq!(
            select_session(sessions, "latest").unwrap(),
            handle(HarnessKind::Codex, "newest")
        );
    }

    #[rstest]
    fn latest_on_empty_is_an_error() {
        assert!(select_session(Vec::new(), "latest").is_err());
    }

    #[rstest]
    fn id_prefix_resolves_a_session() {
        // `list` prints ids truncated, so a copied prefix must resolve.
        let sessions = vec![
            session(HarnessKind::Codex, "abcdef0123456789"),
            session(HarnessKind::ClaudeCode, "fedcba9876543210"),
        ];
        let selected = select_session(sessions, "abcdef012345").unwrap();
        assert_eq!(selected, handle(HarnessKind::Codex, "abcdef0123456789"));
    }

    #[rstest]
    #[case::whole(32)]
    #[case::past_the_timestamp(16)]
    fn the_atuin_id_resolves_a_session(#[case] len: usize) {
        let sessions =
            vec![session(HarnessKind::Codex, "aaa"), session(HarnessKind::ClaudeCode, "bbb")];
        let id = sessions[1].atuin_id.to_string();
        let selected = select_session(sessions, &id[..len]).unwrap();
        assert_eq!(selected, handle(HarnessKind::ClaudeCode, "bbb"));
    }

    #[rstest]
    fn ambiguous_prefix_is_an_error() {
        let sessions =
            vec![session(HarnessKind::Codex, "abc111"), session(HarnessKind::ClaudeCode, "abc222")];
        assert!(select_session(sessions, "abc").is_err());
    }

    #[rstest]
    fn unknown_id_is_an_error() {
        let sessions = vec![session(HarnessKind::Codex, "aaa")];
        assert!(select_session(sessions, "zzz").is_err());
    }

    /// Flags parse around the query's words, and a query starting with `-` follows `--`.
    #[rstest]
    #[case::before_a_flag(&["search", "flaky", "test", "--limit", "3"], &["flaky", "test"])]
    #[case::after_a_flag(&["search", "--limit", "3", "flaky"], &["flaky"])]
    #[case::hyphen_after_dashes(&["search", "--limit", "3", "--", "-v"], &["-v"])]
    fn a_search_query_parses_around_flags(#[case] args: &[&str], #[case] expected: &[&str]) {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            cmd: Cmd,
        }

        let cli = <Cli as clap::Parser>::try_parse_from(
            std::iter::once("threads").chain(args.iter().copied()),
        )
        .unwrap();
        let Cmd::Search { query, .. } = cli.cmd else {
            panic!("not a search");
        };
        assert_eq!(query, expected);
    }

    /// Claude Code goes by `claude-code`, the name the listings show, and by `claude`, on the
    /// command line and in an MCP tool call alike; only the former is advertised.
    #[rstest]
    #[case::listed("claude-code")]
    #[case::synonym("claude")]
    fn claude_code_goes_by_both_names(#[case] name: &str) {
        use clap::ValueEnum;

        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            cmd: Cmd,
        }

        let cli = <Cli as clap::Parser>::try_parse_from(["threads", "import", "--harness", name])
            .unwrap();
        assert!(matches!(cli.cmd, Cmd::Import {
            harness: Some(HarnessArg::ClaudeCode),
            ..
        }));
        let cli =
            <Cli as clap::Parser>::try_parse_from(["threads", "search", "--harness", name, "q"])
                .unwrap();
        assert!(matches!(cli.cmd, Cmd::Search {
            harness: Some(HarnessArg::ClaudeCode),
            ..
        }));
        let from_tool: HarnessArg = serde_json::from_value(json!(name)).unwrap();
        assert_eq!(from_tool, HarnessArg::ClaudeCode);

        let shown = HarnessArg::ClaudeCode.to_possible_value().unwrap();
        assert_eq!(shown.get_name(), harness_name(HarnessKind::ClaudeCode));
        assert!(shown.matches(name, false));
    }

    #[rstest]
    fn an_exact_id_wins_over_the_ids_it_prefixes() {
        let sessions = vec![
            session(HarnessKind::Codex, "abc"),
            session(HarnessKind::ClaudeCode, "abcdef"),
            session(HarnessKind::Pi, "abcxyz"),
        ];
        assert_eq!(select_session(sessions, "abc").unwrap(), handle(HarnessKind::Codex, "abc"));
    }

    /// An id several agents' sessions have names none of them, and says how to name each.
    #[rstest]
    fn an_id_shared_across_harnesses_lists_their_atuin_ids() {
        let sessions = vec![
            session(HarnessKind::Codex, "dup"),
            session(HarnessKind::ClaudeCode, "dup"),
            session(HarnessKind::Pi, "dupe"),
        ];
        let ids: Vec<String> = sessions.iter().map(|s| s.atuin_id.short()).collect();
        let err = select_session(sessions.clone(), "dup").unwrap_err().to_string();
        assert!(err.contains(&ids[0]) && err.contains(&ids[1]), "{err}");
        assert!(!err.contains(&ids[2]), "{err}");
        let picked = select_session(sessions, &ids[1]).unwrap();
        assert_eq!(picked, handle(HarnessKind::ClaudeCode, "dup"));
    }

    #[rstest]
    fn session_json_has_a_stable_shape() {
        let mut s = session(HarnessKind::ClaudeCode, "abcdef0123456789");
        s.message_count = 3;
        s.usage = Usage {
            input: Some(10),
            output: Some(20),
            cache_read: Some(1),
            cache_write: Some(2),
            reasoning: None,
        };
        s.title = Some("hello".to_owned());

        let v = serde_json::to_value(session_json(&s)).unwrap();
        assert_eq!(v["harness"], "claude-code");
        assert_eq!(v["session_id"], "abcdef0123456789");
        assert_eq!(v["atuin_id"], s.atuin_id.to_string());
        assert_eq!(v["message_count"], 3);
        assert_eq!(v["tokens"]["input"], 10);
        assert_eq!(v["tokens"]["output"], 20);
        // A count the harness did not report stays absent rather than reading as 0.
        assert_eq!(v["tokens"]["reasoning"], Value::Null);
        assert_eq!(v["title"], "hello");
        // Absent optionals are omitted rather than serialized as null.
        assert!(v.get("cwd").is_none());
        assert!(v.get("host").is_none());
        assert!(v.get("parent_kind").is_none());
        assert!(v.get("last_reply").is_none());
    }

    #[rstest]
    #[case::subagent(ParentKind::Subagent, "subagent")]
    #[case::fork(ParentKind::Fork, "fork")]
    #[case::continuation(ParentKind::Continuation, "continuation")]
    fn session_json_carries_the_parent_relation(#[case] kind: ParentKind, #[case] want: &str) {
        let mut s = session(HarnessKind::Codex, "child");
        s.parent = Some(handle(HarnessKind::Codex, "parent"));
        s.parent_kind = Some(kind);
        s.last_reply = Some("done".to_owned());

        let v = serde_json::to_value(session_json(&s)).unwrap();
        assert_eq!(v["parent"]["session_id"], "parent");
        assert_eq!(v["parent_kind"], want);
        assert_eq!(v["last_reply"], "done");
    }

    #[rstest]
    fn session_json_names_the_recording_host() {
        let mut s = session(HarnessKind::Codex, "abc");
        s.host = Some(HostId(uuid::Uuid::from_u128(0x3f9a_12bc)));

        let v = serde_json::to_value(session_json(&s)).unwrap();
        assert_eq!(v["host"], "0000000000000000000000003f9a12bc");
    }

    /// `show` names a session's links by atuin id, in text and JSON, leaving out those unknown.
    #[rstest]
    fn show_names_links_by_atuin_id() {
        let id = |n: u128| AtuinSessionId::from(uuid::Uuid::from_u128(n));
        let mut s = session(HarnessKind::Codex, "child");
        s.parent = Some(handle(HarnessKind::Codex, "parent"));
        s.parent_atuin_id = Some(id(1));
        s.root_atuin_id = Some(id(2));
        s.child_atuin_ids = vec![id(3), id(4)];

        let v = serde_json::to_value(session_json(&s)).unwrap();
        assert_eq!(v["parent_atuin_id"], id(1).to_string());
        assert_eq!(v["root_atuin_id"], id(2).to_string());
        assert_eq!(
            v["children_atuin_ids"],
            serde_json::json!([id(3).to_string(), id(4).to_string()])
        );

        let mut out = Vec::new();
        write_session_header(&mut out, &s).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(&format!("parent      {}\n", id(1))), "{text}");
        assert!(text.contains(&format!("root        {}\n", id(2))), "{text}");
        assert!(text.contains(&format!("children    {}, {}\n", id(3), id(4))), "{text}");

        let alone = session(HarnessKind::Codex, "alone");
        let v = serde_json::to_value(session_json(&alone)).unwrap();
        for key in ["parent_atuin_id", "root_atuin_id", "children_atuin_ids"] {
            assert!(v.get(key).is_none(), "{key}");
        }
        let mut out = Vec::new();
        write_session_header(&mut out, &alone).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains("parent ") && !text.contains("root ") && !text.contains("children"));
    }

    #[rstest]
    #[case(HarnessKind::ClaudeCode, "claude-code")]
    #[case(HarnessKind::Pi, "pi")]
    #[case(HarnessKind::Unknown, "unknown")]
    fn harness_name_maps_known_and_unknown(#[case] harness: HarnessKind, #[case] expected: &str) {
        assert_eq!(harness_name(harness), expected);
    }

    fn msg(role: Role, content: Vec<Content>) -> Message {
        Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(handle(HarnessKind::ClaudeCode, "s"))
            .source_id(SourceId::from("m".to_owned()))
            .timestamp(Timestamp::UNIX_EPOCH)
            .role(role)
            .content(content)
            .build()
    }

    fn tool_call(name: &str) -> Content {
        Content::ToolUse(ToolUse {
            id: ToolCallId::from("c1".to_owned()),
            name: name.to_owned(),
            input: Value::Null,
        })
    }

    fn tool_result(output: Value, error: bool) -> Content {
        Content::ToolResult(ToolResult {
            call: ToolCallId::from("c1".to_owned()),
            output,
            error,
        })
    }

    #[rstest]
    fn summary_prefers_text() {
        let m = msg(Role::Assistant, vec![Content::Text("hello world".to_owned())]);
        assert_eq!(message_summary(&m).unwrap().render(false), "hello world");
    }

    #[rstest]
    fn tail_render_strips_control_chars_from_tool_name_and_role_label() {
        // The tail view prints the captured tool-call name and free-form role label directly; a
        // recorded session must not smuggle terminal escapes through either sink.
        let m = msg(Role::Other("dev\x1b[31mil".to_owned()), vec![tool_call(
            "run\x1b]0;pwned\x07 now",
        )]);

        let summary = message_summary(&m).expect("a tool call yields a summary");
        // render(false) omits our own colour codes, so any control char left is from the payload.
        assert!(
            !summary.render(false).chars().any(char::is_control),
            "the tool-call name must be folded before the tail view prints it"
        );
        let (role_text, _) = display_role(&m, &summary);
        assert!(!role_text.chars().any(char::is_control), "the role label must be sanitized");
    }

    #[rstest]
    #[case(false, "✓ ok")]
    #[case(true, "✗ boom")]
    fn summary_marks_a_tool_result(#[case] is_error: bool, #[case] expected: &str) {
        let content = if is_error {
            "boom"
        } else {
            "ok"
        };
        let m = msg(Role::Tool, vec![tool_result(json!(content), is_error)]);
        assert_eq!(message_summary(&m).unwrap().render(false), expected);
    }

    #[rstest]
    fn summary_skips_content_less_messages() {
        assert!(message_summary(&msg(Role::User, vec![])).is_none());
        let blank = msg(Role::User, vec![Content::Text("   ".to_owned())]);
        assert!(message_summary(&blank).is_none());
    }

    #[rstest]
    #[case::empty(vec![], false)]
    #[case::blank(vec![Content::Text(" \n".to_owned())], false)]
    #[case::raw(vec![Content::Other(json!({"type": "attachment"}))], false)]
    #[case::text(vec![Content::Text("hi".to_owned())], true)]
    #[case::uncaptured_call(vec![tool_call("Bash")], true)]
    fn show_prints_only_rows_with_something_to_read(
        #[case] content: Vec<Content>,
        #[case] printed: bool,
    ) {
        let mut out = Vec::new();
        write_message_text(&mut out, &msg(Role::Other(String::new()), content)).unwrap();
        assert_eq!(!out.is_empty(), printed, "{}", String::from_utf8_lossy(&out));
    }

    /// A row of a role the enum does not name is headed with the harness's own (an away recap).
    #[rstest]
    fn show_heads_a_row_with_its_own_role() {
        let recap = msg(Role::Other("away_summary".to_owned()), vec![Content::Summary("s".into())]);
        let mut out = Vec::new();
        write_message_text(&mut out, &recap).unwrap();
        assert!(String::from_utf8(out).unwrap().starts_with("── away_summary · "));
    }

    /// A call's text input and a result's text blocks read as text, not as escaped JSON.
    #[rstest]
    fn show_prints_tool_text_as_text() {
        let call = Content::ToolUse(ToolUse {
            id: ToolCallId::from("c1".to_owned()),
            name: "exec".to_owned(),
            input: json!("const out = \"hi\";"),
        });
        let result = tool_result(json!([{"type": "text", "text": "line 1\nline 2"}]), false);
        let mut out = Vec::new();
        write_message_text(&mut out, &msg(Role::Assistant, vec![call, result])).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("[tool-call exec] const out = \"hi\";\n"), "{out}");
        assert!(out.contains("[tool-result] line 1\nline 2\n"), "{out}");
    }

    #[rstest]
    fn summary_marks_thinking() {
        let m = msg(Role::Assistant, vec![Content::ReasoningSummary { tokens: Some(7) }]);
        assert_eq!(message_summary(&m).unwrap().render(false), "» Reasoning · 7 tokens");
    }

    #[rstest]
    fn tool_result_line_is_labelled_tool() {
        // Claude models a tool result as a user-turn message; the line should still say "tool".
        let m = msg(Role::User, vec![tool_result(json!("ok"), false)]);
        let summary = message_summary(&m).unwrap();
        assert_eq!(display_role(&m, &summary).0, "tool");
    }

    #[rstest]
    fn summary_falls_through_empty_text_to_the_next_block() {
        let m = msg(Role::Assistant, vec![Content::Text(String::new()), tool_call("Bash")]);
        assert_eq!(message_summary(&m).unwrap().render(false), "⚙ Bash");
    }

    #[rstest]
    fn header_includes_title_when_present() {
        let mut s = session(HarnessKind::ClaudeCode, "abcdef0123456789");
        s.title = Some("My Session".to_owned());
        assert_eq!(
            tail_header(&s.handle, Some(&s), false),
            format!("● {} · claude-code · My Session", s.atuin_id.short())
        );
    }

    #[rstest]
    fn header_omits_title_when_absent() {
        assert_eq!(
            tail_header(&handle(HarnessKind::ClaudeCode, "abcdef0123456789"), None, false),
            "● abcdef012345 · claude-code"
        );
    }

    #[rstest]
    fn color_wraps_only_when_enabled() {
        assert_eq!(paint("x", Ansi::Dim, false), "x");
        assert_eq!(paint("x", Ansi::Dim, true), "\u{1b}[2mx\u{1b}[0m");

        let err = Summary::ToolResult {
            is_error: true,
            body: "boom".to_owned(),
        };
        assert_eq!(err.render(false), "✗ boom");
        let painted = err.render(true);
        assert!(painted.contains("\u{1b}[31m"), "error mark should be red");
        assert!(painted.ends_with("boom"), "body stays uncolored");
    }

    #[rstest]
    fn sanitize_neutralizes_terminal_escapes_in_captured_content() {
        // A recorded session could carry a clear-screen + window-title-spoof sequence.
        let hostile = "hi\x1b[2J\x1b]0;pwned\x07 there";
        let safe = sanitize(hostile);
        assert!(!safe.chars().any(char::is_control), "no control chars may reach the terminal");
        assert!(safe.contains("hi") && safe.contains("there"), "printable text is preserved");
    }

    #[rstest]
    fn sanitize_keeps_newlines_and_tabs_for_multiline_bodies() {
        assert_eq!(sanitize("a\n\tb"), "a\n\tb");
        assert!(matches!(sanitize("plain"), Cow::Borrowed(_)), "clean text is not reallocated");
    }

    #[rstest]
    fn search_match_json_carries_plain_text_and_match_ranges() {
        let highlighter = TextHighlighter::with_markers(['\u{E000}', '\u{E001}']).unwrap();
        let m = SessionMatch {
            session: session(HarnessKind::ClaudeCode, "abc"),
            title: highlighter.as_highlighted("the \u{E000}build\u{E001}".to_owned()),
            preview: highlighter.as_highlighted(String::new()),
            message_index: 4,
            matched: None,
            score: 2.5,
        };

        let v = serde_json::to_value(SearchMatchJson::from(&m)).unwrap();
        assert_eq!(v["session"]["session_id"], "abc");
        assert_eq!(v["score"], 2.5);
        assert_eq!(v["message_index"], 4);
        assert_eq!(v["title"]["text"], "the build");
        assert_eq!(v["title"]["matches"], json!([[4, 9]]));
        assert!(v["preview"].get("matches").is_none(), "no matches are omitted, not empty");
        assert!(v.get("matched").is_none(), "a match in the session itself names no other");

        let child = SessionMatch {
            matched: Some(atuin_client::ai_session::MatchedSession {
                handle: HarnessSession {
                    harness: HarnessKind::ClaudeCode,
                    session: "child".to_owned().into(),
                },
                title: highlighter.as_highlighted("\u{E000}build\u{E001} fix".to_owned()),
            }),
            ..m
        };
        let v = serde_json::to_value(SearchMatchJson::from(&child)).unwrap();
        assert_eq!(v["matched"]["session"]["session_id"], "child");
        assert_eq!(v["matched"]["title"]["matches"], json!([[0, 5]]));
    }

    /// The match ranges in the JSON are those of what a real search matched.
    #[rstest]
    #[case::all(SearchTerms::All(vec!["build".into()]), json!([[8, 13]]), json!([[4, 9]]))]
    #[case::any(
        SearchTerms::Any(vec!["build".into(), "nothing".into()]),
        json!([[8, 13]]),
        json!([[4, 9]])
    )]
    #[tokio::test]
    async fn search_match_json_ranges_come_from_the_search(
        #[case] terms: SearchTerms,
        #[case] title: Value,
        #[case] preview: Value,
    ) {
        let db = atuin_client::ai_session::AiSessionDatabase::in_memory().await.unwrap();
        let mut m = msg(Role::User, vec![Content::Text("the build broke".to_owned())]);
        m.session_title = Some("Fix the build".to_owned());
        db.append(&m).await.unwrap();

        let hits: Vec<SessionMatch> =
            db.search(terms, &SessionFilter::default(), 0).try_collect().await.unwrap();
        let [hit] = hits.as_slice() else {
            panic!("one match: {hits:?}");
        };
        let v = serde_json::to_value(SearchMatchJson::from(hit)).unwrap();
        assert_eq!(v["title"]["text"], "Fix the build");
        assert_eq!(v["title"]["matches"], title);
        assert_eq!(v["preview"]["text"], "the build broke");
        assert_eq!(v["preview"]["matches"], preview);
    }

    #[rstest]
    fn search_parses_list_filters_and_roles() {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            cmd: Cmd,
        }

        let since = "2026-11-27T18:00:00Z";
        let cli = <Cli as clap::Parser>::try_parse_from([
            "threads",
            "search",
            "--workspace",
            "/work/app",
            "--since",
            since,
            "--exclude-subagents",
            "--this-host",
            "--harness",
            "codex",
            "--role",
            "user",
            "--role",
            "assistant,tool",
            "flaky",
            "test",
        ])
        .unwrap();

        let Cmd::Search {
            query,
            harness,
            filters,
            role,
            ..
        } = cli.cmd
        else {
            panic!("not a search");
        };
        assert_eq!(query, ["flaky", "test"]);
        assert_eq!(harness, Some(HarnessArg::Codex));
        assert_eq!(role, [RoleArg::User, RoleArg::Assistant, RoleArg::Tool]);

        let host = HostId(uuid::Uuid::from_u128(42));
        let built = filters.build_filter(Some(host), harness, role).unwrap();
        assert_eq!(built.workspace, Some(PathBuf::from("/work/app")));
        assert_eq!(built.updated_since, Some(since.parse().unwrap()));
        assert!(built.exclude_subagents);
        assert_eq!(built.host, Some(host));
        assert!(built.or_unrecorded);
        assert_eq!(built.harness, Some(HarnessKind::Codex));
        assert_eq!(built.roles, [MessageRole::User, MessageRole::Assistant, MessageRole::Tool]);

        assert!(
            <Cli as clap::Parser>::try_parse_from(["threads", "search", "--role", "bogus", "q"])
                .is_err()
        );
    }

    #[rstest]
    #[tokio::test]
    async fn search_filters_narrow_results_end_to_end() {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            cmd: Cmd,
        }

        let db = atuin_client::ai_session::AiSessionDatabase::in_memory().await.unwrap();
        let t_old = Timestamp::from_second(1_700_000_000).unwrap();
        let t_new = Timestamp::from_second(1_800_000_000).unwrap();

        let mut user_in_app = msg(Role::User, vec![Content::Text("deploy failure".into())]);
        user_in_app.session = handle(HarnessKind::ClaudeCode, "user-app");
        user_in_app.cwd = Some(PathBuf::from("/work/app/sub"));
        user_in_app.timestamp = t_new;
        db.append(&user_in_app).await.unwrap();

        let mut assistant_in_app =
            msg(Role::Assistant, vec![Content::Text("deploy failure".into())]);
        assistant_in_app.session = handle(HarnessKind::ClaudeCode, "assistant-app");
        assistant_in_app.cwd = Some(PathBuf::from("/work/app"));
        assistant_in_app.timestamp = t_new;
        db.append(&assistant_in_app).await.unwrap();

        let mut old_in_app = msg(Role::User, vec![Content::Text("deploy failure".into())]);
        old_in_app.session = handle(HarnessKind::ClaudeCode, "old-app");
        old_in_app.cwd = Some(PathBuf::from("/work/app"));
        old_in_app.timestamp = t_old;
        db.append(&old_in_app).await.unwrap();

        let mut other_ws = msg(Role::User, vec![Content::Text("deploy failure".into())]);
        other_ws.session = handle(HarnessKind::ClaudeCode, "other-ws");
        other_ws.cwd = Some(PathBuf::from("/work/other"));
        other_ws.timestamp = t_new;
        db.append(&other_ws).await.unwrap();

        let mut subagent = msg(Role::User, vec![Content::Text("deploy failure".into())]);
        subagent.session = handle(HarnessKind::ClaudeCode, "sub-app");
        subagent.cwd = Some(PathBuf::from("/work/app"));
        subagent.timestamp = t_new;
        subagent.parent = Some(handle(HarnessKind::ClaudeCode, "user-app"));
        subagent.parent_kind = Some(ParentKind::Subagent);
        db.append(&subagent).await.unwrap();

        let cli = <Cli as clap::Parser>::try_parse_from([
            "threads",
            "search",
            "--workspace",
            "/work/app",
            "--since",
            &t_new.to_string(),
            "--exclude-subagents",
            "--role",
            "user",
            "deploy",
        ])
        .unwrap();
        let Cmd::Search {
            query,
            harness,
            filters,
            role,
            ..
        } = cli.cmd
        else {
            panic!("not a search");
        };
        let filter = filters.build_filter(None, harness, role).unwrap();
        let hits: Vec<SessionMatch> =
            db.search(SearchTerms::All(query), &filter, 0).try_collect().await.unwrap();
        let ids: Vec<&str> = hits.iter().map(|h| h.session.handle.session.as_ref()).collect();
        assert_eq!(ids, ["user-app"]);
    }
}
