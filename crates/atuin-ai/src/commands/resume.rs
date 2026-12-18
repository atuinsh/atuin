//! `atuin threads resume [QUERY]`: pick a captured AI coding-agent session and resume it.
//!
//! - A QUERY that is a session id (or a unique prefix of one) resumes it directly, no picker.
//!   A session that can't be resumed opens the picker on it, so the reason shows. An id that
//!   names several sessions (a prefix of several, or one id several agents have) opens the
//!   picker on them, to pick one; without a terminal to run it on, it fails, listing them.
//! - A session whose transcript isn't on this machine (recorded on another host, or deleted) is
//!   restored from the synced messages first: the harness's own transcript is written out, then
//!   resumed with the usual command. That happens only once a session is chosen (enter or tab in
//!   the picker, or named by id), in this process, before the command is run or handed to the
//!   shell widget, so the command the widget puts on the command line works as it stands.
//! - `--in <harness>` continues the session the id names in another harness instead: it is
//!   written out there as a new session (its tool calls carried over as the target's own where
//!   it has a like tool, notes where they weren't captured whole; see
//!   [`atuin_common::harnesstools::continuation`]) and that is resumed, the same way. A session
//!   that went on separately on several machines is continued along one branch, which `--branch`
//!   must name: without it, it fails listing them (the picker takes the newest, saying so). In the
//!   picker, accepting a session asks where to resume it: its own harness first, then the others
//!   installed here (see [`crate::resume_tui::chooser`]; `[threads] resume_chooser = false`
//!   skips that).
//! - A session whose transcript is here is caught up with sync first (see
//!   [`crate::resume_tui::catchup`]): when it went on on another machine, the messages this copy
//!   lacks are appended. When that can't be done (an agent here has it open, it went another way
//!   here, or this copy has messages sync hasn't got), nothing is written, and it fails saying
//!   so: `--as-is` resumes this copy as it is, `--fork` forks it instead, and `--switch` (for a
//!   copy that went another way, all of it synced) switches it to another branch, in place,
//!   under the same id: the history it shares with that branch is kept as it is, and the
//!   branch's messages since are appended from sync. The branch it was on stays in atuin, and the
//!   copy as it was is kept as a backup in atuin's data directory.
//! - `--fork` forks it instead: it is written out as a new session of its own harness, with the
//!   same history, linked to it as a fork (see [`atuin_common::harnesstools::fork`]), and that is
//!   resumed. The original is left as it is. A session that went on separately on several
//!   machines forks from its newest branch.
//! - `--branch` picks the branch to catch up to, to switch to, to fork from, or to continue in
//!   another harness: `this`, `@<host id>`, or the start of its head's id. `--switch` with several
//!   branches to switch to, and `--in` with several branches, need it.
//! - `--as-is`, `--switch` and `--branch` need an id naming a single session that can resume here:
//!   anything else is an error (listing the sessions an id names), never the picker, which would
//!   drop them.
//! - From the shell widget (`--shell-widget`), the result goes to stderr using the history
//!   search's protocol: `__atuin_accept__:<cmd>` to run it, plain `<cmd>` to edit it, nothing to
//!   leave the command line alone.
//! - Standalone on a terminal, resuming changes directory and execs the harness.
//! - With `--print`, or when stdout is not a terminal, the command is printed instead.
//! - The picker needs a terminal: without one, it fails saying to name the session instead.
//!
//! The picker reads the record store directly and never waits for the daemon.

use std::io::{self, IsTerminal, Write};
use std::sync::Arc;

use atuin_client::ai_session::{Analysis, AtuinSessionId, HarnessKind, HarnessSession, SourceId};
use atuin_client::settings::{AiSessionFilterMode, Settings};
use atuin_client::stores::Stores;
use atuin_client::theme::ThemeManager;
use atuin_common::quote;
use atuin_common::string::EscapeNonPrintablePosixExt as _;
use atuin_common::time::DateTimeExt as _;
use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{Args, ValueEnum};
use eyre::{Result, bail};
use jiff::tz::TimeZone;

use super::session::{HarnessArg, one_line};
use crate::resume_tui::catchup::{self, CatchUp, Held};
use crate::resume_tui::rebuild::{DaemonProbe, RebuildProbe};
use crate::resume_tui::resumer::{HarnessResumer, NotResumable, Resume, shell_line};
use crate::resume_tui::source::{Relation, harness_arg, harness_label};
use crate::resume_tui::threads::ThreadsSource;
use crate::resume_tui::{
    Outcome, Picker, ResumeContext, ResumePlan, Resumer, SessionRow, SessionSource, startup,
};

const ACCEPT_PREFIX: &str = "__atuin_accept__:";

const NO_THREADS_DISABLED_MSG: &str =
    "no threads here yet: turn them on with `atuin setup --only --threads --daemon`";

/// Ids shorter than this are treated as search text, so a short word can't resume by accident.
const MIN_ID_PREFIX: usize = 6;

/// The most of a session's title a line of output outside the picker shows.
const TITLE_WIDTH: usize = 72;

/// A session's title (agent-supplied, so untrusted) for a line of output outside the picker: on
/// one line, without control characters, so it can't break the line or send the terminal escape
/// sequences.
fn title_line(title: &str) -> String {
    one_line(title, TITLE_WIDTH)
}

#[derive(Args, Debug)]
pub struct Cmd {
    /// Search text, or a thread id (or unique id prefix) to resume without the picker.
    #[arg(value_name = "QUERY")]
    query: Vec<String>,

    /// Print the resume command instead of running it.
    #[arg(long)]
    print: bool,

    /// Continue the thread QUERY names (by id, or a unique id prefix) in another agent: it is
    /// written out as a new session there, tool calls carried over as its own where it has a like
    /// tool (notes where they weren't captured whole), and resumed. One that went on separately on
    /// several machines needs `--branch`.
    #[arg(long = "in", value_name = "HARNESS", value_parser = continue_in_parser())]
    continue_in: Option<HarnessArg>,

    /// Fork the thread QUERY names (by id, or a unique id prefix): it is written out as a new
    /// session of the same agent, with the same history, and resumed. The original is left as
    /// it is.
    #[arg(long, conflicts_with = "continue_in")]
    fork: bool,

    /// Resume this machine's copy of the thread QUERY names as it is, without catching it up
    /// with sync.
    #[arg(long, conflicts_with_all = ["fork", "continue_in"])]
    as_is: bool,

    /// Switch this machine's copy of the thread QUERY names to another branch (the one
    /// `--branch` names, else the only one it can be switched to), in place, and resume it: the
    /// history it shares with that branch is kept as it is, and the branch's messages since are
    /// appended from sync. The branch it was on stays in atuin, for `--fork` to bring back, and
    /// the copy as it was is kept as a backup. Only when sync holds all of it and no agent here
    /// has it open.
    #[arg(long, conflicts_with_all = ["fork", "continue_in", "as_is"])]
    switch: bool,

    /// The branch of the thread QUERY names to catch up to, to switch to with `--switch`, to
    /// fork from with `--fork`, or to continue with `--in`: `this`, `@<host id>`, or the start of
    /// its head's id. The newest by default; `--in`, and `--switch` with several branches to
    /// switch to, need it named.
    #[arg(long, value_name = "BRANCH", conflicts_with = "as_is")]
    branch: Option<String>,

    /// The filter the picker opens in (default: global).
    #[arg(long, value_enum)]
    filter_mode: Option<AiSessionFilterMode>,

    /// Height of the inline picker; 0 for fullscreen.
    #[arg(long)]
    inline_height: Option<u16>,

    /// Keymap mode, as passed by the shell widget.
    #[arg(long, value_enum, hide = true)]
    keymap_mode: Option<atuin_client::settings::KeymapMode>,

    /// Report the result on stderr for the shell widget.
    #[arg(long, hide = true)]
    shell_widget: bool,
}

/// `--in` offers only the agents atuin can write a session for.
fn continue_in_parser() -> impl TypedValueParser<Value = HarnessArg> {
    let targets = HarnessArg::value_variants()
        .iter()
        .filter(|arg| harness_arg(HarnessKind::from(**arg)).is_some())
        .filter_map(ValueEnum::to_possible_value);
    PossibleValuesParser::new(targets).try_map(|name| HarnessArg::from_str(&name, false))
}

/// Where the result goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Output {
    /// The shell widget reads stderr.
    Widget,
    /// Print the command on stdout.
    Print,
    /// chdir and exec.
    Exec,
}

impl Cmd {
    /// Whether someone is there to answer a question first: the shell widget, or a terminal
    /// picker, not a printed command.
    #[must_use]
    pub fn is_interactive(&self) -> bool {
        self.output() != Output::Print
    }

    fn output(&self) -> Output {
        if self.shell_widget {
            Output::Widget
        } else if self.print || !io::stdout().is_terminal() {
            Output::Print
        } else {
            Output::Exec
        }
    }

    /// The query, from the arguments or the widget's `ATUIN_QUERY`.
    /// The flag given that only resumes the session an id names (`--switch`, `--branch`,
    /// `--as-is`), which the picker would drop: the first, as errors name it.
    fn single_session_flag(&self) -> Option<&'static str> {
        self.switch
            .then_some("--switch")
            .or(self.branch.as_ref().map(|_| "--branch"))
            .or(self.as_is.then_some("--as-is"))
    }

    fn query(&self) -> String {
        if self.query.is_empty() {
            atuin_common::env::var("ATUIN_QUERY").unwrap_or_default()
        } else {
            self.query.join(" ")
        }
    }
}

/// A query that looks like a session id: one word of id characters, long enough, with a digit
/// unless it could be the end of an atuin id (which can be letters alone).
fn looks_like_id(query: &str) -> bool {
    query.len() >= MIN_ID_PREFIX
        && query.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        && (query.chars().any(|c| c.is_ascii_digit()) || AtuinSessionId::is_suffix(query))
}

/// The single session `query` names, if it is an exact id or a unique prefix (an id several
/// harnesses have names none).
async fn direct_match(source: &dyn SessionSource, query: &str) -> Result<Option<SessionRow>> {
    if !looks_like_id(query) {
        return Ok(None);
    }
    let mut found = source.find_by_id(query).await?;
    let atuin_id = query.parse::<AtuinSessionId>().ok();
    let exact: Vec<usize> = (0..found.len())
        .filter(|&i| {
            let row = &found[i];
            row.handle.session.as_ref() == query || atuin_id == Some(row.atuin_id)
        })
        .collect();
    if let [exact] = exact.as_slice() {
        return Ok(Some(found.swap_remove(*exact)));
    }
    let mut found = resumable_first(found);
    Ok(if found.len() == 1 {
        found.pop()
    } else {
        None
    })
}

/// The sessions an id names, `found`, but for subagents named beside the session they work for:
/// one stands for that session (see [`direct_target`]), so it is not another to pick.
fn resumable_first(mut found: Vec<SessionRow>) -> Vec<SessionRow> {
    let named: Vec<HarnessSession> = found.iter().map(|r| r.handle.clone()).collect();
    found
        .retain(|r| r.relation.is_listed() || r.parent.as_ref().is_none_or(|p| !named.contains(p)));
    found
}

/// Whether the picker has a terminal to run on: stdin and stdout, or `/dev/tty` for whichever of
/// them isn't one (crossterm reads keys from stdin only when it is a terminal).
fn picker_has_a_terminal() -> bool {
    (io::stdin().is_terminal() && io::stdout().is_terminal())
        || std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").is_ok()
}

/// What to say when `query` names several sessions and there's no terminal to pick one on: each
/// on a line of its own, with its harness, when it last changed (in `tz`) and its title.
fn ambiguous_note(query: &str, found: &[SessionRow], tz: &TimeZone) -> String {
    let note = format!(
        "{query} names {} threads; run `atuin threads resume {query}` on a terminal to pick one:",
        found.len()
    );
    note + &listing(found, tz)
}

/// `found`, each on a line of its own, with its harness, when it last changed (in `tz`) and its
/// title.
fn listing(found: &[SessionRow], tz: &TimeZone) -> String {
    let width = found.iter().map(|r| harness_label(r.handle.harness).len()).max().unwrap_or(0);
    let mut note = String::new();
    for row in found {
        let when = tz.to_datetime(row.updated_at).display().ymd_hm();
        note.push_str(&format!(
            "\n  {:<width$}  {when}  {}  ({})",
            harness_label(row.handle.harness),
            title_line(&row.title.text),
            row.handle.session.as_ref().escape_non_printable(),
        ));
    }
    note
}

/// What to say when `flag` (`--switch`, `--branch`, `--as-is`) is given with a `query` that names
/// no single session: the picker would drop the flag, so it is an error, listing what `query`
/// names.
fn be_more_specific(flag: &str, query: &str, found: &[SessionRow], tz: &TimeZone) -> String {
    let query = query.escape_non_printable();
    match found.len() {
        0 => format!("`{flag}` resumes the thread an id names: no thread has the id \"{query}\""),
        n => format!(
            "`{flag}` resumes the thread an id names: {query} names {n} threads; be more \
             specific:{}",
            listing(found, tz)
        ),
    }
}

/// The session named, `row`, can't be resumed here, for `why`: the picker opens on it instead, so
/// the reason shows (and another can be picked). With `flag` (`--switch`, `--branch`, `--as-is`)
/// given, which the picker would drop, or without a `terminal` to open it on, an error saying
/// why.
fn picker_on(
    row: SessionRow,
    why: NotResumable,
    flag: Option<&str>,
    terminal: bool,
) -> Result<(SessionRow, NotResumable)> {
    let with = flag.map(|flag| format!(" with `{flag}`")).unwrap_or_default();
    if flag.is_some() || !terminal {
        bail!("{}", escaped(&format!("can't resume {}{with}: {why}", row.handle.session)));
    }
    Ok((row, why))
}

/// `message` without the control characters an agent-supplied part of it (an id, an agent's
/// stderr) may carry, line by line: its lines stay lines.
fn escaped(message: &str) -> String {
    let lines: Vec<String> =
        message.lines().map(|line| line.escape_non_printable().to_string()).collect();
    lines.join("\n")
}

/// With `flag` (`--switch`, `--branch`, `--as-is`) given and `query` naming no single session, the
/// error saying to be more specific ([`be_more_specific`]).
async fn no_single_session_for(
    source: &dyn SessionSource,
    query: &str,
    flag: Option<&str>,
) -> Result<()> {
    let Some(flag) = flag else {
        return Ok(());
    };
    let found = if looks_like_id(query) {
        resumable_first(source.find_by_id(query).await?)
    } else {
        Vec::new()
    };
    bail!("{}", be_more_specific(flag, query, &found, &TimeZone::system()))
}

/// The sessions `query` names when it is an id naming several (see [`direct_match`]), for the
/// picker to open on; empty when it names one or none. Without a terminal to pick one on, an
/// error listing them.
async fn ambiguous_matches(
    source: &dyn SessionSource,
    query: &str,
    terminal: bool,
) -> Result<Vec<SessionRow>> {
    if !looks_like_id(query) {
        return Ok(Vec::new());
    }
    let found = resumable_first(source.find_by_id(query).await?);
    if found.len() < 2 {
        return Ok(Vec::new());
    }
    if !terminal {
        bail!("{}", ambiguous_note(query, &found, &TimeZone::system()));
    }
    Ok(found)
}

/// The session `query` names directly (see [`direct_match`]). A subagent never resumes, so one
/// named stands for the session it works for, with a note saying so.
async fn direct_target(
    source: &dyn SessionSource,
    query: &str,
) -> Result<Option<(SessionRow, Option<String>)>> {
    let Some(mut row) = direct_match(source, query).await? else {
        return Ok(None);
    };
    let named = row.handle.session.clone();
    // Subagents can spawn subagents; the bound only guards against a cycle in bad data.
    for _ in 0..16 {
        if row.relation != Relation::Subagent {
            break;
        }
        let Some(parent) = row.parent.clone() else {
            break;
        };
        let found = source.find_by_id(parent.session.as_ref()).await?;
        let Some(up) = found.into_iter().find(|r| r.handle == parent) else {
            bail!(
                "{} is a subagent, which can't be resumed, and the session it works for ({}) \
                 isn't in the session database",
                named.as_ref().escape_non_printable(),
                parent.session.as_ref().escape_non_printable()
            );
        };
        row = up;
    }
    let note = (row.handle.session != named).then(|| {
        format!(
            "{} is a subagent, which can't be resumed: using the session it works for instead, {} \
             ({:?})",
            named.as_ref().escape_non_printable(),
            row.handle.session.as_ref().escape_non_printable(),
            title_line(&row.title.text)
        )
    });
    Ok(Some((row, note)))
}

/// Whether resume could find any thread here: the record store holds some, or the daemon is
/// rebuilding the threads index and may yet bring some back.
///
/// A record store that cannot be read counts as holding threads. For example, a daemon of an older
/// build may keep the record store at an older schema, which this build cannot read. Resume
/// replaces that daemon before reading the store, and the new daemon brings the schema up to date.
pub async fn has_anything_to_resume(settings: &Settings) -> bool {
    has_anything_to_resume_with(settings, &DaemonProbe::new(settings)).await
}

/// [`has_anything_to_resume`], asking `probe` whether the daemon is rebuilding.
async fn has_anything_to_resume_with(settings: &Settings, probe: &dyn RebuildProbe) -> bool {
    match atuin_client::ai_session::has_threads(settings).await {
        Ok(true) | Err(_) => true,
        Ok(false) => probe.rebuilding().await.is_some(),
    }
}

/// Opens the read-only record store source for resume, bailing when the store isn't ready to
/// serve threads yet.
async fn open_source(
    settings: &Settings,
    context: &ResumeContext,
    probe: &dyn RebuildProbe,
) -> Result<ThreadsSource> {
    let db = match Stores::threads_read_only(settings).await {
        Ok(Some(db)) => db,
        // The store is created when Atuin or the daemon first opens it.
        Ok(None) if settings.threads.enabled => {
            bail!("no threads here yet: the Atuin daemon hasn't recorded any");
        }
        Ok(None) => bail!("{NO_THREADS_DISABLED_MSG}"),
        Err(err)
            if !settings.threads.enabled
                && err.is_unmigrated_schema()
                && probe.rebuilding().await.is_none() =>
        {
            bail!("{NO_THREADS_DISABLED_MSG}");
        }
        Err(err) => {
            return Err(eyre::Report::new(err).wrap_err(format!(
                "could not open the threads database {}",
                settings.store_path().display()
            )));
        }
    };

    let source = ThreadsSource::new(db, context);
    if !settings.threads.enabled
        && !source.has_sessions().await?
        && probe.rebuilding().await.is_none()
    {
        bail!("{NO_THREADS_DISABLED_MSG}");
    }
    Ok(source)
}

pub async fn run(cmd: Cmd, mut settings: Settings) -> Result<()> {
    startup("started");
    if let Some(mode) = cmd.filter_mode {
        settings.threads.filter_mode = Some(mode);
    }
    if let Some(mode) = cmd.keymap_mode {
        settings.keymap_mode = mode;
    }
    let settings = Arc::new(settings);
    let output = cmd.output();
    let query = cmd.query();

    let context = ResumeContext::current(&settings).await?;
    startup("context read");
    let probe = DaemonProbe::new(settings.as_ref());
    let source: Arc<dyn SessionSource> = Arc::new(open_source(&settings, &context, &probe).await?);
    startup("session database open");
    let resumer: Arc<dyn Resumer> = Arc::new(HarnessResumer::new(context.clone(), &settings));

    if cmd.fork || cmd.continue_in.is_some() {
        let (source, resumer, query) = (source.as_ref(), resumer.as_ref(), query.trim());
        let (branch, here) = (cmd.branch.as_deref(), context.host_id.as_str());
        let (plan, status) = match cmd.continue_in {
            Some(into) => continue_plan(source, resumer, query, into, branch, here).await?,
            None => fork_plan(source, resumer, query, branch, here).await?,
        };
        // The widget reads stderr for the command: nothing else may go there.
        if output != Output::Widget {
            eprintln!("atuin: {}", status.escape_non_printable());
        }
        return finish(Outcome::Resume(plan), output);
    }

    let mut preselect = None;
    let target = direct_target(source.as_ref(), query.trim()).await?;
    // These only resume the session an id names: the picker would drop them.
    let flag = cmd.single_session_flag();
    if target.is_none() {
        no_single_session_for(source.as_ref(), query.trim(), flag).await?;
    }
    // An id naming several sessions opens the picker on them, to pick one.
    let matches = if target.is_none() {
        ambiguous_matches(source.as_ref(), query.trim(), picker_has_a_terminal()).await?
    } else {
        Vec::new()
    };
    if let Some((row, note)) = target {
        // The widget reads stderr for the command: nothing else may go there.
        if let Some(note) = note
            && output != Output::Widget
        {
            eprintln!("atuin: {note}");
        }
        let branch = cmd.branch.as_deref();
        let (source, resumer) = (source.as_ref(), resumer.as_ref());
        let how = if cmd.switch {
            Direct::Switch
        } else if cmd.as_is {
            Direct::AsIs
        } else {
            Direct::CatchUp
        };
        let plan = direct_plan(source, resumer, &row, how, branch, &context.host_id).await?;
        match plan {
            Ok((plan, status)) => {
                // The widget reads stderr for the command: nothing else may go there.
                if let Some(status) = status
                    && output != Output::Widget
                {
                    eprintln!("atuin: {}", status.escape_non_printable());
                }
                return finish(Outcome::Resume(plan), output);
            }
            Err(why) => preselect = Some(picker_on(row, why, flag, picker_has_a_terminal())?),
        }
    }

    startup("query checked");
    if !picker_has_a_terminal() {
        bail!(
            "the picker needs a terminal; to resume without one, name the thread: `atuin threads \
             resume <id>` (`atuin threads list` lists them)"
        );
    }
    let mut themes = ThemeManager::default();
    let theme = themes.load_theme(settings.theme.name.as_str());
    let (outcome, note) = Picker {
        settings: &settings,
        theme,
        source,
        resumer,
        context,
        query,
        inline_height: cmd.inline_height,
        preselect,
        matches,
    }
    .run()
    .await?;
    if let Some(note) = note
        && output != Output::Widget
    {
        eprintln!("atuin: {}", note.escape_non_printable());
    }
    finish(outcome, output)
}

/// How `atuin threads resume <id>` resumes the session in its own agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direct {
    /// Caught up with sync first.
    CatchUp,
    /// As it is (`--as-is`).
    AsIs,
    /// Switched to another branch first (`--switch`).
    Switch,
}

/// `atuin threads resume <id>`: the plan resuming `row` in its own agent, caught up with sync first
/// (`how`: or as it is, or switched) to the head `branch` names, and what to say of it; inside,
/// why it can't resume here. A choice to make (see [`Held`]) is an error saying how to make it.
async fn direct_plan(
    source: &dyn SessionSource,
    resumer: &dyn Resumer,
    row: &SessionRow,
    how: Direct,
    branch: Option<&str>,
    here: &str,
) -> Result<Result<(ResumePlan, Option<String>), NotResumable>> {
    if how == Direct::AsIs {
        match resumer.plan(row).await {
            Ok(Resume {
                plan,
                restore: None,
                ..
            }) => return Ok(Ok((plan, None))),
            Err(why) => return Ok(Err(why)),
            // No copy here to resume as it is: it is restored.
            Ok(_) => {}
        }
    }
    let head = match branch {
        Some(selector) => Some(pick_head(source, row, selector, here).await?),
        None => None,
    };
    if how == Direct::Switch {
        return Ok(resumer.switch(source, row, head.as_ref()).await.map(|switched| {
            let status = switched.status();
            (switched.plan, Some(status))
        }));
    }
    Ok(match resumer.catch_up(source, row, head.as_ref()).await {
        Ok(CatchUp::Ready { plan, status }) => Ok((plan, status)),
        Ok(CatchUp::Choice(held)) => bail!("{}", choice_note(row, &held, here)),
        Err(why) => Err(why),
    })
}

/// The head of `row` that `selector` names (`--branch`).
async fn pick_head(
    source: &dyn SessionSource,
    row: &SessionRow,
    selector: &str,
    here: &str,
) -> Result<SourceId> {
    let analysis = source.analyse(&row.handle).await?;
    let heads = analysis.as_ref().map(Analysis::heads).unwrap_or_default();
    let now = jiff::Timestamp::now();
    match catchup::pick_branch(heads, selector, now, here) {
        Ok(head) => Ok(head.source_id.clone()),
        Err(why) => {
            // Line by line: the listing of branches keeps its lines.
            bail!("--branch: {}", escaped(&why))
        }
    }
}

/// What to say when catching `row` up needs a choice: why, and the flags that make it. Ids are
/// agent-supplied: shown without their control characters.
fn choice_note(row: &SessionRow, held: &Held, here: &str) -> String {
    let id = quote::sh(row.handle.session.as_ref());
    let id = id.escape_non_printable();
    let status = held.status();
    let mut note =
        format!("{}: `--as-is` resumes this copy as it is", status.escape_non_printable());
    if let Some(branch) = held.branches.get(held.chosen) {
        let pick = if held.chosen == 0 {
            String::new()
        } else {
            format!(" --branch {}", quote::sh(&branch.selector).escape_non_printable())
        };
        note.push_str(&format!(
            ", `atuin threads resume {id} --fork{pick}` forks it from {}'s branch",
            branch.host
        ));
    }
    // The branch `--branch` named, when the copy can be switched to it; else the first it can.
    // Without `--branch`, `--switch` goes to the only branch it can, and refuses to choose
    // between several.
    let named = held.branches.get(held.chosen).filter(|b| b.switch && held.chosen != 0);
    if let Some(branch) = named.or_else(|| held.switches().next()) {
        let pick = if named.is_none() && held.switches().count() == 1 {
            String::new()
        } else {
            format!(" --branch {}", quote::sh(&branch.selector).escape_non_printable())
        };
        note.push_str(&format!(
            ", `atuin threads resume {id} --switch{pick}` switches this copy to {}'s branch",
            branch.host
        ));
    }
    if held.branches.len() > 1 {
        note.push_str("; `--branch` picks another:");
        let now = jiff::Timestamp::now();
        for branch in &held.branches {
            let line = catchup::describe(&branch.head, now, here);
            note.push_str(&format!("\n  {}  {line}", branch.selector.escape_non_printable()));
        }
    }
    note
}

/// `atuin threads resume <id> --in <harness>`: write the session `query` names out as a new session
/// of `into`, along the branch `branch` names, and the plan that resumes it, with the status line
/// saying what was flattened. A session that went on separately on several machines needs one
/// named: it is an error listing them. A session of `into` already is resumed, as without
/// `--in`, saying so.
async fn continue_plan(
    source: &dyn SessionSource,
    resumer: &dyn Resumer,
    query: &str,
    into: HarnessArg,
    branch: Option<&str>,
    here: &str,
) -> Result<(ResumePlan, String)> {
    let into = HarnessKind::from(into);
    let Some((row, redirected)) = direct_target(source, query).await? else {
        bail!("`--in` continues the thread an id names: no single thread has the id {query:?}");
    };
    let kind = row.handle.harness;
    if into == kind {
        let resumed = direct_plan(source, resumer, &row, Direct::CatchUp, branch, here).await?;
        let (plan, said) = resumed.map_err(|why| {
            eyre::eyre!("{}", escaped(&format!("can't resume {}: {why}", row.handle.session)))
        })?;
        let mut status = format!("it's a {} session already: resuming it", harness_label(kind));
        for said in redirected.into_iter().chain(said) {
            status.push_str(&format!("; {said}"));
        }
        return Ok((plan, status));
    }
    let head = match branch {
        Some(selector) => Some(pick_head(source, &row, selector, here).await?),
        None => {
            // Which of several branches to carry on is the user's to say, as for `--switch`.
            let analysis = source.analyse(&row.handle).await?;
            if let Some(analysis) = analysis.filter(Analysis::diverged) {
                let (heads, now) = (analysis.heads(), jiff::Timestamp::now());
                let message = format!(
                    "can't continue {}: it went {} ways: name the branch to continue with \
                     `--branch`:{}",
                    row.handle.session,
                    heads.len(),
                    catchup::listing(heads, heads, now, here)
                );
                bail!("{}", escaped(&message));
            }
            None
        }
    };
    let continued = resumer.continue_in(source, &row, into, head.as_ref()).await;
    let continued = continued.map_err(|why| {
        eyre::eyre!("{}", escaped(&format!("can't continue {}: {why}", row.handle.session)))
    })?;
    let mut status = continued.status();
    if let Some(redirected) = redirected {
        status = format!("{redirected}; {status}");
    }
    if let Some(note) = &continued.note {
        status.push_str(&format!("; {note}"));
    }
    Ok((continued.plan, status))
}

/// `atuin threads resume <id> --fork`: write the session `query` names out as a fork of it, and the
/// plan that resumes that, with the status line saying so.
async fn fork_plan(
    source: &dyn SessionSource,
    resumer: &dyn Resumer,
    query: &str,
    branch: Option<&str>,
    here: &str,
) -> Result<(ResumePlan, String)> {
    let Some((row, redirected)) = direct_target(source, query).await? else {
        bail!("`--fork` forks the thread an id names: no single thread has the id {query:?}");
    };
    let head = match branch {
        Some(selector) => Some(pick_head(source, &row, selector, here).await?),
        None => None,
    };
    let from = catchup::fork_from(source, &row.handle, head.as_ref()).await;
    let forked = async { resumer.fork(source, &row, from?).await };
    let forked = forked.await.map_err(|why| {
        eyre::eyre!("{}", escaped(&format!("can't fork {}: {why}", row.handle.session)))
    })?;
    let mut status = forked.status();
    if let Some(redirected) = redirected {
        status = format!("{redirected}; {status}");
    }
    if let Some(note) = &forked.note {
        status.push_str(&format!("; {note}"));
    }
    Ok((forked.plan, status))
}

fn finish(outcome: Outcome, output: Output) -> Result<()> {
    let (plan, run) = match outcome {
        Outcome::Cancelled => return Ok(()),
        Outcome::Resume(plan) => (plan, true),
        Outcome::Edit(plan) => (plan, false),
    };
    match output {
        Output::Widget => {
            let line = printable_line(&plan)?;
            if run {
                eprintln!("{ACCEPT_PREFIX}{line}");
            } else {
                eprintln!("{line}");
            }
            Ok(())
        }
        Output::Exec if run => exec(&plan),
        Output::Print | Output::Exec => {
            let line = printable_line(&plan)?;
            let mut out = io::stdout().lock();
            writeln!(out, "{line}")?;
            Ok(())
        }
    }
}

/// The plan's shell line, to print. Quoted, it would still carry any control characters in the
/// session's id or directory (agent-supplied) to the terminal, and a newline would end the
/// widget's line early: such a plan is refused, showing them escaped.
fn printable_line(plan: &ResumePlan) -> Result<String> {
    let line = shell_line(plan);
    // A tab, quoted, is only a wide space.
    if line.contains(|c: char| c.is_control() && c != '\t') {
        bail!(
            "the session's resume command has control characters in it, so atuin won't print or \
             run it: {}",
            line.escape_non_printable()
        );
    }
    Ok(line)
}

/// Change into the session's directory and replace this process with the harness.
fn exec(plan: &ResumePlan) -> Result<()> {
    // On Windows, spawn the file the resumability check found (`claude.cmd`), which the bare name
    // would not resolve to. It is looked up as the check looked it up (a relative path against the
    // session's directory), and made absolute before changing directory, so a relative `PATH` entry
    // such as `.` finds what the check found; elsewhere the name is looked up as it was checked.
    use std::path::Path;

    use atuin_common::executable::resolve_in_path;
    use atuin_common::path::AbsPathBuf;

    use crate::resume_tui::resumer::program_to_check;

    let found = if cfg!(windows) {
        let to_check = program_to_check(plan);
        resolve_in_path(Path::new(&to_check)).map(AbsPathBuf::from_current_dir).transpose()?
    } else {
        None
    };
    if let Some(cwd) = &plan.cwd {
        std::env::set_current_dir(cwd)?;
    }
    let mut command = match &found {
        Some(found) => std::process::Command::new(found),
        None => std::process::Command::new(&plan.program),
    };
    command.args(&plan.args);
    if let Some(cwd) = &plan.cwd {
        // Keep $PWD in step, so harnesses that read it see the session's directory.
        command.env("PWD", cwd);
    }
    // The harness can take a while to start: say where the time goes, so it isn't put down to atuin.
    if let Some(took) = crate::resume_tui::resumer::time_writing() {
        eprintln!("atuin: wrote the session file in {}ms", took.as_millis());
    }
    eprintln!("atuin: starting {}…", plan.program.escape_non_printable());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = command.exec();
        bail!("failed to run {}: {err}", plan.command().escape_non_printable())
    }
    #[cfg(not(unix))]
    {
        let status = command.status()?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use rstest::rstest;

    use super::*;
    use crate::resume_tui::fake::{self, FakeResumer, FakeSource};
    use crate::resume_tui::rebuild::Rebuilding;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        cmd: Cmd,
    }

    #[rstest]
    #[case("7f3c9a12", true)]
    #[case("ses_4b8e2f1a9c3d7e6f", true)]
    #[case("7f3c9", false)]
    #[case("fix flaky", false)]
    #[case("release", false)]
    #[case::a_short_id_of_letters("deadbeef", true)]
    #[case::too_short_for_one("beef", false)]
    fn id_like_queries(#[case] query: &str, #[case] want: bool) {
        assert_eq!(looks_like_id(query), want);
    }

    #[rstest]
    #[case::whole(32)]
    #[case::past_the_timestamp(16)]
    #[tokio::test]
    async fn an_atuin_id_resumes_directly(#[case] len: usize) {
        let source = FakeSource::new();
        let wanted = source.find_by_id("7f3c9a12").await.unwrap().remove(0);
        let id = wanted.atuin_id.to_string();

        let row = direct_match(&source, &id[..len]).await.unwrap().unwrap();
        assert_eq!(row.handle, wanted.handle);
    }

    /// An id several agents have names no session to resume directly, and without a
    /// terminal to pick one on, each is listed.
    #[rstest]
    #[tokio::test]
    async fn an_id_several_agents_have_is_ambiguous() {
        use atuin_client::ai_session::HarnessKind;

        let mut claude = fake::row(HarnessKind::ClaudeCode, "7aaabc31-1631", "fix the flaky test");
        claude.updated_at = "2026-09-27T14:03:00Z".parse::<jiff::Timestamp>().unwrap();
        let mut pi = fake::row(HarnessKind::Pi, "7aaabc31-1631", "plan the dotfiles sync");
        pi.updated_at = "2026-09-26T09:12:00Z".parse::<jiff::Timestamp>().unwrap();
        let source = FakeSource::from_rows(vec![claude.clone(), pi.clone()]);
        assert!(direct_match(&source, "7aaabc31-1631").await.unwrap().is_none());
        assert_eq!(
            ambiguous_note("7aaabc31", &[claude, pi], &TimeZone::UTC),
            [
                "7aaabc31 names 2 threads; run `atuin threads resume 7aaabc31` on a terminal to \
                 pick one:",
                "  Claude Code  2026-09-27 14:03  fix the flaky test  (7aaabc31-1631)",
                "  Pi           2026-09-26 09:12  plan the dotfiles sync  (7aaabc31-1631)",
            ]
            .join("\n")
        );
    }

    /// A subagent an id names beside the session it works for is not counted apart from it;
    /// named alone, it stands for that session.
    #[rstest]
    #[tokio::test]
    async fn a_subagent_named_beside_sessions_is_left_out() {
        use atuin_client::ai_session::HarnessKind;

        use crate::resume_tui::source::Relation;

        let root = fake::row(HarnessKind::Pi, "01a11e4a-24bd", "the work");
        let other = fake::row(HarnessKind::Pi, "01a11e47-485a", "other work");
        let mut subagent = fake::row(HarnessKind::Pi, "01a11e4e-af40", "a part of it");
        subagent.relation = Relation::Subagent;
        subagent.parent = Some(root.handle.clone());
        let source = FakeSource::from_rows(vec![root.clone(), other, subagent.clone()]);

        let err = ambiguous_matches(&source, "01a11e4", false).await.unwrap_err().to_string();
        assert!(err.starts_with("01a11e4 names 2 threads"), "{err}");
        assert!(!err.contains("01a11e4e"), "{err}");
        let err = no_single_session_for(&source, "01a11e4", Some("--as-is")).await.unwrap_err();
        assert!(!err.to_string().contains("01a11e4e"), "{err}");

        let source = FakeSource::from_rows(vec![root.clone(), subagent.clone()]);
        let named = direct_match(&source, "01a11e4").await.unwrap().unwrap();
        assert_eq!(named.handle, root.handle);
        let source = FakeSource::from_rows(vec![subagent.clone()]);
        let named = direct_match(&source, "01a11e4").await.unwrap().unwrap();
        assert_eq!(named.handle, subagent.handle);

        // Its parent not named, the subagent is another session the id names, never dropped
        // for an unrelated one.
        let unrelated = fake::row(HarnessKind::Pi, "01a11e4f-0000", "unrelated");
        let source = FakeSource::from_rows(vec![unrelated, subagent]);
        assert_eq!(direct_match(&source, "01a11e4").await.unwrap(), None);
        assert_eq!(ambiguous_matches(&source, "01a11e4", true).await.unwrap().len(), 2);
    }

    /// `--branch` and `--as-is` only resume the session an id names: with an id naming several,
    /// or none, it is an error listing them, never the picker, which would drop the flag.
    #[rstest]
    #[tokio::test]
    async fn a_flag_on_no_single_session_says_to_be_more_specific() {
        use atuin_client::ai_session::HarnessKind;

        let mut claude = fake::row(HarnessKind::ClaudeCode, "7aaabc31-1631", "fix the flaky test");
        claude.updated_at = "2026-09-27T14:03:00Z".parse::<jiff::Timestamp>().unwrap();
        let mut pi = fake::row(HarnessKind::Pi, "7aaabc31-1631", "plan the dotfiles sync");
        pi.updated_at = "2026-09-26T09:12:00Z".parse::<jiff::Timestamp>().unwrap();
        assert_eq!(
            be_more_specific("--branch", "7aaabc31", &[claude, pi], &TimeZone::UTC),
            [
                "`--branch` resumes the thread an id names: 7aaabc31 names 2 threads; be more \
                 specific:",
                "  Claude Code  2026-09-27 14:03  fix the flaky test  (7aaabc31-1631)",
                "  Pi           2026-09-26 09:12  plan the dotfiles sync  (7aaabc31-1631)",
            ]
            .join("\n")
        );
        assert_eq!(
            be_more_specific("--as-is", "flaky", &[], &TimeZone::UTC),
            "`--as-is` resumes the thread an id names: no thread has the id \"flaky\""
        );

        let source = FakeSource::new();
        let ambiguous = "ses_4b8e2f1a9c3d7e";
        assert!(direct_target(&source, ambiguous).await.unwrap().is_none());
        for flag in ["--switch", "--branch", "--as-is"] {
            let err = no_single_session_for(&source, ambiguous, Some(flag)).await.unwrap_err();
            let err = err.to_string();
            assert!(err.contains("be more specific"), "{err}");
            assert!(err.contains("ses_4b8e2f1a9c3d7e6f"), "{err}");
            let err = no_single_session_for(&source, "flaky", Some(flag)).await.unwrap_err();
            assert!(err.to_string().contains("no thread has the id"), "{err}");
        }
        // Without them, the picker opens on the matches.
        assert!(no_single_session_for(&source, ambiguous, None).await.is_ok());
    }

    /// A session named that can't be resumed opens the picker on it, but not with `--branch` or
    /// `--as-is`, which the picker would drop, nor without a terminal to open it on: an error
    /// saying why.
    #[rstest]
    #[case::plain(None, true, None)]
    #[case::branch(Some("--branch"), true, Some("can't resume s with `--branch`: catching it up"))]
    #[case::no_terminal(None, false, Some("can't resume s: catching it up"))]
    #[case::no_terminal_with_a_flag(
        Some("--as-is"),
        false,
        Some("can't resume s with `--as-is`: catching it up")
    )]
    fn a_session_that_cant_resume_keeps_its_flags(
        #[case] flag: Option<&str>,
        #[case] terminal: bool,
        #[case] err: Option<&str>,
    ) {
        use atuin_client::ai_session::HarnessKind;

        let row = fake::row(HarnessKind::ClaudeCode, "s", "t");
        let why = NotResumable::CatchUp("no longer a head".to_owned());
        match (picker_on(row, why, flag, terminal), err) {
            (Ok((row, _)), None) => assert_eq!(row.handle.session.as_ref(), "s"),
            (Err(e), Some(want)) => assert!(e.to_string().starts_with(want), "{e}"),
            (got, _) => panic!("{got:?}"),
        }
    }

    /// An id naming several sessions opens the picker on all of them, given a terminal to pick
    /// one on; without one, it fails, listing them. A unique id, or a query that isn't an id,
    /// pins nothing.
    #[rstest]
    #[tokio::test]
    async fn an_ambiguous_id_opens_the_picker_on_its_sessions() {
        let source = FakeSource::new();
        let matches = ambiguous_matches(&source, "ses_4b8e2f1a9c3d7e", true).await.unwrap();
        let ids: Vec<_> = matches.iter().map(|r| r.handle.session.as_ref()).collect();
        assert!(ids.len() > 1, "{ids:?}");
        assert!(ids.iter().all(|id| id.starts_with("ses_4b8e2f1a9c3d7e")), "{ids:?}");

        let err = ambiguous_matches(&source, "ses_4b8e2f1a9c3d7e", false).await.unwrap_err();
        let err = err.to_string();
        assert!(
            err.starts_with(&format!("ses_4b8e2f1a9c3d7e names {} threads", ids.len())),
            "{err}"
        );
        assert!(ids.iter().all(|id| err.contains(id)), "{err}");

        for query in ["ses_4b8e2f1a9c3d7e6f", "7f3c9a12", "flaky"] {
            assert!(ambiguous_matches(&source, query, false).await.unwrap().is_empty(), "{query}");
        }
    }

    /// A subagent named by id stands for the session it works for, saying so; others are
    /// themselves. `agent-c9d0e1f2` works for a fork, which resumes like any session.
    #[rstest]
    #[case::subagent("agent-a1b2c3d4", "7f3c9a12-5be0-4d7e-9c41-0a8e2b6f4d10", true)]
    #[case::subagent_of_a_fork("agent-c9d0e1f2", "0c1d2e3f-8a9b-4c5d-9e0f-112233445566", true)]
    #[case::fork("0c1d2e3f", "0c1d2e3f-8a9b-4c5d-9e0f-112233445566", false)]
    #[tokio::test]
    async fn a_subagent_resumes_the_session_it_works_for(
        #[case] query: &str,
        #[case] target: &str,
        #[case] redirected: bool,
    ) {
        let source = FakeSource::new();
        let (row, note) = direct_target(&source, query).await.unwrap().unwrap();
        assert_eq!(row.handle.session.as_ref(), target);
        assert_eq!(note.is_some(), redirected, "{note:?}");
        if let Some(note) = note {
            assert!(note.starts_with(&format!("{query} is a subagent")), "{note}");
            assert!(note.contains(target), "{note}");
        }

        let resumer = FakeResumer::default();
        let (plan, status) =
            continue_plan(&source, &resumer, query, HarnessArg::Codex, None, fake::THIS_HOST_ID)
                .await
                .unwrap();
        assert_eq!(plan.args[1], format!("continued-{target}"));
        assert_eq!(status.contains("is a subagent"), redirected, "{status}");
    }

    /// Titles and ids are agent-supplied: the note for an ambiguous id shows each on one line,
    /// without the control characters that would let one move the cursor or retitle the
    /// terminal.
    #[rstest]
    #[tokio::test]
    async fn the_ambiguous_note_escapes_titles_and_ids() {
        use atuin_client::ai_session::HarnessKind;

        let hostile = "fix\nthe \x1b]0;pwned\x07flaky\r\ttest\u{9b}2J";
        let mut claude = fake::row(HarnessKind::ClaudeCode, "7aaabc31-1631", hostile);
        claude.updated_at = "2026-09-27T14:03:00Z".parse::<jiff::Timestamp>().unwrap();
        let mut pi = fake::row(HarnessKind::Pi, "7aaabc31-1631\x1b[2J", "plan");
        pi.updated_at = "2026-09-26T09:12:00Z".parse::<jiff::Timestamp>().unwrap();
        let note = ambiguous_note("7aaabc31", &[claude, pi], &TimeZone::UTC);
        assert!(!note.contains(|c: char| c.is_control() && c != '\n'), "{note:?}");
        assert_eq!(note.lines().count(), 3, "{note}");
        assert!(note.contains("  fix the ]0;pwnedflaky test2J  (7aaabc31-1631)"), "{note}");
        assert!(note.contains("  plan  (7aaabc31-1631^[[2J)"), "{note}");
        assert!(title_line(&"long ".repeat(40)).chars().count() <= TITLE_WIDTH + 1);
    }

    /// A plan whose id or directory carries control characters isn't printed (or handed to the
    /// widget) as it is; one without them is.
    #[rstest]
    #[case::plain("abc", true)]
    #[case::tab("abc\tdef", true)]
    #[case::escape("abc\x1b]0;pwned\x07", false)]
    #[case::newline("abc\nrm -rf ~", false)]
    fn control_characters_never_reach_the_terminal_in_a_command(
        #[case] id: &str,
        #[case] printable: bool,
    ) {
        let plan = ResumePlan {
            program: "claude".to_owned(),
            args: vec!["--resume".to_owned(), id.to_owned()],
            cwd: None,
            cwd_requirement: atuin_common::harnesstools::resume::CwdRequirement::Preferred,
            native_path: None,
        };
        match printable_line(&plan) {
            Ok(line) => {
                assert!(printable, "{line:?}");
                let id = quote::sh(id);
                assert_eq!(line, format!("claude --resume {id}"));
            }
            Err(err) => {
                assert!(!printable);
                let err = err.to_string();
                assert!(!err.contains(char::is_control), "{err:?}");
                assert!(err.contains("abc^"), "{err}");
            }
        }
    }

    /// `atuin threads resume <id> --in <harness>` continues the session the id names, and plans
    /// resuming the new session; a query that names no single session is an error.
    #[rstest]
    #[tokio::test]
    async fn continuing_by_id_plans_the_new_session() {
        let source = FakeSource::new();
        let resumer = FakeResumer::default();
        let (plan, status) = continue_plan(
            &source,
            &resumer,
            "7f3c9a12",
            HarnessArg::Codex,
            None,
            fake::THIS_HOST_ID,
        )
        .await
        .unwrap();
        assert_eq!(plan.program, "codex");
        assert_eq!(plan.args, ["resume", "continued-7f3c9a12-5be0-4d7e-9c41-0a8e2b6f4d10"]);
        assert_eq!(status, "continuing in Codex: 42 tool calls become notes");

        let err =
            continue_plan(&source, &resumer, "fix flaky", HarnessArg::Pi, None, fake::THIS_HOST_ID)
                .await
                .unwrap_err();
        assert!(err.to_string().contains("no single thread has the id"), "{err}");

        let cli = Cli::try_parse_from(["resume", "7f3c9a12", "--in", "opencode"]).unwrap();
        assert_eq!(cli.cmd.continue_in, Some(HarnessArg::Opencode));
        assert!(Cli::try_parse_from(["resume", "7f3c9a12", "--in", "cursor"]).is_err());
        assert!(Cli::try_parse_from(["resume", "7f3c9a12", "--in", "amp"]).is_err());
    }

    /// `--in` takes the harness names the listings show, and `claude` for `claude-code`.
    #[rstest]
    #[case::listed("claude-code")]
    #[case::synonym("claude")]
    fn in_takes_claude_code_by_both_names(#[case] name: &str) {
        let cli = Cli::try_parse_from(["resume", "7f3c9a12", "--in", name]).unwrap();
        assert_eq!(cli.cmd.continue_in, Some(HarnessArg::ClaudeCode));
    }

    /// An agent's error keeps its lines, each without control characters.
    #[rstest]
    fn errors_keep_their_lines() {
        let row = fake::row(HarnessKind::Opencode, "ses_1", "t");
        let why =
            NotResumable::Restore("opencode failed: ERROR\n  Unrecognized \x1b[2Jflag".into());
        let err = picker_on(row, why, None, false).unwrap_err().to_string();
        assert_eq!(
            err,
            "can't resume ses_1: restoring it from sync failed: opencode failed: ERROR\n  \
             Unrecognized ^[[2Jflag"
        );
    }

    /// `--in` continues a session that went on separately on several machines along the branch
    /// `--branch` names; without one, it continues nothing, listing the branches to name.
    #[rstest]
    #[case::by_host(Some("@00000002"), Ok("d"))]
    #[case::none_named(None, Err("it went 2 ways: name the branch to continue with `--branch`:"))]
    #[tokio::test]
    async fn continuing_by_id_follows_a_branch(
        #[case] branch: Option<&str>,
        #[case] want: Result<&str, &str>,
    ) {
        let (source, _) = branched().await;
        let resumer = FakeResumer::default();
        let here = fake::THIS_HOST_ID;
        let continued =
            continue_plan(&source, &resumer, "7f3c9a12", HarnessArg::Pi, branch, here).await;
        match want {
            Ok(head) => {
                continued.unwrap();
                assert_eq!(*resumer.continues.lock(), [Some(SourceId::from(head.to_owned()))]);
            }
            Err(why) => {
                let err = continued.unwrap_err().to_string();
                assert!(err.contains(why), "{err}");
                assert!(err.contains("\n  y  this machine · ") && err.contains("\n  d  @00000002"));
                assert!(resumer.continues.lock().is_empty());
            }
        }

        let cli = Cli::try_parse_from(["resume", "7f3c9a12", "--in", "pi", "--branch", "d"]);
        assert_eq!(cli.unwrap().cmd.branch.as_deref(), Some("d"));
    }

    /// `--in` the session's own agent resumes it, as without `--in`, saying so.
    #[rstest]
    #[tokio::test]
    async fn continuing_in_its_own_agent_resumes_it() {
        let source = FakeSource::new();
        let resumer = FakeResumer::default();
        let here = fake::THIS_HOST_ID;
        let (plan, status) =
            continue_plan(&source, &resumer, "7f3c9a12", HarnessArg::ClaudeCode, None, here)
                .await
                .unwrap();
        let row = direct_match(&source, "7f3c9a12").await.unwrap().unwrap();
        assert_eq!(plan, resumer.plan(&row).await.unwrap().plan);
        assert_eq!(status, "it's a Claude Code session already: resuming it");
        assert!(resumer.continues.lock().is_empty());
    }

    /// `atuin threads resume <id> --fork` forks the session the id names and plans resuming the fork,
    /// with `--print` too; it can't go with `--in`.
    #[rstest]
    #[tokio::test]
    async fn forking_by_id_plans_the_fork() {
        let source = FakeSource::new();
        let resumer = FakeResumer::default();
        let (plan, status) =
            fork_plan(&source, &resumer, "7f3c9a12", None, fake::THIS_HOST_ID).await.unwrap();
        let fork = "forked-7f3c9a12-5be0-4d7e-9c41-0a8e2b6f4d10";
        assert!(plan.args.iter().any(|a| a == fork), "{plan:?}");
        assert_eq!(status, "forked into a new Claude Code session");

        let err =
            fork_plan(&source, &resumer, "fix flaky", None, fake::THIS_HOST_ID).await.unwrap_err();
        assert!(err.to_string().contains("no single thread has the id"), "{err}");

        let cli = Cli::try_parse_from(["resume", "7f3c9a12", "--fork", "--print"]).unwrap();
        assert!(cli.cmd.fork);
        assert_eq!(cli.cmd.output(), Output::Print);
        assert!(Cli::try_parse_from(["resume", "7f3c9a12", "--fork", "--in", "pi"]).is_err());
    }

    /// The fake session `7f3c9a12…`, with sync holding two branches of it: this host's `a`-`b`-
    /// `x`-`y`, the newest, and another's `a`-`b`-`c`-`d`.
    async fn branched() -> (FakeSource, SessionRow) {
        let row = direct_match(&FakeSource::new(), "7f3c9a12").await.unwrap().unwrap();
        let rows = fake::synced_rows_of(&row.handle, true);
        (FakeSource::new().with_synced(&row.handle, rows), row)
    }

    /// `atuin threads resume <id>` catches the session's copy here up with sync first, saying what it
    /// wrote. A choice to make fails, saying why and naming the flags that make it; `--as-is`
    /// resumes the copy as it is, and `--branch` names no branch the session hasn't got.
    #[rstest]
    #[tokio::test]
    async fn resuming_by_id_catches_up_or_says_what_to_choose() {
        use crate::resume_tui::catchup::{Why, branches};

        let (source, row) = branched().await;
        let plan = FakeResumer::default().plan(&row).await.unwrap().plan;
        let status = "caught up: 2 messages from @00000002".to_owned();
        let ready = FakeResumer {
            catch_up: Some(CatchUp::Ready {
                plan: plan.clone(),
                status: Some(status.clone()),
            }),
            ..FakeResumer::default()
        };
        let here = fake::THIS_HOST_ID;
        let got = direct_plan(&source, &ready, &row, Direct::CatchUp, None, here).await.unwrap();
        assert_eq!(got, Ok((plan.clone(), Some(status))));

        let analysis = source.analyse(&row.handle).await.unwrap().unwrap();
        let copy = fake::local_tip(&["a", "b", "c", "d"], Some("d"));
        let held = FakeResumer {
            catch_up: Some(CatchUp::Choice(Box::new(Held {
                why: Why::Live,
                harness: HarnessKind::ClaudeCode,
                plan: plan.clone(),
                branches: branches(&analysis, Some(&copy), here),
                chosen: 0,
            }))),
            ..FakeResumer::default()
        };
        let err = direct_plan(&source, &held, &row, Direct::CatchUp, None, here).await.unwrap_err();
        let err = err.to_string();
        let id = row.handle.session.as_ref();
        let want = format!(
            "Claude Code is running this session here: `--as-is` resumes this copy as it is, \
             `atuin threads resume {id} --fork` forks it from this machine's branch; `--branch` \
             picks another:\n  y  this machine · "
        );
        assert!(err.starts_with(&want), "{err}");
        assert!(err.contains("\n  d  @00000002 · "), "{err}");

        let got = direct_plan(&source, &held, &row, Direct::AsIs, None, here).await.unwrap();
        assert_eq!(got, Ok((plan, None)), "as it is");
        let err = direct_plan(&source, &held, &row, Direct::CatchUp, Some("nope"), here)
            .await
            .unwrap_err();
        assert!(err.to_string().starts_with("--branch: no branch is \"nope\""), "{err}");
    }

    /// `--fork` forks a session that went on separately on several machines from its newest
    /// branch, or the one `--branch` names, from the rows on it.
    #[rstest]
    #[case::the_newest(None, &["a", "b", "x", "y"])]
    #[case::by_host(Some("@00000002"), &["a", "b", "c", "d"])]
    #[tokio::test]
    async fn forking_by_id_forks_from_a_branch(
        #[case] branch: Option<&str>,
        #[case] want: &[&str],
    ) {
        let (source, _) = branched().await;
        let resumer = FakeResumer::default();
        let here = fake::THIS_HOST_ID;
        fork_plan(&source, &resumer, "7f3c9a12", branch, here).await.unwrap();
        let rows = resumer.forks.lock()[0].rows.clone().unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r.source_id.as_str()).collect();
        assert_eq!(ids, want);
    }

    /// `--as-is`, `--switch` and `--branch` go with resuming (and `--branch` with `--fork` and
    /// `--switch`), not with each other or `--in`; `--print` still prints.
    #[rstest]
    #[case::switch(&["--switch", "--print"], true)]
    #[case::switch_to_a_branch(&["--switch", "--branch", "@00000002"], true)]
    #[case::switch_and_fork(&["--switch", "--fork"], false)]
    #[case::switch_and_in(&["--switch", "--in", "pi"], false)]
    #[case::switch_and_as_is(&["--switch", "--as-is"], false)]
    #[case::as_is(&["--as-is", "--print"], true)]
    #[case::branch(&["--branch", "@00000002"], true)]
    #[case::fork_from_a_branch(&["--fork", "--branch", "d", "--print"], true)]
    #[case::as_is_and_fork(&["--as-is", "--fork"], false)]
    #[case::as_is_and_branch(&["--as-is", "--branch", "d"], false)]
    #[case::branch_and_in(&["--branch", "d", "--in", "pi"], true)]
    fn catch_up_flags(#[case] flags: &[&str], #[case] ok: bool) {
        let args = ["resume", "7f3c9a12"].iter().chain(flags);
        let cli = Cli::try_parse_from(args);
        assert_eq!(cli.is_ok(), ok, "{flags:?}");
        if let Ok(cli) = cli {
            assert_eq!(cli.cmd.print, flags.contains(&"--print"));
            // Named first when the id names no single session, or the session can't resume.
            let named = ["--switch", "--branch", "--as-is"].into_iter().find(|f| flags.contains(f));
            assert_eq!(cli.cmd.single_session_flag(), named, "{flags:?}");
        }
    }

    /// `--switch` switches the copy here of the session an id names to the branch `--branch`
    /// names (else the only one it can), saying so; one that can't be switched is an error saying
    /// why. A choice catching up needs names `--switch` (with the branch it would take) where
    /// the copy can be switched.
    #[rstest]
    #[tokio::test]
    async fn switching_by_id_switches_the_copy_or_says_why_not() {
        use crate::resume_tui::catchup::{Why, branches};

        let (source, row) = branched().await;
        let here = fake::THIS_HOST_ID;
        let resumer = FakeResumer::default();
        let got = direct_plan(&source, &resumer, &row, Direct::Switch, Some("@00000002"), here)
            .await
            .unwrap()
            .unwrap();
        let said = format!(
            "switched to @00000002's branch: 4 messages (your copy is at {})",
            fake::SWITCHED_BACKUP
        );
        assert_eq!(got.1, Some(said));
        assert_eq!(*resumer.switches.lock(), [SourceId::from("d".to_owned())]);

        let fresh = FakeResumer::default();
        let refused = direct_plan(&source, &fresh, &row, Direct::Switch, None, here);
        let why = refused.await.unwrap().unwrap_err();
        assert_eq!(why, NotResumable::Switch("no head named".to_owned()));
        let err = picker_on(row.clone(), why, Some("--switch"), true).unwrap_err().to_string();
        assert!(err.starts_with("can't resume 7f3c9a12"), "{err}");
        assert!(err.contains("with `--switch`: switching it to another branch failed"), "{err}");

        let analysis = source.analyse(&row.handle).await.unwrap().unwrap();
        let copy = fake::local_tip(&["a", "b", "x", "y"], Some("y"));
        let mut branches = branches(&analysis, Some(&copy), here);
        branches[1].switch = true;
        let mut held = Held {
            why: Why::Diverged,
            harness: HarnessKind::ClaudeCode,
            plan: FakeResumer::default().plan(&row).await.unwrap().plan,
            branches,
            chosen: 0,
        };
        let note = choice_note(&row, &held, here);
        let id = row.handle.session.as_ref();
        let want = format!(
            ", `atuin threads resume {id} --switch` switches this copy to @00000002's branch"
        );
        assert!(note.contains(&want), "{note}");
        // Of several, `--switch` takes none: the newest is named.
        held.branches[0].switch = true;
        let note = choice_note(&row, &held, here);
        let want =
            format!(", `atuin threads resume {id} --switch --branch y` switches this copy to");
        assert!(note.contains(&want), "{note}");
        // With a branch named (`--branch`), the switch it offers is to that one, as the fork.
        held.chosen = 1;
        let note = choice_note(&row, &held, here);
        let want =
            format!(", `atuin threads resume {id} --switch --branch d` switches this copy to");
        assert!(note.contains(&want), "{note}");
        assert!(note.contains(&format!("`atuin threads resume {id} --fork --branch d`")), "{note}");
    }

    #[rstest]
    fn parses_flags() {
        let cli = Cli::try_parse_from([
            "resume",
            "--print",
            "--filter-mode",
            "branch",
            "--inline-height",
            "12",
            "fix",
            "flaky",
        ])
        .unwrap();
        assert!(cli.cmd.print);
        assert_eq!(cli.cmd.filter_mode, Some(AiSessionFilterMode::Branch));
        assert_eq!(cli.cmd.inline_height, Some(12));
        assert_eq!(cli.cmd.query(), "fix flaky");
        assert_eq!(cli.cmd.output(), Output::Print);

        let cli = Cli::try_parse_from(["resume", "--shell-widget"]).unwrap();
        assert_eq!(cli.cmd.output(), Output::Widget);
    }

    /// Says whether the daemon is rebuilding, as it was told.
    struct Rebuild(Option<Rebuilding>);

    #[async_trait::async_trait]
    impl RebuildProbe for Rebuild {
        async fn rebuilding(&self) -> Option<Rebuilding> {
            self.0
        }
    }

    /// Settings whose data, metadata, store, and daemon state live in `dir`.
    fn settings_in(dir: &std::path::Path) -> Settings {
        let mut settings = Settings::utc();
        let records = atuin_common::path::AbsPathBuf::new(dir.join("records.db")).unwrap();
        let meta = atuin_common::path::AbsPathBuf::new(dir.join("meta.db")).unwrap();
        settings.record_store_path = atuin_client::settings::DbLocation::File(records);
        settings.meta.db_path = atuin_client::settings::DbLocation::File(meta);
        settings.daemon.socket_path =
            atuin_common::path::AbsPathBuf::new(dir.join("daemon.sock")).ok();
        settings.daemon.pidfile_path =
            atuin_common::path::AbsPathBuf::new(dir.join("atuin-daemon.pid")).unwrap();
        settings.daemon.systemd_socket = false;
        settings.data_dir = atuin_common::path::AbsPathBuf::new(dir.to_owned()).unwrap();
        settings
    }

    #[rstest]
    #[case::idle(None, false)]
    #[case::rebuilding(Some(Rebuilding { progress: (1, 10) }), true)]
    #[tokio::test]
    async fn without_a_record_store_only_a_rebuild_may_bring_threads(
        #[case] rebuilding: Option<Rebuilding>,
        #[case] expected: bool,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings_in(dir.path());
        let found = has_anything_to_resume_with(&settings, &Rebuild(rebuilding)).await;
        assert_eq!(found, expected);
    }

    #[rstest]
    #[tokio::test]
    async fn a_record_store_that_cant_be_read_may_hold_threads() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings_in(dir.path());
        std::fs::write(settings.store_path(), "not a database").unwrap();
        assert!(has_anything_to_resume_with(&settings, &Rebuild(None)).await);
    }

    #[rstest]
    #[tokio::test]
    async fn run_with_threads_disabled_and_empty_store_db_suggests_setup() {
        use atuin_client::record::sqlite_store::SqliteStore;

        let dir = tempfile::tempdir().unwrap();
        let mut settings = settings_in(dir.path());
        settings.threads.enabled = false;
        let store = SqliteStore::new(settings.store_path(), std::time::Duration::from_secs(5))
            .await
            .unwrap();
        drop(store);

        let cmd = Cli::try_parse_from(["resume", "--print"]).unwrap().cmd;
        let err = run(cmd, settings).await.unwrap_err().to_string();
        assert_eq!(err, NO_THREADS_DISABLED_MSG);
    }

    enum RecordStoreFixture {
        EmptyMigrated,
        Uninitialized,
        OutdatedSchema,
    }

    #[rstest]
    #[case::empty_migrated(RecordStoreFixture::EmptyMigrated)]
    #[case::uninitialized(RecordStoreFixture::Uninitialized)]
    #[case::outdated_schema(RecordStoreFixture::OutdatedSchema)]
    #[tokio::test]
    async fn open_source_with_threads_disabled_suggests_setup_when_empty_or_unmigrated(
        #[case] fixture: RecordStoreFixture,
    ) {
        use atuin_client::record::sqlite_store::SqliteStore;
        use atuin_common::db::sqlite::{Access, Sqlite};

        let dir = tempfile::tempdir().unwrap();
        let mut settings = settings_in(dir.path());
        settings.threads.enabled = false;
        let store_path = settings.store_path();

        match fixture {
            RecordStoreFixture::EmptyMigrated => {
                let store =
                    SqliteStore::new(&store_path, std::time::Duration::from_secs(5)).await.unwrap();
                drop(store);
            }
            RecordStoreFixture::Uninitialized => {
                let db = Sqlite::builder(store_path.as_os_str())
                    .access(Access::PreferReadWrite)
                    .open()
                    .await
                    .unwrap();
                drop(db);
            }
            RecordStoreFixture::OutdatedSchema => {
                let db = Sqlite::builder(store_path.as_os_str())
                    .access(Access::PreferReadWrite)
                    .open()
                    .await
                    .unwrap();
                atuin_common::db::query("CREATE TABLE store (id TEXT PRIMARY KEY)")
                    .execute(db.pool())
                    .await
                    .unwrap();
                drop(db);
            }
        }

        let context = ResumeContext::default();
        let err = open_source(&settings, &context, &Rebuild(None))
            .await
            .err()
            .expect("opening without threads should bail")
            .to_string();
        assert_eq!(err, NO_THREADS_DISABLED_MSG);

        let rebuilding = Rebuild(Some(Rebuilding { progress: (1, 10) }));
        let during_rebuild = open_source(&settings, &context, &rebuilding).await;
        match fixture {
            RecordStoreFixture::EmptyMigrated => {
                assert!(during_rebuild.is_ok());
                // With threads enabled, an empty migrated record store opens for the picker.
                settings.threads.enabled = true;
                assert!(open_source(&settings, &context, &Rebuild(None)).await.is_ok());
            }
            RecordStoreFixture::Uninitialized | RecordStoreFixture::OutdatedSchema => {
                let rebuild_err = during_rebuild.err().unwrap().to_string();
                assert_ne!(rebuild_err, NO_THREADS_DISABLED_MSG);
            }
        }
    }
}
