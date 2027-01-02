//! Rendering tests: the picker drawn from the fake source into ratatui's `TestBackend`.

use std::sync::mpsc;

use atuin_client::settings::{KeymapMode, Settings, Style as UiStyle};
use atuin_client::theme::ThemeManager;
use atuin_client::tui::cursor::Cursor;
use atuin_common::os::clipboard::Clipboard;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use rstest::rstest;

use super::fake::{self, FakeResumer, FakeSource};
use super::rebuild::Rebuilding;
use super::resumer::Resumer;
use super::source::SessionSource;
use super::state::{Pane, State};

fn settings() -> Settings {
    let mut s = Settings::utc();
    // The built-in default is compact; most tests look at the full style.
    s.style = UiStyle::Auto;
    s.enter_accept = true;
    s.show_preview = true;
    s.max_preview_height = 4;
    // The fixtures are laid out around the workspace filter.
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Workspace);
    s
}

/// A picker state after its searches, previews and children have come back.
async fn loaded(settings: &Settings, query: &str, tab: usize) -> State {
    let source = FakeSource::new();
    let resumer = FakeResumer::default();
    let mut state = State::new(settings, fake::context(), "");
    state.now = Box::new(fake::now);
    state.clipboard = Clipboard::from_env().with_mock(|_| Ok(()));
    state.input = Cursor::from(query.to_owned());
    state.input.end();
    while let Some((generation, filter)) = state.next_search() {
        let rows = source.search(&filter).await.unwrap();
        state.apply_results(generation, rows);
    }
    for row in &state.results {
        state.previews.insert(row.handle.clone(), source.preview(&row.handle).await.unwrap());
        let children = source.children(&row.handle).await.unwrap();
        state.children.insert(row.handle.clone(), children);
        state.plans.insert(row.handle.clone(), resumer.plan(row).await);
        // No transcripts: the panes show the previews' parts, as for one that can't be read. A
        // test of the reader applies the transcripts it reads.
        state.unreadable.insert(row.handle.clone());
    }
    state.tab_index = tab;
    state
}

fn render(state: &mut State, settings: &Settings, width: u16, height: u16) -> Buffer {
    let mut themes = ThemeManager::builtin_only();
    let theme = themes.load_theme("default");
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| state.draw(f, settings, theme)).unwrap();
    terminal.backend().buffer().clone()
}

fn text(buf: &Buffer) -> String {
    let area = buf.area;
    (0..area.height)
        .map(|y| {
            let line: String =
                (0..area.width).map(|x| buf[(x, y)].symbol().to_owned()).collect::<String>();
            line.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The scope highlighted in the input's list of them (`all`, `repo`, …).
fn current_scope(buf: &Buffer) -> String {
    let area = buf.area;
    let y = (0..area.height)
        .find(|&y| {
            let line: String = (0..area.width).map(|x| buf[(x, y)].symbol().to_owned()).collect();
            line.contains("ctrl-r ") || line.contains(" › ")
        })
        .expect("the scopes are shown");
    (0..area.width)
        .filter(|&x| buf[(x, y)].modifier.contains(ratatui::style::Modifier::REVERSED))
        .map(|x| buf[(x, y)].symbol().to_owned())
        .collect::<String>()
        .trim()
        .to_owned()
}

async fn frame(settings: &Settings, query: &str, tab: usize, w: u16, h: u16) -> String {
    let mut state = loaded(settings, query, tab).await;
    text(&render(&mut state, settings, w, h))
}

#[rstest]
#[tokio::test]
async fn full_frame_has_history_search_chrome() {
    let out = frame(&settings(), "", 0, 100, 30).await;
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].contains(&format!("Atuin v{}", env!("CARGO_PKG_VERSION"))), "{out}");
    // What the keys do to the selected session: enter asks where, and ctrl-o (the only way into
    // Inspect) stays when there's no room for everything.
    assert!(
        lines[0].contains("enter resume… · tab edit command · ctrl-o inspect · esc exit"),
        "{out}"
    );
    assert!(lines[0].trim_end().ends_with("threads"), "{out}");
    // No tab row: the list's box opens right under the header.
    assert!(!lines[1].contains("Search"), "{out}");
    assert!(lines[1].trim_start().starts_with('╭'), "list block opens the box: {out}");
    // A placeholder in the empty query.
    assert!(out.contains("› search threads…"), "{out}");
    // The scopes beside the query, the one listed highlighted.
    assert!(out.contains("ctrl-r  all  repo  branch  dir  host"), "{out}");
    assert!(out.lines().last().unwrap().trim_start().starts_with('╰'), "{out}");
}

/// With nothing to list, the list says so, and how to find more; the pane says there's nothing
/// to read.
#[rstest]
#[tokio::test]
async fn no_results_say_so() {
    // The repo has sessions, just none matching: it stays the repo.
    let s = settings();
    let mut state = loaded(&s, "zzzqqq", 0).await;
    let out = text(&render(&mut state, &s, 140, 30));
    assert!(out.contains(r#"No threads match "zzzqqq" in this repo"#), "{out}");
    assert!(out.contains("ctrl-r to change the scope · ctrl-u to clear the search"), "{out}");
    assert!(out.contains("Nothing to read"), "{out}");

    // Every session: only clearing the search finds more.
    state.mode = atuin_client::settings::AiSessionFilterMode::Global;
    let out = text(&render(&mut state, &s, 140, 30));
    assert!(out.contains(r#"No threads match "zzzqqq""#), "{out}");
    assert!(!out.contains("ctrl-r to"), "{out}");
    // In vim's normal mode, `dd` clears.
    let mut vim = settings();
    vim.keymap_mode = KeymapMode::VimNormal;
    let mut state = loaded(&vim, "zzzqqq", 0).await;
    let out = text(&render(&mut state, &vim, 140, 30));
    assert!(out.contains("dd to clear the search"), "{out}");
}

/// At every height, either way up, scrolled anywhere: the selected title shows, a row's second
/// line never shows without its title over it, and two day headings never meet.
#[rstest]
#[tokio::test]
async fn the_list_never_cuts_a_row_or_doubles_a_heading(#[values(false, true)] invert: bool) {
    let mut s = settings();
    s.invert = invert;
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    for height in 5..=30u16 {
        let mut state = loaded(&s, "", 0).await;
        for step in 0..state.results.len() {
            state.list.selected = step;
            let out = text(&render(&mut state, &s, 100, height));
            let lines: Vec<&str> = out.lines().collect();
            // ` > `, or `G> ` (the scope's initial) in the ultracompact picker.
            assert!(lines.iter().any(|l| l.contains("> ")), "{height} {step}: {out}");
            let place = |l: &str| l.contains(" msgs") || l.contains(" msg ");
            let heading = |l: &str| l.contains(" ────");
            // A line with nothing on it but the box's sides.
            let blank = |l: &str| l.trim_matches(['│', '┃', ' ']).is_empty();
            for pair in lines.windows(2) {
                assert!(!(heading(pair[0]) && heading(pair[1])), "{height} {step}: {out}");
                assert!(!(heading(pair[0]) && place(pair[1])), "{height} {step}: {out}");
            }
            // Nor a heading with only a blank line between it and the next day's.
            for three in lines.windows(3) {
                let empty_day = heading(three[0]) && blank(three[1]) && heading(three[2]);
                assert!(!empty_day, "{height} {step}: {out}");
            }
        }
    }
}

/// Scrolled, the day of the sessions at the top stays in sight.
#[rstest]
#[tokio::test]
async fn the_top_day_stays_in_sight() {
    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let out = text(&render(&mut state, &s, 100, 12));
    // Compact at this height: the list's first line is right under the header.
    let first = out.lines().nth(1).unwrap();
    assert!(first.contains(" ───"), "{out}");
}

/// A row is two lines: the title, then when, the agent's badge, where the session ran and how
/// many messages it has. Newest first, they are grouped under a heading for each day.
#[rstest]
#[tokio::test]
async fn rows_show_the_title_then_the_agent_and_where() {
    let out = frame(&settings(), "", 0, 100, 30).await;
    let lines: Vec<&str> = out.lines().collect();
    // The newest session sits at the bottom (not inverted), selected, under today's heading.
    let at = lines.iter().position(|l| l.contains(" > ")).unwrap();
    let selected = lines[at];
    assert!(selected.contains(" > Add an interactive resume picker"), "{selected}");
    assert!(!selected.contains("142"), "the count is under the title: {selected}");
    // When, the agent, where and how many messages, under the title.
    assert!(lines[at + 1].contains("│   ● now · CC · atuin · ai-resume · 142 msgs"), "{out}");
    let heading = lines[..at].iter().rev().find(|l| l.contains(" ───")).unwrap();
    assert!(heading.contains("Today ──"), "{out}");
    // Times say only the time of day under their day's heading.
    assert!(out.contains("Yesterday ──") && out.contains("│   15:00 · PI · atuin · main"), "{out}");
    // No `+N` on the row.
    assert!(!selected.contains("+4") && !selected.contains("+1"), "{selected}");
    // Workspace hides the dotfiles and remote sessions.
    assert!(!out.contains("dotfiles"), "{out}");
    // Subagents are never listed.
    assert!(!out.contains("Explore: find"), "{out}");
}

/// Other hosts' sessions look like this host's: they resume by being restored from sync,
/// behind the scenes. Only the line saying where one ran names its host.
#[rstest]
#[tokio::test]
async fn other_hosts_rows_look_like_this_hosts() {
    let mut state = loaded(&settings(), "", 0).await;
    state.mode = atuin_client::settings::AiSessionFilterMode::Global;
    let source = FakeSource::new();
    let (generation, filter) = state.next_search().unwrap();
    state.apply_results(generation, source.search(&filter).await.unwrap());
    let buf = render(&mut state, &settings(), 100, 30);
    let out = text(&buf);
    let lines: Vec<&str> = out.lines().collect();
    let bisect = lines.iter().position(|l| l.contains("Bisect the aarch64")).unwrap();
    assert!(!lines[bisect].contains('@'), "no host on the title: {out}");
    assert!(lines[bisect + 1].contains("· @00000002"), "only where it ran: {out}");
    let (y, line) =
        out.lines().enumerate().find(|(_, l)| l.contains("Bisect the aarch64")).unwrap();
    let x = u16::try_from(line.find("Bisect").unwrap()).unwrap();
    let cell = &buf[(x, u16::try_from(y).unwrap())];
    assert!(!cell.modifier.contains(ratatui::style::Modifier::DIM), "remote rows aren't dimmed");

    let remote = state.results.iter().position(|r| r.host_id != fake::THIS_HOST_ID).unwrap();
    state.list.selected = remote;
    let out = text(&render(&mut state, &settings(), 100, 30));
    assert!(out.contains("atuin · main · @00000002"), "{out}");
    assert!(!out.contains("from sync"), "{out}");
}

/// The preview's first line says what forked off the session, in place of a line of text
/// (where it ran is under its title in the list); with no room for it, or nothing forked, the
/// text keeps the line.
#[rstest]
#[tokio::test]
async fn the_preview_says_what_forked_off_a_session() {
    let s = markdown_settings(4);
    let out = frame(&s, "", 0, 100, 30).await;
    let preview = section(&out, "1 fork", "╰");
    assert_eq!(preview.len(), 4, "{out}");
    assert_eq!(preview[0], "       1 fork", "{out}");
    assert!(preview[1].starts_with("first  "), "{out}");

    let out = frame(&markdown_settings(1), "", 0, 100, 30).await;
    assert!(!out.contains("1 fork"), "{out}");
    assert!(out.contains("first  "), "{out}");

    // Nothing grouped under it: no count.
    let out = frame(&s, "flaky", 0, 100, 30).await;
    let lines: Vec<&str> = out.lines().collect();
    let first = lines.iter().position(|l| l.contains("first  ")).expect(&out);
    assert!(lines[first - 2].contains('›'), "the input, then the text: {out}");
}

/// Inspecting another host's session says how it resumes, hinting that it comes from sync.
#[rstest]
#[tokio::test]
async fn inspect_says_a_remote_session_is_restored() {
    let mut s = settings();
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    let mut state = loaded(&s, "aarch64", 1).await;
    let out = text(&render(&mut state, &s, 120, 30));
    let line = out.lines().find(|l| l.contains("Resume     cd -- ")).unwrap();
    assert!(line.contains(" && claude --resume d4e6f8a0-2c3d-4e4f-8a7b-8c9d0e1f2a3b  from sync"));
    assert!(!out.contains("Restore"), "{out}");
}

#[rstest]
#[tokio::test]
async fn preview_shows_first_prompt_match_and_last_reply() {
    let out = frame(&settings(), "subagents", 0, 100, 30).await;
    assert!(out.contains("first  Build atuin ai resume: a picker"), "{out}");
    assert!(out.contains("match  …Group forks and subagents under their root session"), "{out}");
    assert!(out.contains("last   Grouping done Rows now fold forks and subagents"), "{out}");

    // A match inside the first prompt highlights it there instead of repeating it.
    let out = frame(&settings(), "flaky", 0, 100, 30).await;
    assert!(out.contains("first  record::sync::tests::sync_down is flaky on CI"), "{out}");
    assert!(!out.contains("match  "), "{out}");
    assert!(out.contains("last   It depends on wall-clock ordering"), "{out}");
}

#[rstest]
#[tokio::test]
async fn match_highlights_are_bold() {
    let mut state = loaded(&settings(), "flaky", 0).await;
    let buf = render(&mut state, &settings(), 100, 30);
    let out = text(&buf);
    let (y, line) = out.lines().enumerate().find(|(_, l)| l.contains("first  ")).unwrap();
    let y = u16::try_from(y).unwrap();
    let at =
        |needle: &str| u16::try_from(line[..line.find(needle).unwrap()].chars().count()).unwrap();
    assert!(buf[(at("flaky"), y)].modifier.contains(ratatui::style::Modifier::BOLD));
    assert!(!buf[(at("record"), y)].modifier.contains(ratatui::style::Modifier::BOLD));
}

#[rstest]
#[tokio::test]
async fn tokens_render_as_chips() {
    let token = "agent:codex";
    let mut state = loaded(&settings(), &format!("{token} flaky"), 0).await;
    let buf = render(&mut state, &settings(), 100, 30);
    let out = text(&buf);
    let (y, line) = out.lines().enumerate().find(|(_, l)| l.contains(token)).unwrap();
    let x = u16::try_from(line[..line.find(token).unwrap()].chars().count()).unwrap();
    let y = u16::try_from(y).unwrap();
    assert!(buf[(x, y)].modifier.contains(ratatui::style::Modifier::REVERSED));
    let plain = x + u16::try_from(token.len() + 1).unwrap();
    assert!(!buf[(plain, y)].modifier.contains(ratatui::style::Modifier::REVERSED));
    assert!(out.contains("Fix the flaky sync test"));
    assert!(!out.contains("Add an interactive"));
}

/// The frame's lines between the rows starting `from` and `to` (exclusive), borders stripped.
fn section(out: &str, from: &str, to: &str) -> Vec<String> {
    out.lines()
        .map(|l| {
            let l = l.trim_start();
            // The right border, or a scrollbar's track and thumb on it.
            l.strip_prefix('│')
                .unwrap_or(l)
                .trim_end()
                .trim_end_matches(['│', '┃'])
                .trim_end()
                .to_owned()
        })
        .skip_while(|l| !l.trim_start().starts_with(from))
        .take_while(|l| !l.trim_start().starts_with(to) || l.trim_start().starts_with(from))
        .collect()
}

fn markdown_settings(lines: u16) -> Settings {
    let mut s = settings();
    s.max_preview_height = lines;
    s.preview.strategy = atuin_client::settings::PreviewStrategy::Fixed;
    s
}

#[rstest]
#[tokio::test]
async fn the_detail_pane_and_inspect_render_markdown() {
    let out = frame(&settings(), "", 0, 150, 50).await;
    assert!(out.contains("│ • a preview pane with the first prompt and the last"), "{out}");
    assert!(out.contains("Harness     │ Forks │ Subagents"), "{out}");
    assert!(out.contains("────────────┼───────┼──────────"), "{out}");
    assert!(out.contains("Next up (see the design notes"), "{out}");
    assert!(out.contains("(https://docs.atuin.sh/ai/resume)):"), "{out}");
    assert!(out.contains("│ Tool calls and reasoning stay out of the preview."), "{out}");

    let out = frame(&settings(), "", 1, 100, 50).await;
    let conversation = section(&out, "First prompt", "<esc>");
    let joined = conversation.join("\n");
    assert!(joined.contains("\n • resume on enter, edit on tab"), "{joined}");
    assert!(joined.contains(" Last reply\n Grouping done"), "{joined}");
}

#[rstest]
#[tokio::test]
async fn inspect_tab_shows_metadata_command_and_children() {
    let out = frame(&settings(), "", 1, 100, 30).await;
    assert!(out.contains("Harness ID 7f3c9a12-5be0-4d7e-9c41-0a8e2b6f4d10  Claude Code"), "{out}");
    assert!(out.contains("Host       01900000000070008000000000000001  (this machine)"), "{out}");
    assert!(out.contains(
        "Resume     cd -- /home/ellie/src/atuin && claude --resume \
         7f3c9a12-5be0-4d7e-9c41-0a8e2b6f4d10"
    ));
    // The forks, never the subagents (three under the session, one under its fork).
    assert!(out.lines().any(|l| l.trim_matches(['│', ' ']) == "1 fork"), "{out}");
    assert!(out.contains("   └─ Add an interactive resume picker to atuin ai (fork)"), "{out}");
    assert!(!out.contains("subagent  ") && !out.contains("Explore:"), "{out}");
    assert!(!out.contains("Review the resume picker diff"), "{out}");
    assert!(out.lines().any(|l| l.trim_matches(['│', ' ']) == "Messages   142"), "{out}");
    // All the input, and what it was made of.
    assert!(
        out.contains(
            "Tokens     in 3.2M (327k uncached · 2.7M cache read · 170k cache write) · out 58k"
        ),
        "{out}"
    );
    assert!(!out.contains("Activity"), "no activity chart: {out}");
    // Its keys are in the header, which names it.
    let header = out.lines().next().unwrap();
    assert!(header.contains("Atuin · Inspect") && header.contains("esc back"), "{out}");
    assert!(!out.contains("<esc>"), "{out}");
}

#[rstest]
#[tokio::test]
async fn inspect_explains_unresumable_sessions() {
    let mut s = settings();
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    let mut state = loaded(&s, "theme preview", 1).await;
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.contains("not resumable: the session's directory is gone"), "{out}");
}

#[rstest]
#[tokio::test]
async fn compact_and_inline_heights() {
    let mut s = settings();
    // Auto style goes compact under 14 rows, like history search.
    let mut state = loaded(&s, "", 0).await;
    let buf = render(&mut state, &s, 80, 13);
    let out = text(&buf);
    assert!(!out.contains('╭'), "compact has no borders: {out}");
    assert_eq!(current_scope(&buf), "repo", "{out}");

    // 80x14 is still full.
    let out = frame(&s, "", 0, 80, 14).await;
    assert!(out.contains('╭'));

    s.style = UiStyle::Compact;
    let out = frame(&s, "", 0, 80, 14).await;
    assert!(!out.contains('╭'));
}

#[rstest]
#[tokio::test]
async fn invert_puts_the_input_on_top() {
    let mut s = settings();
    s.invert = true;
    let out = frame(&s, "", 0, 100, 30).await;
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[1].contains("ctrl-r "), "input first when inverted: {out}");
    // The newest is at the top, under today's heading, with where it ran under it.
    assert!(lines[3].contains("Today ──"), "{out}");
    assert!(lines[4].contains(" > ") && lines[4].contains("Add an interactive"), "{out}");
    assert!(lines[5].contains("now · CC · atuin"), "{out}");
    assert!(lines.last().unwrap().contains("esc exit"), "{out}");
}

#[rstest]
#[tokio::test]
async fn vim_normal_highlights_the_whole_row() {
    let mut s = settings();
    s.keymap_mode = KeymapMode::VimNormal;
    let mut state = loaded(&s, "", 0).await;
    let buf = render(&mut state, &s, 100, 30);
    let out = text(&buf);
    let y = out.lines().position(|l| l.contains(" > ")).unwrap();
    let cell = &buf[(10, u16::try_from(y).unwrap())];
    assert!(cell.modifier.contains(ratatui::style::Modifier::REVERSED));
}

#[rstest]
#[tokio::test]
async fn opens_on_every_session() {
    let mut ctx = fake::context();
    ctx.cwd = "/home/ellie/src/empty".into();
    ctx.git_root = Some("/home/ellie/src/empty".into());
    let source = FakeSource::new();
    let mut s = settings();
    s.threads.filter_mode = None;
    let mut state = State::new(&s, ctx, "");
    state.now = Box::new(fake::now);
    while let Some((generation, filter)) = state.next_search() {
        state.apply_results(generation, source.search(&filter).await.unwrap());
    }
    let buf = render(&mut state, &s, 100, 30);
    let out = text(&buf);
    assert_eq!(current_scope(&buf), "all", "{out}");
    assert!(out.contains("Bisect the aarch64"), "{out}");
}

#[rstest]
#[tokio::test]
async fn wide_terminals_split_the_list_and_a_detail_pane() {
    let out = frame(&settings(), "subagents", 0, 140, 30).await;
    let lines: Vec<&str> = out.lines().collect();
    // The divider joins the box's borders.
    assert!(lines[1].contains('┬'), "{out}");
    let selected = lines.iter().find(|l| l.contains(" > ")).unwrap();
    assert!(selected.contains('│'), "list and pane side by side: {selected}");
    assert!(out.contains("Claude Code · claude-opus-4-5"), "{out}");
    assert!(out.contains("First prompt"));
    assert!(out.contains("Match"));
    assert!(out.contains("Last reply"));
    // No preview strip under the input.
    assert!(!out.contains("first  "));

    // Narrower terminals keep the strip.
    let out = frame(&settings(), "", 0, 119, 30).await;
    assert!(out.contains("first  "));
}

/// The selected session's transcript, read.
async fn read_transcript(state: &mut State) {
    let handle = state.selected().unwrap().handle.clone();
    let transcript = FakeSource::new().transcript(&handle).await.unwrap();
    state.apply_transcript(handle, Ok(transcript));
}

#[rstest]
#[tokio::test]
async fn the_detail_pane_reads_the_whole_conversation_from_the_match() {
    let s = settings();
    let mut state = loaded(&s, "subagents", 0).await;
    read_transcript(&mut state).await;
    let out = text(&render(&mut state, &s, 140, 30));
    // The conversation in place of the preview's parts, opened at the prompt that matched.
    assert!(!out.contains("First prompt"), "{out}");
    let lines: Vec<&str> = out.lines().collect();
    let you = lines.iter().position(|l| l.contains("│ You ")).expect(&out);
    assert!(lines[you + 1].contains("Group forks and subagents"), "{out}");
    assert!(!out.contains("Build atuin ai resume"), "the start is above: {out}");
    assert!(out.contains("Claude Code   "), "the agent's heading: {out}");

    // Scrolled back up, it starts at the first prompt.
    let at = state.scrolls[Pane::Side as usize].offset;
    assert!(at > 0);
    state.scroll_pane(Pane::Side, -isize::try_from(at).unwrap());
    let out = text(&render(&mut state, &s, 140, 30));
    assert!(out.contains("Build atuin ai resume"), "{out}");

    // Typing alone doesn't move it: it follows the results on screen, whose match it shows.
    state.input = Cursor::from("subagents floods".to_owned());
    let out = text(&render(&mut state, &s, 140, 30));
    assert!(out.contains("Build atuin ai resume"), "{out}");
    // The new query's results open it at their match.
    let (generation, filter) = state.next_search().unwrap();
    state.apply_results(generation, FakeSource::new().search(&filter).await.unwrap());
    let out = text(&render(&mut state, &s, 140, 30));
    assert!(!out.contains("Build atuin ai resume"), "{out}");
}

/// Opening deep in a long session renders what's around the match, not everything before it;
/// scrolling up renders the rest as it comes into view, back to the start.
#[rstest]
#[tokio::test]
async fn a_long_session_opens_at_its_match_without_rendering_it_all() {
    use super::source::TranscriptBuilder;

    let s = settings();
    let mut state = loaded(&s, "subagents", 0).await;
    let mut t = TranscriptBuilder::default();
    for i in 0..3000u64 {
        t.at(i);
        if i % 2 == 0 {
            t.prompt(&format!("prompt number {i}"));
        } else {
            t.reply(&format!("reply number {i}"));
        }
    }
    t.at(2990);
    t.prompt("the one about subagents");
    let handle = state.selected().unwrap().handle.clone();
    state.results[0].matched_at = Some(2990);
    state.apply_transcript(handle, Ok(t.finish()));
    let out = text(&render(&mut state, &s, 140, 30));
    assert!(out.contains("the one about subagents"), "{out}");
    let rendered = state.readers[Pane::Side as usize].as_ref().unwrap().len();
    assert!(rendered < 300, "{rendered} lines rendered");

    // Each frame at the top renders a couple of screens more above it.
    let mut out = String::new();
    for _ in 0..1000 {
        state.scroll_pane(Pane::Side, -100_000);
        out = text(&render(&mut state, &s, 140, 30));
        if out.contains("prompt number 0\n") || out.contains("prompt number 0 ") {
            break;
        }
    }
    assert!(out.contains("prompt number 0"), "{out}");
}

#[rstest]
#[tokio::test]
async fn overflowing_lists_get_a_scrollbar() {
    let mut s = settings();
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    let mut state = loaded(&s, "", 0).await;
    let buf = render(&mut state, &s, 100, 14);
    let right: String = (0..14).map(|y| buf[(98, y)].symbol().to_owned()).collect();
    assert!(right.contains('┃'), "thumb on the right border: {right:?}");
}

#[rstest]
fn details_wait_while_the_selection_moves_fast() {
    use std::time::{Duration, Instant};

    use atuin_client::ai_session::HarnessKind;

    use super::{SETTLE, Settle};

    let handle = |id: &str| fake::row(HarnessKind::ClaudeCode, id, "t").handle;
    let mut settle = Settle::default();
    let t0 = Instant::now();
    // A single move asks at once.
    assert!(settle.ready(&handle("a"), t0));
    let t1 = t0 + SETTLE * 2;
    assert!(settle.ready(&handle("b"), t1));
    // Moving again straight away waits, and each further move pushes it back.
    let t2 = t1 + Duration::from_millis(10);
    assert!(!settle.ready(&handle("c"), t2));
    let t3 = t2 + Duration::from_millis(10);
    assert!(!settle.ready(&handle("d"), t3));
    assert_eq!(settle.due, Some(t3 + SETTLE));
    assert!(!settle.ready(&handle("d"), t3 + SETTLE / 2));
    // Once it settles, the session it stopped on is asked for.
    assert!(settle.ready(&handle("d"), t3 + SETTLE));
    assert_eq!(settle.due, None);
}

// --- continuing in another harness ---------------------------------------------------------------

fn press(state: &mut State, settings: &Settings, key: &str) -> super::state::InputAction {
    use atuin_client::tui::key::{KeyCodeValue, KeyInput, SingleKey};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let KeyInput::Single(SingleKey {
        code,
        ctrl,
        alt,
        shift,
        ..
    }) = KeyInput::parse(key).unwrap()
    else {
        panic!("one key: {key}");
    };
    let code = match code {
        KeyCodeValue::Char(c) => KeyCode::Char(c),
        KeyCodeValue::Enter => KeyCode::Enter,
        KeyCodeValue::Esc => KeyCode::Esc,
        KeyCodeValue::Tab => KeyCode::Tab,
        KeyCodeValue::Up => KeyCode::Up,
        KeyCodeValue::Down => KeyCode::Down,
        KeyCodeValue::PageUp => KeyCode::PageUp,
        KeyCodeValue::PageDown => KeyCode::PageDown,
        other => panic!("{other:?}"),
    };
    let mut modifiers = KeyModifiers::NONE;
    if ctrl {
        modifiers |= KeyModifiers::CONTROL;
    }
    if alt {
        modifiers |= KeyModifiers::ALT;
    }
    if shift {
        modifiers |= KeyModifiers::SHIFT;
    }
    state.handle_key_input(settings, &KeyEvent::new(code, modifiers))
}

/// What picking a line of the chooser opened on the selected session says.
fn picked(
    state: &State,
    target: Option<atuin_client::ai_session::HarnessKind>,
    action: super::state::Pending,
) -> super::state::InputAction {
    use super::chooser::Destination;

    let row = state.selected().unwrap().clone();
    let line = target.map_or(Destination::Original, Destination::Continue);
    super::state::InputAction::Pick(Box::new(super::state::Picked { row, line, action }))
}

fn chooser_settings() -> Settings {
    let mut s = settings();
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    s
}

/// The selected session's chooser, opened by `action`, with what continuing flattens read.
async fn with_chooser(settings: &Settings, query: &str, action: super::state::Pending) -> State {
    use atuin_common::harnesstools::continuation::Flattened;

    let mut state = loaded(settings, query, 0).await;
    // Idle: a session running here would have the fork selected.
    let at = state.list.selected;
    state.results[at].updated_at = fake::now() - jiff::SignedDuration::from_hours(24);
    state.results[at].active_at = fake::now() - jiff::SignedDuration::from_hours(24);
    let row = state.selected().unwrap().clone();
    let resumer = FakeResumer::default();
    state.plans.insert(row.handle.clone(), resumer.plan(&row).await);
    state.open_chooser(&row, resumer.continue_targets(&row), resumer.can_fork(&row), action);
    let flattened = Flattened {
        tool_calls: 42,
        tool_results: 42,
    };
    state.flattened.insert(row.handle, Ok(flattened));
    state
}

/// Opening the chooser under a session keeps its title where it was on screen, the box growing
/// down from it; closing it leaves it there too. Only the newest session, at the bottom with no
/// room below, has it come up.
#[rstest]
#[tokio::test]
async fn the_chooser_opens_down_from_the_title(#[values(false, true)] invert: bool) {
    use super::state::Pending;

    let mut s = settings();
    s.invert = invert;
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    let mut state = loaded(&s, "", 0).await;
    state.list.selected = 5;
    let row = state.selected().unwrap().clone();
    let at = |state: &mut State| {
        let out = text(&render(state, &s, 100, 40));
        let y = out.lines().position(|l| l.contains(&row.title.text)).expect(&out);
        (y, out)
    };
    let (before, _) = at(&mut state);
    let resumer = FakeResumer::default();
    state.plans.insert(row.handle.clone(), resumer.plan(&row).await);
    state.open_chooser(&row, resumer.continue_targets(&row), true, Pending::Resume);
    let (open, out) = at(&mut state);
    assert!(out.contains("Continue in"), "inline: {out}");
    assert_eq!(open, before, "{out}");
    state.chooser = None;
    let (closed, out) = at(&mut state);
    assert_eq!(closed, before, "{out}");
}

/// With the chooser open on the oldest session, the window runs past the list's end; growing
/// the terminal then draws the rest, not past it.
#[rstest]
#[tokio::test]
async fn growing_the_terminal_with_the_chooser_open_on_the_oldest(
    #[values(false, true)] invert: bool,
) {
    use super::state::Pending;

    let mut s = settings();
    s.invert = invert;
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    let mut state = loaded(&s, "", 0).await;
    state.list.selected = state.results.len() - 1;
    let row = state.selected().unwrap().clone();
    let resumer = FakeResumer::default();
    state.plans.insert(row.handle.clone(), resumer.plan(&row).await);
    state.open_chooser(&row, resumer.continue_targets(&row), true, Pending::Resume);
    for height in 18..=30 {
        let out = text(&render(&mut state, &s, 100, height));
        assert!(out.contains(&row.title.text), "{out}");
    }
}

/// A search narrowed by chips alone that matches nothing says so, and how to clear it.
#[rstest]
#[tokio::test]
async fn chips_alone_matching_nothing_say_so() {
    let mut s = settings();
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    let out = frame(&s, "b:no-such-branch ", 0, 100, 30).await;
    assert!(out.contains("No threads match the filters"), "{out}");
    assert!(out.contains("ctrl-u to clear the search"), "{out}");
}

/// The branch scope's own branch isn't a chip: nothing in the search to clear.
#[rstest]
#[tokio::test]
async fn an_empty_scope_has_no_search_to_clear() {
    let mut s = settings();
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Branch);
    let mut state = loaded(&s, "", 0).await;
    state.context.branch = Some("no-such-branch".to_owned());
    while let Some((generation, filter)) = state.next_search() {
        let rows = FakeSource::new().search(&filter).await.unwrap();
        state.apply_results(generation, rows);
    }
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.contains("No threads on this branch"), "{out}");
    assert!(!out.contains("to clear the search"), "{out}");
}

/// A query too long for the scopes beside it is cut short: the scope listed still shows.
#[rstest]
#[tokio::test]
async fn a_long_query_keeps_the_scope_in_sight() {
    let mut s = settings();
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    let query = "flaky ".repeat(30);
    let buf = render(&mut loaded(&s, &query, 0).await, &s, 100, 30);
    assert_eq!(current_scope(&buf), "all", "{}", text(&buf));
    assert!(text(&buf).contains("fl…"), "{}", text(&buf));
}

/// Resizing the reader keeps it at the entry it was showing, rendered again at the new width.
#[rstest]
#[tokio::test]
async fn resizing_keeps_the_reader_where_it_was() {
    let s = settings();
    let mut state = loaded(&s, "subagents", 0).await;
    read_transcript(&mut state).await;
    let out = text(&render(&mut state, &s, 140, 30));
    assert!(out.contains("Group forks and subagents"), "{out}");
    for width in [130, 160] {
        let out = text(&render(&mut state, &s, width, 30));
        assert!(out.contains("Group forks and subagents"), "{out}");
        assert!(!out.contains("Build atuin ai resume"), "the start is above: {out}");
    }
}

/// Passing over another session and back opens the reader at the match again, not at the top.
#[rstest]
#[tokio::test]
async fn coming_back_opens_the_reader_at_the_match_again() {
    let s = settings();
    let mut state = loaded(&s, "subagents", 0).await;
    read_transcript(&mut state).await;
    let at_match = |out: &str| {
        out.contains("Group forks and subagents") && !out.contains("Build atuin ai resume")
    };
    let out = text(&render(&mut state, &s, 140, 30));
    assert!(at_match(&out), "{out}");
    state.settling = true;
    state.list.selected = 1;
    let _ = render(&mut state, &s, 140, 30);
    state.list.selected = 0;
    let _ = render(&mut state, &s, 140, 30);
    state.settling = false;
    let out = text(&render(&mut state, &s, 140, 30));
    assert!(at_match(&out), "{out}");
}

/// A match the conversation's text doesn't hold (in a session grouped under it) shows over it.
#[rstest]
#[tokio::test]
async fn a_match_outside_the_conversation_shows_over_it() {
    let s = settings();
    let mut state = loaded(&s, "subagents", 0).await;
    read_transcript(&mut state).await;
    let out = text(&render(&mut state, &s, 140, 30));
    assert!(!out.contains("Match"), "the match is in the conversation: {out}");

    state.applied_query = "zebra".to_owned();
    state.results[0].matched = Some(super::source::Snippet {
        text: "a fork asked about the zebra crossing".to_owned(),
        highlights: vec![std::ops::Range { start: 23, end: 28 }],
    });
    let out = text(&render(&mut state, &s, 140, 30));
    assert!(out.contains("Match"), "{out}");
    assert!(out.contains("a fork asked about the zebra crossing"), "{out}");

    // It doesn't scroll, and leaves the conversation the rest: its end is still in reach. Short,
    // so it scrolls at all.
    for _ in 0..20 {
        state.scroll_pane(Pane::Side, 1000);
        let _ = render(&mut state, &s, 140, 20);
    }
    let scroll = &state.scrolls[Pane::Side as usize];
    assert!(!scroll.more && scroll.len > scroll.height, "{scroll:?}");
    assert_eq!(scroll.offset + scroll.height, scroll.len, "{scroll:?}");
    let reader = state.readers[Pane::Side as usize].as_ref().unwrap();
    let last = reader.last_text().trim().to_owned();
    assert!(!last.is_empty());
    let out = text(&render(&mut state, &s, 140, 20));
    assert!(out.contains("zebra crossing"), "{out}");
    assert!(out.contains(&last), "{last:?} in {out}");
}

/// The reader shows a spinner while its transcript is read, and while the selection is still
/// moving, then the conversation.
#[rstest]
#[tokio::test]
async fn the_reader_spins_until_the_transcript_is_read() {
    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let row = state.selected().unwrap().clone();
    state.unreadable.remove(&row.handle);
    state.spin_from = None;
    let out = text(&render(&mut state, &s, 150, 40));
    assert!(out.contains("… reading…"), "{out}");
    assert!(state.spinning);

    let transcript = FakeSource::new().transcript(&row.handle).await.unwrap();
    state.apply_transcript(row.handle.clone(), Ok(transcript));
    state.settling = true;
    assert!(text(&render(&mut state, &s, 150, 40)).contains("reading…"));
    state.settling = false;
    let out = text(&render(&mut state, &s, 150, 40));
    assert!(!out.contains("reading…"), "{out}");
    assert!(!state.spinning);
}

/// The header says what enter does to the chooser's selected line, and a paste never reaches the
/// query while the chooser is open.
#[rstest]
#[tokio::test]
async fn the_chooser_header_names_what_enter_picks() {
    use super::state::Pending;

    let s = settings();
    let mut state = with_chooser(&s, "", Pending::Resume).await;
    let header =
        |state: &mut State| text(&render(state, &s, 120, 30)).lines().next().unwrap().to_owned();
    assert!(header(&mut state).contains("enter resume · tab edit command · esc back"));
    press(&mut state, &s, "f");
    assert!(header(&mut state).contains("enter fork ·"), "{}", header(&mut state));
    press(&mut state, &s, "down");
    assert!(header(&mut state).contains("enter continue in Codex ·"), "{}", header(&mut state));

    let _ = state.handle_input(&s, &crossterm::event::Event::Paste("flaky".to_owned()));
    assert_eq!(state.input.as_str(), "", "the paste is the chooser's");
}

/// A list with no room to draw the chooser under its row (style "full" in a short terminal) shows
/// it as a popup instead of not at all.
#[rstest]
#[tokio::test]
async fn a_chooser_the_list_cant_hold_is_a_popup() {
    use super::state::Pending;

    let mut s = settings();
    s.style = UiStyle::Full;
    let mut state = with_chooser(&s, "", Pending::Resume).await;
    let out = text(&render(&mut state, &s, 100, 10));
    assert!(out.contains("Resume in"), "{out}");
    assert!(out.contains("1 Claude Code"), "{out}");
}

/// The scope listed shows even where all of them don't fit: alone, over the placeholder if it
/// must.
#[rstest]
#[tokio::test]
async fn the_scope_always_shows() {
    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    for width in [60u16, 48, 30] {
        let buf = render(&mut state, &s, width, 20);
        assert_eq!(current_scope(&buf), "repo", "{width}: {}", text(&buf));
    }
    // Beside a long query: just its name.
    state.input = Cursor::from("a query long enough to leave little room for anything".to_owned());
    let buf = render(&mut state, &s, 70, 20);
    let out = text(&buf);
    let input = out.lines().find(|l| l.contains("a query long")).expect(&out);
    assert!(input.trim_end_matches(['│', ' ']).ends_with("repo"), "{out}");
}

/// An untitled session says so in the pane beside the list and in Inspect, as in the list.
#[rstest]
#[tokio::test]
async fn untitled_shows_everywhere() {
    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    state.results[0].title.text = String::new();
    let out = text(&render(&mut state, &s, 140, 30));
    assert_eq!(out.matches("untitled").count(), 2, "the row and the pane: {out}");
    state.tab_index = 1;
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.contains("Title      untitled"), "{out}");
}

/// Enter on a session asks where to resume it: its own harness first and selected, then the
/// other harnesses installed here, under a rule, to continue it in. Enter picks the
/// selected line the way the key that opened it asked (resume), tab edits,
/// a digit picks its line, and nothing reaches the query while it's open.
#[rstest]
#[tokio::test]
async fn the_chooser_offers_the_original_first_then_the_others() {
    use atuin_client::ai_session::HarnessKind;

    use super::state::{InputAction, Pending};

    let s = settings();
    let mut state = with_chooser(&s, "", Pending::Resume).await;
    let out = text(&render(&mut state, &s, 100, 30));
    // It opens in the list, under the selected row, the two in a border that marks the row in
    // place of the indicator.
    let lines: Vec<&str> = out.lines().collect();
    let row = lines.iter().position(|l| l.contains("Add an interactive")).expect(&out);
    assert!(lines[row].contains("││  Add an interactive"), "no indicator: {out}");
    assert!(lines[row - 1].contains("│╭──"), "{out}");
    assert!(lines[row + 2].contains("││  > 1 Claude Code  resume"), "{out}");
    let pi = lines.iter().position(|l| l.contains("  5 Pi")).expect(&out);
    assert!(lines[pi + 1].contains("│╰──"), "{out}");
    assert!(!out.contains("╭ Resume in"), "no popup: {out}");
    assert!(out.contains("  2 Claude Code  fork: new session, same history"), "{out}");
    // The other agents under a titled rule.
    let lines: Vec<&str> = out.lines().collect();
    let codex = lines.iter().position(|l| l.contains("  3 Codex")).expect(&out);
    assert!(lines[codex - 1].contains("Continue in ────"), "{out}");
    assert!(lines[codex + 1].contains("  4 opencode"), "{out}");
    assert!(lines[codex + 2].contains("  5 Pi"), "{out}");
    assert!(!out.contains("tool calls"), "{out}");
    assert!(!out.contains("reasoning"), "{out}");
    // Its keys are in the header, not the popup.
    let header = out.lines().next().unwrap();
    assert!(header.contains("enter resume · tab edit command · esc back"), "{out}");
    assert!(!out.contains("<enter>"), "{out}");

    assert_eq!(press(&mut state, &s, "x"), InputAction::Continue);
    assert_eq!(press(&mut state, &s, "enter"), picked(&state, None, Pending::Resume));
    assert!(state.chooser.is_none());
    assert_eq!(state.input.as_str(), "", "no key reached the query");

    let mut state = with_chooser(&s, "", Pending::Resume).await;
    assert_eq!(press(&mut state, &s, "down"), InputAction::Continue);
    assert_eq!(press(&mut state, &s, "j"), InputAction::Continue);
    assert_eq!(press(&mut state, &s, "j"), InputAction::Continue);
    assert_eq!(press(&mut state, &s, "k"), InputAction::Continue);
    assert_eq!(
        press(&mut state, &s, "tab"),
        picked(&state, Some(HarnessKind::Codex), Pending::Edit)
    );

    let mut state = with_chooser(&s, "", Pending::Resume).await;
    assert_eq!(press(&mut state, &s, "9"), InputAction::Continue, "no ninth line");
    assert_eq!(press(&mut state, &s, "5"), picked(&state, Some(HarnessKind::Pi), Pending::Resume));

    let mut state = with_chooser(&s, "", Pending::Resume).await;
    assert_eq!(press(&mut state, &s, "esc"), InputAction::Continue);
    assert!(state.chooser.is_none(), "esc goes back to the list");
}

/// Opened with tab, the chooser edits whichever line is picked,
/// and says so.
#[rstest]
#[tokio::test]
async fn a_chooser_opened_to_edit_edits() {
    use atuin_client::ai_session::HarnessKind;

    use super::state::Pending;

    let s = settings();
    let mut state = with_chooser(&s, "", Pending::Edit).await;
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.lines().next().unwrap().contains("enter edit command · esc back"), "{out}");
    assert_eq!(press(&mut state, &s, "enter"), picked(&state, None, Pending::Edit));
    let mut state = with_chooser(&s, "", Pending::Edit).await;
    assert_eq!(press(&mut state, &s, "3"), picked(&state, Some(HarnessKind::Codex), Pending::Edit));
}

/// A session restored from sync says so only as a hint on its own harness's line.
#[rstest]
#[tokio::test]
async fn a_session_from_another_host_hints_it_comes_from_sync() {
    use super::state::Pending;

    let s = chooser_settings();
    let mut state = with_chooser(&s, "aarch64", Pending::Resume).await;
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.contains("> 1 Claude Code  resume, from sync"), "{out}");
    assert!(out.contains("Continue in ──"), "{out}");
    assert!(out.contains("  3 Codex"), "{out}");
}

/// A session its own harness can't resume here (a subagent, a deleted directory, a harness
/// that isn't installed) shows why, dimmed, and the first line that works is selected instead;
/// also once the plan saying so comes in after the chooser opened, unless the selection was
/// moved. Picking it anyway says why and stays open.
#[rstest]
#[tokio::test]
async fn an_original_that_cant_resume_is_dimmed_and_passed_over() {
    use atuin_client::ai_session::HarnessKind;
    use atuin_common::harnesstools::resume::ResumeError;

    use super::resumer::NotResumable;
    use super::state::{InputAction, Pending};

    let s = chooser_settings();
    let mut state = loaded(&s, "theme preview", 0).await;
    let row = state.selected().unwrap().clone();
    let why = state.original_unavailable(&row.handle).cloned().expect("its directory is gone");
    assert!(matches!(why, NotResumable::Harness(ResumeError::CwdMissing(_))), "{why:?}");
    let targets = FakeResumer::default().continue_targets(&row);
    state.open_chooser(&row, targets.clone(), false, Pending::Resume);
    let buf = render(&mut state, &s, 100, 30);
    let out = text(&buf);
    let (y, line) = out.lines().enumerate().find(|(_, l)| l.contains("1 Pi")).unwrap();
    assert!(line.contains("Pi           resume: the session's directory is gone"), "{out}");
    let x = u16::try_from(line[..line.find("Pi ").unwrap()].chars().count()).unwrap();
    let cell = &buf[(x, u16::try_from(y).unwrap())];
    assert!(cell.modifier.contains(ratatui::style::Modifier::DIM), "dimmed");
    assert!(out.contains("> 2 Claude Code"), "the first line that works is selected: {out}");

    assert_eq!(press(&mut state, &s, "1"), InputAction::Continue);
    let (status, _) = state.status.clone().unwrap();
    assert_eq!(status, "Pi can't resume it here: pick another line", "the line says why");
    assert!(state.chooser.is_some(), "stays open");

    // The plan comes in after the chooser opened: the selection moves off, unless it was moved.
    let plan = state.plans.remove(&row.handle).unwrap();
    for (moved, selected) in [(false, 1), (true, 0)] {
        state.open_chooser(&row, targets.clone(), false, Pending::Resume);
        assert_eq!(state.chooser.as_ref().unwrap().selected, 0);
        if moved {
            press(&mut state, &s, "down");
            press(&mut state, &s, "up");
        }
        state.plans.insert(row.handle.clone(), plan.clone());
        state.settle_chooser();
        assert_eq!(state.chooser.as_ref().unwrap().selected, selected, "moved: {moved}");
        state.plans.remove(&row.handle);
    }

    // A harness atuin can't continue from (one it doesn't know) has only its own line, saying
    // why.
    let mut unknown = fake::row(HarnessKind::Unknown, "u1", "t");
    unknown.host_id = fake::THIS_HOST_ID.to_owned();
    state.results = vec![unknown.clone()];
    state.list.selected = 0;
    state.plans.insert(unknown.handle.clone(), FakeResumer::default().plan(&unknown).await);
    state.open_chooser(
        &unknown,
        FakeResumer::default().continue_targets(&unknown),
        FakeResumer::default().can_fork(&unknown),
        Pending::Resume,
    );
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.contains("> 1 unknown  resume: atuin can't resume"), "{out}");
    assert!(!out.contains("fork:"), "atuin can't fork it either: {out}");
}

/// Forking sits right under the original: `f` selects it, its digit picks it, and enter, tab and
/// ctrl-y pick it as they pick any line.
#[rstest]
#[tokio::test]
async fn f_selects_the_fork_under_the_original() {
    use super::chooser::Destination;
    use super::state::{InputAction, Pending, Picked};

    let s = settings();
    let fork = |state: &State, action| {
        let row = state.selected().unwrap().clone();
        InputAction::Pick(Box::new(Picked {
            row,
            line: Destination::Fork(None),
            action,
        }))
    };
    for (key, action) in
        [("enter", Pending::Resume), ("tab", Pending::Edit), ("ctrl-y", Pending::Copy)]
    {
        let mut state = with_chooser(&s, "", Pending::Resume).await;
        assert_eq!(press(&mut state, &s, "f"), InputAction::Continue);
        let out = text(&render(&mut state, &s, 100, 30));
        assert!(out.contains("> 2 Claude Code  fork: new session, same history"), "{out}");
        assert_eq!(press(&mut state, &s, key), fork(&state, action), "{key}");
    }
    let mut state = with_chooser(&s, "", Pending::Edit).await;
    assert_eq!(press(&mut state, &s, "2"), fork(&state, Pending::Edit));
}

/// The fork is selected instead of the original when the original can't resume here, or looks to
/// be running here still (written to lately); not for a session running on another host, nor
/// for an idle one whose child (a fork or subagent) is what's running.
#[rstest]
#[case::cant_resume("theme preview", None, false, true)]
#[case::running_here("", Some(fake::THIS_HOST_ID), false, true)]
#[case::running_elsewhere("", Some("0190000000007000800000000000beef"), false, false)]
#[case::only_a_child_running_here("", Some(fake::THIS_HOST_ID), true, false)]
#[case::idle("", None, false, false)]
#[tokio::test]
async fn the_fork_is_preselected_over_an_original_that_shouldnt_resume(
    #[case] query: &str,
    #[case] live_on: Option<&str>,
    #[case] child_only: bool,
    #[case] fork: bool,
) {
    use super::state::Pending;

    let s = chooser_settings();
    let mut state = loaded(&s, query, 0).await;
    let mut row = state.selected().unwrap().clone();
    if let Some(host) = live_on {
        row.host_id = host.to_owned();
        // The group's newest message; the session's own is older when only a child ran.
        row.updated_at = fake::now();
        row.active_at = if child_only {
            fake::now() - jiff::SignedDuration::from_hours(24)
        } else {
            fake::now()
        };
    } else {
        row.updated_at = fake::now() - jiff::SignedDuration::from_hours(24);
        row.active_at = row.updated_at;
    }
    state.plans.insert(row.handle.clone(), FakeResumer::default().plan(&row).await);
    state.results[state.list.selected] = row.clone();
    let resumer = FakeResumer::default();
    state.open_chooser(&row, resumer.continue_targets(&row), true, Pending::Resume);
    assert_eq!(state.chooser.as_ref().unwrap().selected, usize::from(fork));
}

/// A session with no conversation to fork (what continuing it would flatten found none) has its
/// fork line dimmed: no key picks it, and the selection never rests on it, not even for a session
/// running here (which keeps the original: continuing it elsewhere would fail as well).
#[rstest]
#[tokio::test]
async fn a_session_with_nothing_to_fork_never_picks_the_fork(#[values(false, true)] empty: bool) {
    use atuin_common::harnesstools::continuation::NothingToContinue;

    use super::state::{InputAction, Pending};

    let s = settings();
    let chooser = async || {
        let mut state = with_chooser(&s, "", Pending::Resume).await;
        let handle = state.chooser.as_ref().unwrap().row.handle.clone();
        if empty {
            state.flattened.insert(handle, Err(NothingToContinue.to_string()));
        }
        state
    };
    let mut state = chooser().await;
    let mut row = state.chooser.as_ref().unwrap().row.clone();
    let out = text(&render(&mut state, &s, 100, 30));
    if empty {
        assert!(out.contains("  2 Claude Code  fork: the thread has no messages"), "{out}");
    } else {
        assert!(out.contains("  2 Claude Code  fork: new session, same history"), "{out}");
    }
    for keys in [&["2"][..], &["f", "enter"], &["f", "tab"], &["f", "ctrl-y"]] {
        let mut state = chooser().await;
        let picked = keys.iter().map(|k| press(&mut state, &s, k)).last().unwrap();
        assert_eq!(picked == InputAction::Continue, empty, "{keys:?}");
        if empty {
            let (status, _) = state.status.clone().unwrap();
            assert_eq!(status, "nothing to fork: pick another line", "{keys:?}");
            assert!(state.chooser.is_some(), "stays open");
        }
    }

    // Running here: the fork is preselected, unless there's nothing to fork.
    row.host_id = fake::THIS_HOST_ID.to_owned();
    row.active_at = fake::now();
    let at = state.list.selected;
    state.results[at] = row.clone();
    state.plans.insert(row.handle.clone(), FakeResumer::default().plan(&row).await);
    let targets = FakeResumer::default().continue_targets(&row);
    state.open_chooser(&row, targets.clone(), true, Pending::Resume);
    assert_eq!(state.chooser.as_ref().unwrap().selected, usize::from(!empty));
    // What it would flatten comes in after the fork was preselected: the selection moves back.
    if empty {
        let flattened = state.flattened.remove(&row.handle).unwrap();
        state.open_chooser(&row, targets, true, Pending::Resume);
        assert_eq!(state.chooser.as_ref().unwrap().selected, 1);
        state.flattened.insert(row.handle.clone(), flattened);
        state.settle_chooser();
        assert_eq!(state.chooser.as_ref().unwrap().selected, 0);
    }
}

/// ctrl-x (vim normal `F`, Inspect's `f`) opens the chooser with the fork selected, even with
/// `resume_chooser` off; enter in it then does what enter does.
#[rstest]
#[tokio::test]
async fn ctrl_x_opens_the_chooser_on_the_fork() {
    use std::sync::Arc;

    use super::state::{InputAction, Pending};
    use super::{ask_fork, worker};

    let mut s = settings();
    s.threads.resume_chooser = false;
    let resumer = Arc::new(FakeResumer::default());
    let (requests, _responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());
    let mut state = loaded(&s, "", 0).await;
    assert_eq!(press(&mut state, &s, "ctrl-x"), InputAction::Fork);
    ask_fork(&mut state, Pending::Resume, resumer.as_ref(), &requests);
    let chooser = state.chooser.as_ref().expect("the chooser opens");
    assert_eq!((chooser.selected, chooser.moved, chooser.action), (1, true, Pending::Resume));
}

/// A fork picked is written by the worker, then resumed; its status line says so. An answer for a
/// continuation is never taken for it.
#[rstest]
#[tokio::test]
async fn a_picked_fork_is_written_then_resumed() {
    use std::sync::Arc;

    use atuin_client::ai_session::HarnessKind;

    use super::chooser::Destination;
    use super::resumer::ForkFrom;
    use super::state::{Pending, Picked};
    use super::{Outcome, finish_continuation, finish_fork, pick, worker};

    let s = settings();
    let source = FakeSource::new();
    let resumer = Arc::new(FakeResumer::default());
    let (requests, _responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());
    let mut state = loaded(&s, "", 0).await;
    let row = state.selected().unwrap().clone();
    let picked = Picked {
        row: row.clone(),
        line: Destination::Fork(None),
        action: Pending::Resume,
    };
    assert_eq!(pick(&mut state, picked, resumer.as_ref(), &requests), None, "waits");
    let id = state.continued;
    assert!(state.continuing.as_ref().is_some_and(|c| c.kind == super::state::Writing::Fork));
    let continued = resumer.continue_in(&source, &row, HarnessKind::Codex, None).await;
    assert!(finish_continuation(&mut state, id, continued).is_none(), "not a continuation");

    let forked = resumer.fork(&source, &row, ForkFrom::default()).await;
    let (outcome, status) = finish_fork(&mut state, id, forked).unwrap();
    let fork = format!("forked-{}", row.handle.session);
    assert_eq!(status, "forked into a new Claude Code session");
    let Outcome::Resume(plan) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(plan.args.contains(&fork), "{plan:?}");
}

/// Enter asks where to resume only when there is a choice: with `resume_chooser = false`, or
/// nothing else installed, it resumes in the session's own harness straight away. When that
/// can't, the chooser opens anyway, saying why.
#[rstest]
#[tokio::test]
async fn the_chooser_opens_when_there_is_a_choice() {
    use std::sync::Arc;

    use super::state::Pending;
    use super::{Outcome, accept, finish_copy, worker};

    let mut s = settings();
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    let resumer = Arc::new(FakeResumer::default());
    let (requests, _responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());

    let mut state = loaded(&s, "", 0).await;
    let outcome = accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, true);
    assert_eq!(outcome, None);
    assert!(state.chooser.is_some());

    let mut state = loaded(&s, "", 0).await;
    let outcome = accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false);
    assert!(matches!(outcome, Some(Outcome::Resume(_))), "{outcome:?}");
    let mut state = loaded(&s, "", 0).await;
    let outcome = accept(&mut state, Pending::Edit, resumer.as_ref(), &requests, false);
    assert!(matches!(outcome, Some(Outcome::Edit(_))), "{outcome:?}");

    // ctrl-y copies the original's command; it never asks.
    let mut state = loaded(&s, "", 0).await;
    let (sender, copied) = mpsc::channel();
    state.clipboard =
        Clipboard::from_env().with_mock(move |text| Ok(sender.send(text.to_owned())?));
    let outcome = accept(&mut state, Pending::Copy, resumer.as_ref(), &requests, true);
    assert_eq!(outcome, None);
    finish_copy(&mut state).await;
    assert!(state.chooser.is_none());
    let (status, _) = state.status.as_ref().expect("says that it copied");
    assert_eq!(*status, format!("copied: {}", copied.try_recv().unwrap()));

    let mut state = loaded(&s, "theme preview", 0).await;
    let outcome = accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false);
    assert_eq!(outcome, None);
    let chooser = state.chooser.as_ref().expect("opens anyway");
    assert_eq!(chooser.selected, 1);
    // The dimmed line says why; the status line doesn't say it again.
    assert_eq!(state.status, None);
    let out = text(&render(&mut state, &s, 100, 30));
    assert_eq!(out.matches("the session's directory is gone").count(), 1, "{out}");
}

/// A session recorded on another machine is restored from sync (by the worker) only once it is
/// chosen, and then resumed from where it was written, saying so; ctrl-y copies
/// `atuin resume <id>`, which restores it when run, and writes nothing.
#[rstest]
#[tokio::test]
async fn a_session_from_another_machine_is_restored_first() {
    use std::sync::Arc;

    use super::state::{Pending, RESTORE};
    use super::worker::Response;
    use super::{Outcome, accept, apply_response, resume_line, worker};

    let mut s = settings();
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    let resumer = Arc::new(FakeResumer::default());
    let (requests, _responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());

    let mut state = loaded(&s, "aarch64 release build", 0).await;
    let row = state.selected().unwrap().clone();
    assert_ne!(row.host_id, fake::THIS_HOST_ID, "another machine's session");
    let resume = state.plans[&row.handle].clone().unwrap();
    assert!(resume.restore.is_some());
    assert_eq!(resume_line(&row, &resume), format!("atuin resume {}", row.atuin_id));

    let outcome = accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false);
    assert_eq!(outcome, None, "waits for the restore");
    assert!(state.requested.contains(&(row.handle.clone(), RESTORE)));
    assert!(state.status.as_ref().is_some_and(|(s, _)| s.starts_with("restoring from sync")));

    let restore = resume.restore.clone().unwrap();
    let plan = resumer.restore(&FakeSource::new(), &row, &restore).await;
    apply_response(&mut state, Response::Restored(row.handle.clone(), plan));
    // The restore's status waits with its plan, for whichever enter resumes it.
    assert_eq!(state.note, None);
    let outcome = accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false);
    let Some(Outcome::Resume(plan)) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(
        plan.native_path,
        Some(std::path::PathBuf::from(format!("/restored/{}.jsonl", row.handle.session)))
    );
    assert_eq!(state.note.as_deref(), Some("restored the thread from sync"));
}

/// An enter waiting on its session's plan, or on its restore from sync, and then an idle refresh
/// whose results no longer have the session (or the list moved under the selection): the answer,
/// when it comes, still resumes the session the enter was pressed on.
#[rstest]
#[case::plan("", true)]
#[case::restore("aarch64 release build", false)]
#[tokio::test]
async fn a_refresh_does_not_drop_a_waiting_resume(#[case] query: &str, #[case] here: bool) {
    use std::sync::Arc;

    use super::state::Pending;
    use super::worker::Response;
    use super::{Outcome, accept, respond, worker};

    let mut s = settings();
    s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    let resumer = Arc::new(FakeResumer::default());
    let (requests, _responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());
    let mut state = loaded(&s, query, 0).await;
    let row = state.selected().unwrap().clone();
    assert_eq!(row.host_id == fake::THIS_HOST_ID, here);
    let resume = state.plans.remove(&row.handle).expect("planned");
    if here {
        assert_eq!(accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false), None);
    } else {
        state.plans.insert(row.handle.clone(), resume.clone());
        let outcome = accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false);
        assert_eq!(outcome, None, "waits for the restore");
    }
    assert!(state.pending.is_some());

    // An idle refresh: the session is gone from the results.
    let (generation, filter) = state.refresh().unwrap();
    let mut rows = FakeSource::new().search(&filter).await.unwrap();
    rows.retain(|r| r.handle != row.handle);
    let results = Response::Results {
        generation,
        rows: Ok(rows),
    };
    assert_eq!(respond(&mut state, results, resumer.as_ref(), &requests), None);
    assert!(state.target().is_none_or(|r| r.handle != row.handle), "moved");

    let answer = if here {
        Response::Plan(row.handle.clone(), resume)
    } else {
        let restore = resume.unwrap().restore.unwrap();
        let plan = resumer.restore(&FakeSource::new(), &row, &restore).await;
        Response::Restored(row.handle.clone(), plan)
    };
    let outcome = respond(&mut state, answer, resumer.as_ref(), &requests);
    let Some(Outcome::Resume(plan)) = outcome else {
        panic!("{outcome:?}");
    };
    let id = row.handle.session.to_string();
    if here {
        assert!(plan.args.contains(&id), "{plan:?}");
    } else {
        let path = std::path::PathBuf::from(format!("/restored/{id}.jsonl"));
        assert_eq!(plan.native_path, Some(path), "resumed where it was restored");
    }
}

/// The user moving the selection off the session an enter waits on drops it; a list moving under
/// the selection, or a key that doesn't move it, doesn't.
#[rstest]
#[tokio::test]
async fn only_the_user_moving_away_drops_a_waiting_resume() {
    use super::moved_off_pending;
    use super::state::Pending;

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let row = state.selected().unwrap().clone();
    state.pending = Some((row, Pending::Resume));

    // The list moved under the selection (a refresh), then a key that doesn't move it.
    state.list.selected = 1;
    let before = state.target().map(|r| r.handle.clone());
    moved_off_pending(&mut state, before.as_ref());
    assert!(state.pending.is_some(), "the selection didn't move");

    // Moving back onto it keeps it too.
    state.list.selected = 0;
    moved_off_pending(&mut state, before.as_ref());
    assert!(state.pending.is_some(), "back on the session");

    // Moving off it drops it.
    let before = state.target().map(|r| r.handle.clone());
    press(&mut state, &s, "up");
    assert_ne!(state.target().map(|r| r.handle.clone()), before, "moved");
    moved_off_pending(&mut state, before.as_ref());
    assert_eq!(state.pending, None);
}

/// A key event for `c`, with `modifiers`.
fn key_event(c: char, modifiers: crossterm::event::KeyModifiers) -> crossterm::event::Event {
    use crossterm::event::{Event, KeyCode, KeyEvent};

    Event::Key(KeyEvent::new(KeyCode::Char(c), modifiers))
}

/// An enter waiting on its session's plan, then the user changing the search (typing, or ctrl-r
/// for the next mode) before it comes: new results may select another session, so the enter is
/// dropped with its status line, and the plan, when it comes, doesn't end the picker.
#[rstest]
#[case::typing('x', crossterm::event::KeyModifiers::NONE)]
#[case::mode('r', crossterm::event::KeyModifiers::CONTROL)]
#[tokio::test]
async fn changing_the_search_drops_a_waiting_resume(
    #[case] c: char,
    #[case] modifiers: crossterm::event::KeyModifiers,
) {
    use std::sync::Arc;

    use super::state::Pending;
    use super::worker::Response;
    use super::{accept, handle_input, respond, worker};

    let s = settings();
    let resumer = Arc::new(FakeResumer::default());
    let (requests, _responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());
    let mut state = loaded(&s, "", 0).await;
    let row = state.selected().unwrap().clone();
    let plan = state.plans.remove(&row.handle).expect("planned");
    assert_eq!(accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false), None);
    assert!(state.pending.is_some(), "waits on the plan");
    assert!(state.status.is_some(), "says so");

    let searched = state.filter();
    handle_input(&mut state, &s, &key_event(c, modifiers), &requests);
    assert_ne!(state.filter(), searched, "the search changed");
    assert_eq!(state.target().map(|r| &r.handle), Some(&row.handle), "the selection didn't");
    assert_eq!(state.pending, None);
    assert_eq!(state.status, None);

    let late =
        respond(&mut state, Response::Plan(row.handle.clone(), plan), resumer.as_ref(), &requests);
    assert_eq!(late, None, "the plan finishes nothing");
}

/// A continuation being written, then the user typing a character: it is superseded with its
/// status line, and its answer, when it comes, doesn't end the picker.
#[rstest]
#[tokio::test]
async fn changing_the_search_drops_a_continuation() {
    use std::sync::Arc;

    use atuin_client::ai_session::HarnessKind;

    use super::chooser::Destination;
    use super::state::{Pending, Picked};
    use super::{finish_continuation, handle_input, pick, worker};

    let s = settings();
    let resumer = Arc::new(FakeResumer::default());
    let (requests, _responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());
    let mut state = loaded(&s, "", 0).await;
    let row = state.selected().unwrap().clone();
    let picked = Picked {
        row: row.clone(),
        line: Destination::Continue(HarnessKind::Codex),
        action: Pending::Resume,
    };
    assert_eq!(pick(&mut state, picked, resumer.as_ref(), &requests), None);
    let id = state.continued;
    assert!(state.continuing.is_some(), "being written");
    assert!(state.status.is_some(), "says so");

    let none = crossterm::event::KeyModifiers::NONE;
    handle_input(&mut state, &s, &key_event('x', none), &requests);
    assert!(state.continuing.is_none());
    assert_eq!(state.status, None);

    let continued = resumer.continue_in(&FakeSource::new(), &row, HarnessKind::Codex, None).await;
    assert_eq!(finish_continuation(&mut state, id, continued), None, "ignored");
}

/// A key that changes neither the search nor the selection keeps a waiting resume.
#[rstest]
#[tokio::test]
async fn a_key_that_does_not_search_keeps_a_waiting_resume() {
    use std::sync::Arc;

    use super::state::Pending;
    use super::{accept, handle_input, worker};

    let s = settings();
    let resumer = Arc::new(FakeResumer::default());
    let (requests, _responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());
    let mut state = loaded(&s, "", 0).await;
    let row = state.selected().unwrap().clone();
    state.plans.remove(&row.handle);
    assert_eq!(accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false), None);

    // ctrl-a moves the input's cursor to the start: the search is the same.
    let ctrl = crossterm::event::KeyModifiers::CONTROL;
    handle_input(&mut state, &s, &key_event('a', ctrl), &requests);
    assert!(state.pending.is_some());
    assert!(state.status.is_some());
}

/// A [`FakeResumer`] whose restores wait for a permit, so the worker stays busy with one.
struct GatedRestores {
    inner: FakeResumer,
    gate: tokio::sync::Semaphore,
    started: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl Resumer for GatedRestores {
    async fn plan(
        &self,
        session: &super::source::SessionRow,
    ) -> Result<super::resumer::Resume, super::resumer::NotResumable> {
        self.inner.plan(session).await
    }

    async fn restore(
        &self,
        source: &dyn SessionSource,
        session: &super::source::SessionRow,
        restore: &super::resumer::Restore,
    ) -> Result<super::resumer::Restored, super::resumer::NotResumable> {
        self.started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.gate.acquire().await.unwrap().forget();
        self.inner.restore(source, session, restore).await
    }
}

/// Rows `0..n` of a loaded picker as if recorded on another machine, planned as restores.
async fn from_another_machine(state: &mut State, resumer: &GatedRestores, n: usize) {
    assert!(state.results.len() >= n);
    for i in 0..n {
        state.results[i].host_id = "another-host".to_owned();
        let row = state.results[i].clone();
        state.plans.insert(row.handle.clone(), resumer.plan(&row).await);
    }
}

fn gated() -> std::sync::Arc<GatedRestores> {
    std::sync::Arc::new(GatedRestores {
        inner: FakeResumer::default(),
        gate: tokio::sync::Semaphore::new(0),
        started: std::sync::atomic::AtomicUsize::new(0),
    })
}

/// An enter on a session from another machine while the worker is busy restoring one, then on a
/// third, then on the second again: the second's restore, dropped for the third's before it
/// started, is asked for again, runs, and the picker resumes it rather than waiting forever.
#[rstest]
#[tokio::test]
async fn a_restore_dropped_for_another_sessions_is_asked_for_again() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::state::Pending;
    use super::worker::Response;
    use super::{Outcome, accept, respond, worker};

    let s = settings();
    let resumer = gated();
    let (requests, mut responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());

    let mut state = loaded(&s, "", 0).await;
    // Three sessions (busy, B and C) as if recorded on another machine.
    from_another_machine(&mut state, &resumer, 3).await;
    let handle = |state: &State, i: usize| state.results[i].handle.clone();
    let enter = |state: &mut State, i: usize| {
        state.list.selected = i;
        assert_eq!(state.target().unwrap().handle, state.results[i].handle);
        assert_eq!(
            accept(state, Pending::Resume, resumer.as_ref(), &requests, false),
            None,
            "waits for the restore"
        );
    };

    // The worker starts restoring the first, and is busy with it.
    enter(&mut state, 0);
    while resumer.started.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    // Then B, then C, then B again.
    enter(&mut state, 1);
    enter(&mut state, 2);
    enter(&mut state, 1);
    resumer.gate.add_permits(10);

    let mut restored = Vec::new();
    let mut abandoned = Vec::new();
    let outcome = loop {
        let next = tokio::time::timeout(Duration::from_secs(10), responses.recv());
        let response = next.await.expect("the picker is stuck").expect("the worker stopped");
        match &response {
            Response::Restored(session, plan) => {
                assert!(plan.is_ok(), "{plan:?}");
                restored.push(session.clone());
            }
            Response::Abandoned(session) => abandoned.push(session.clone()),
            other => panic!("unexpected {other:?}"),
        }
        if let Some(outcome) = respond(&mut state, response, resumer.as_ref(), &requests) {
            break outcome;
        }
    };
    let Outcome::Resume(plan) = outcome else {
        panic!("{outcome:?}");
    };
    let b = handle(&state, 1);
    let id = b.session.to_string();
    assert_eq!(plan.native_path, Some(std::path::PathBuf::from(format!("/restored/{id}.jsonl"))));
    assert_eq!(abandoned, vec![b.clone()]);
    // B's, asked for again once dropped, runs after C's.
    assert_eq!(restored, vec![handle(&state, 0), handle(&state, 2), b]);
}

/// Enters on B and then C while the worker is busy restoring another session: B's restore, not
/// started when C's was asked for, never runs (nothing is written for a session the user left),
/// and the picker hears that it was dropped.
#[rstest]
#[tokio::test]
async fn an_abandoned_restore_does_not_run() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::state::{Pending, RESTORE};
    use super::worker::Response;
    use super::{accept, respond, worker};

    let s = settings();
    let resumer = gated();
    let (requests, mut responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());

    let mut state = loaded(&s, "", 0).await;
    from_another_machine(&mut state, &resumer, 3).await;
    let handle = |state: &State, i: usize| state.results[i].handle.clone();
    for i in 0..3 {
        state.list.selected = i;
        assert_eq!(accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false), None);
        while resumer.started.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    }
    resumer.gate.add_permits(10);

    let c = ("restored", handle(&state, 2));
    let mut answered = Vec::new();
    while !answered.contains(&c) {
        let next = tokio::time::timeout(Duration::from_secs(10), responses.recv());
        let response = next.await.expect("C's restore never came").expect("the worker stopped");
        answered.push(match &response {
            Response::Restored(session, _) => ("restored", session.clone()),
            Response::Abandoned(session) => ("abandoned", session.clone()),
            other => panic!("unexpected {other:?}"),
        });
        let _ = respond(&mut state, response, resumer.as_ref(), &requests);
    }
    assert_eq!(answered, vec![
        ("restored", handle(&state, 0)),
        ("abandoned", handle(&state, 1)),
        ("restored", handle(&state, 2)),
    ]);
    assert_eq!(resumer.started.load(Ordering::SeqCst), 2, "B's restore never ran");
    assert!(!state.requested.contains(&(handle(&state, 1), RESTORE)));
}

/// A continuation written out ends the picker the way its key asked, leaving the status line
/// that says what was flattened; one that failed keeps the picker open, saying why.
#[rstest]
#[tokio::test]
async fn a_written_continuation_resumes_or_edits_its_new_session() {
    use std::sync::Arc;

    use atuin_client::ai_session::HarnessKind;

    use super::resumer::NotResumable;
    use super::state::Pending;
    use super::{Outcome, finish_continuation, start_continuation, worker};

    let settings = settings();
    let mut state = loaded(&settings, "", 1).await;
    let row = state.selected().unwrap().clone();
    let source = FakeSource::new();
    let resumer = FakeResumer::default();
    let (requests, _responses) =
        worker::spawn(Arc::new(FakeSource::new()), Arc::new(FakeResumer::default()));

    for (action, run) in [(Pending::Resume, true), (Pending::Edit, false)] {
        start_continuation(&mut state, row.clone(), HarnessKind::Codex, action, &requests);
        let id = state.continued;
        let continued = resumer.continue_in(&source, &row, HarnessKind::Codex, None).await;
        let (outcome, status) = finish_continuation(&mut state, id, continued).unwrap();
        assert_eq!(status, "continuing in Codex: 42 tool calls become notes");
        let plan = match (outcome, run) {
            (Outcome::Resume(plan), true) | (Outcome::Edit(plan), false) => plan,
            (other, _) => panic!("{other:?}"),
        };
        assert_eq!(plan.program, "codex");
        let id = format!("continued-{}", row.handle.session);
        assert_eq!(plan.args, ["resume", id.as_str()]);
    }

    start_continuation(&mut state, row.clone(), HarnessKind::Pi, Pending::Resume, &requests);
    let id = state.continued;
    let failed = Err(NotResumable::NotInstalled("pi".to_owned()));
    assert!(finish_continuation(&mut state, id, failed).is_none());
    let (status, _) = state.status.clone().unwrap();
    assert_eq!(status, "can't continue in Pi: `pi` isn't installed here (not found in PATH)");
    // An answer for a continuation nobody is waiting on changes nothing.
    let stray = Err(NotResumable::Unsupported("x"));
    assert!(finish_continuation(&mut state, id, stray).is_none());
}

/// The chooser reopened on the same session while a continuation is still being written, and
/// another line picked (another harness, or to edit instead): the first continuation's answer
/// is not taken for the newer pick's, which alone finishes the picker, the way it asked.
#[rstest]
#[tokio::test]
async fn a_superseded_continuation_is_not_taken_for_the_newer_one() {
    use std::sync::Arc;

    use atuin_client::ai_session::HarnessKind;

    use super::state::Pending;
    use super::{Outcome, finish_continuation, start_continuation, worker};

    let settings = settings();
    let mut state = loaded(&settings, "", 1).await;
    let row = state.selected().unwrap().clone();
    let source = FakeSource::new();
    let resumer = FakeResumer::default();
    let (requests, _responses) =
        worker::spawn(Arc::new(FakeSource::new()), Arc::new(FakeResumer::default()));

    // Resume in Codex, then (before that's written) edit it in Pi instead.
    start_continuation(&mut state, row.clone(), HarnessKind::Codex, Pending::Resume, &requests);
    let first = state.continued;
    start_continuation(&mut state, row.clone(), HarnessKind::Pi, Pending::Edit, &requests);
    let second = state.continued;
    assert_ne!(first, second);

    let codex = resumer.continue_in(&source, &row, HarnessKind::Codex, None).await;
    assert!(finish_continuation(&mut state, first, codex).is_none(), "the first answer");
    assert!(state.continuing.is_some(), "still waiting on the newer pick");

    let pi = resumer.continue_in(&source, &row, HarnessKind::Pi, None).await;
    let (outcome, _) = finish_continuation(&mut state, second, pi).unwrap();
    let Outcome::Edit(plan) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(plan.program, "pi");
}

/// An enter waiting on the original's plan, then a continuation or fork picked before it comes:
/// the plan, when it comes, doesn't end the picker with the original's command; the new session
/// does.
#[rstest]
#[tokio::test]
async fn a_continuation_picked_supersedes_a_waiting_original(#[values(false, true)] fork: bool) {
    use std::sync::Arc;

    use atuin_client::ai_session::HarnessKind;

    use super::chooser::Destination;
    use super::resumer::ForkFrom;
    use super::state::{Pending, Picked};
    use super::worker::Response;
    use super::{Outcome, accept, finish_continuation, finish_fork, pick, respond, worker};

    let s = settings();
    let resumer = Arc::new(FakeResumer::default());
    let (requests, _responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());
    let mut state = loaded(&s, "", 0).await;
    let row = state.selected().unwrap().clone();
    let plan = state.plans.remove(&row.handle).expect("planned");

    assert_eq!(accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false), None);
    assert!(state.pending.is_some(), "waits on the plan");
    let picked = Picked {
        row: row.clone(),
        line: if fork {
            Destination::Fork(None)
        } else {
            Destination::Continue(HarnessKind::Codex)
        },
        action: Pending::Resume,
    };
    assert_eq!(pick(&mut state, picked, resumer.as_ref(), &requests), None);
    let id = state.continued;

    let late =
        respond(&mut state, Response::Plan(row.handle.clone(), plan), resumer.as_ref(), &requests);
    assert_eq!(late, None, "the original's plan finishes nothing");
    let source = FakeSource::new();
    let (outcome, _) = if fork {
        let forked = resumer.fork(&source, &row, ForkFrom::default()).await;
        finish_fork(&mut state, id, forked).unwrap()
    } else {
        let continued = resumer.continue_in(&source, &row, HarnessKind::Codex, None).await;
        finish_continuation(&mut state, id, continued).unwrap()
    };
    let Outcome::Resume(plan) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(
        plan.program,
        if fork {
            "claude"
        } else {
            "codex"
        }
    );
}

/// A continuation or fork being written, then the original chosen instead (its line in the
/// chooser, or an enter on the session) while its plan is still coming: the new session's answer
/// is ignored, and the original's plan ends the picker.
#[rstest]
#[case::by_its_line(false, false)]
#[case::by_enter_over_a_fork(true, true)]
#[tokio::test]
async fn an_original_chosen_supersedes_a_continuation(#[case] by_enter: bool, #[case] fork: bool) {
    use std::sync::Arc;

    use atuin_client::ai_session::HarnessKind;

    use super::chooser::Destination;
    use super::resumer::ForkFrom;
    use super::state::{Pending, Picked};
    use super::worker::Response;
    use super::{Outcome, accept, finish_continuation, finish_fork, pick, respond, worker};

    let s = settings();
    let resumer = Arc::new(FakeResumer::default());
    let (requests, _responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());
    let mut state = loaded(&s, "", 0).await;
    let row = state.selected().unwrap().clone();
    let plan = state.plans.remove(&row.handle).expect("planned");

    let picked = |line| Picked {
        row: row.clone(),
        line,
        action: Pending::Resume,
    };
    let first = if fork {
        Destination::Fork(None)
    } else {
        Destination::Continue(HarnessKind::Codex)
    };
    assert_eq!(pick(&mut state, picked(first), resumer.as_ref(), &requests), None);
    let id = state.continued;
    let original = if by_enter {
        accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false)
    } else {
        pick(&mut state, picked(Destination::Original), resumer.as_ref(), &requests)
    };
    assert_eq!(original, None, "waits on the plan");

    let source = FakeSource::new();
    if fork {
        let forked = resumer.fork(&source, &row, ForkFrom::default()).await;
        assert_eq!(finish_fork(&mut state, id, forked), None, "ignored");
    } else {
        let continued = resumer.continue_in(&source, &row, HarnessKind::Codex, None).await;
        assert_eq!(finish_continuation(&mut state, id, continued), None, "ignored");
    }
    let outcome =
        respond(&mut state, Response::Plan(row.handle.clone(), plan), resumer.as_ref(), &requests);
    let Some(Outcome::Resume(plan)) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(plan.program, "claude");
}

/// An idle refresh while the chooser is open can move the list's selection (the session the
/// chooser opened on dropped from the results): picking a line still acts on the session the
/// chooser opened on, not the row selected now.
#[rstest]
#[tokio::test]
async fn a_pick_acts_on_the_session_the_chooser_opened_on() {
    use std::sync::Arc;

    use atuin_client::ai_session::HarnessKind;

    use super::state::{InputAction, Pending};
    use super::worker::Response;
    use super::{Outcome, pick, worker};

    let s = settings();
    let resumer = Arc::new(FakeResumer::default());
    let (requests, mut responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());

    for line in ["enter", "3"] {
        let mut state = with_chooser(&s, "", Pending::Resume).await;
        let chosen = state.selected().unwrap().clone();
        // The refresh drops it, and the selection lands on another session.
        state.results.retain(|r| r.handle != chosen.handle);
        state.list.selected = 0;
        let other = state.target().unwrap().clone();
        assert_ne!(other.handle, chosen.handle);

        let InputAction::Pick(picked) = press(&mut state, &s, line) else {
            panic!("{line} picks a line");
        };
        assert_eq!(picked.row.handle, chosen.handle, "{line}");
        let outcome = pick(&mut state, *picked, resumer.as_ref(), &requests);
        let plan = if line == "enter" {
            let Some(Outcome::Resume(plan)) = outcome else {
                panic!("{outcome:?}");
            };
            plan
        } else {
            assert!(outcome.is_none(), "continuing waits on the worker");
            let next = tokio::time::timeout(std::time::Duration::from_secs(10), responses.recv());
            let Some(Response::Continued(id, Ok(continued))) = next.await.unwrap() else {
                panic!("expected the continuation");
            };
            assert_eq!(id, state.continued);
            assert_eq!(continued.target, HarnessKind::Codex);
            continued.plan
        };
        let args = plan.args.join(" ");
        assert!(args.contains(chosen.handle.session.as_ref()), "{line}: {args}");
        assert!(!args.contains(other.handle.session.as_ref()), "{line}: {args}");
    }
}

/// A session continued in another harness shows under the one it continues as a fork saying
/// where it went on.
#[rstest]
fn a_continuation_in_the_tree_says_where_it_went_on() {
    use atuin_client::ai_session::HarnessKind;

    use super::source::Relation;

    let root = fake::row(HarnessKind::ClaudeCode, "root", "fix the flaky test");
    let mut child = fake::row(HarnessKind::Codex, "0199aaaa", "fix the flaky test");
    child.parent = Some(root.handle.clone());
    child.relation = Relation::Fork;
    let mut themes = ThemeManager::builtin_only();
    let theme = themes.load_theme("default");
    let lines = super::panel::tree_lines(
        &root.handle,
        &[child],
        fake::now(),
        &jiff::tz::TimeZone::UTC,
        90,
        theme,
    );
    let line: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(line.contains("continued in Codex · fix the flaky test"), "{line}");
}

/// The picker's host id is compared with the rows' in their (simple) form, however it was
/// given: a hyphenated one would make every session of this host look like another host's.
#[rstest]
#[case::hyphenated("01a0e0e0-9cdc-763b-9734-7b45cb98e831")]
#[case::simple("01a0e0e09cdc763b97347b45cb98e831")]
#[case::upper("01A0E0E0-9CDC-763B-9734-7B45CB98E831")]
fn host_ids_compare_in_one_form(#[case] id: &str) {
    assert_eq!(super::simple_host_id(id), "01a0e0e09cdc763b97347b45cb98e831");
    assert_eq!(super::simple_host_id("not-a-uuid"), "not-a-uuid");
}

// --- the UX pass ---------------------------------------------------------------------------------

/// `n` forks under the selected session.
fn many_children(state: &mut State, n: usize) {
    use atuin_client::ai_session::HarnessKind;

    use super::source::Relation;

    let root = state.selected().unwrap().handle.clone();
    let children = (0..n)
        .map(|i| {
            let mut child = fake::row(HarnessKind::ClaudeCode, &format!("fork-{i:02}"), "t");
            child.title = super::source::Snippet::plain(format!("Fork number {i}"));
            child.parent = Some(root.clone());
            child.relation = Relation::Fork;
            child
        })
        .collect();
    state.children.insert(root, children);
}

/// Inspect shows a few forks and says how many more, leaving the room to the conversation;
/// `c` expands them into a list the arrows move in (not between sessions), and esc collapses it.
#[rstest]
#[tokio::test]
async fn inspect_collapses_a_long_children_list() {
    let s = settings();
    let mut state = loaded(&s, "", 1).await;
    many_children(&mut state, 17);
    let out = text(&render(&mut state, &s, 100, 34));
    assert!(out.contains(" 17 forks"), "{out}");
    assert!(out.contains("Fork number 2"), "{out}");
    assert!(!out.contains("Fork number 3"), "{out}");
    assert!(out.contains("   … and 14 more (c to expand)"), "{out}");
    assert!(out.contains("First prompt") && out.contains("Last reply"), "{out}");

    let selected = state.list.selected;
    press(&mut state, &s, "c");
    let out = text(&render(&mut state, &s, 100, 34));
    assert!(out.contains("17 forks  1–"), "a scroll position: {out}");
    let header = out.lines().next().unwrap();
    assert!(header.contains("↑/↓ move · c/esc collapse"), "esc collapses first: {out}");
    assert!(!header.contains("esc back"), "{out}");
    for _ in 0..16 {
        press(&mut state, &s, "down");
    }
    assert_eq!(state.list.selected, selected, "the arrows stay in the list");
    let buf = render(&mut state, &s, 100, 34);
    let out = text(&buf);
    assert!(out.contains("Fork number 16"), "scrolled to the cursor: {out}");
    let reversed = |needle: &str| {
        let (y, line) = out.lines().enumerate().find(|(_, l)| l.contains(needle)).unwrap();
        let x = line[..line.find(needle).unwrap()].chars().count();
        buf[(u16::try_from(x).unwrap(), u16::try_from(y).unwrap())]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    };
    assert!(reversed("Fork number 16"), "the cursor's row: {out}");
    assert!(!reversed("Fork number 15"), "{out}");
    assert!(out.contains("of 17"), "{out}");

    press(&mut state, &s, "esc");
    assert_eq!(state.tab_index, 1, "esc collapses first");
    assert!(state.expanded_children().is_none());
    press(&mut state, &s, "up");
    assert_ne!(state.list.selected, selected, "collapsed, the arrows move between sessions");
    press(&mut state, &s, "esc");
    assert_eq!(state.tab_index, 0);
}

/// With the forks expanded in Inspect, enter, tab and ctrl-y act on the fork highlighted (in the
/// tree's order, not the order the forks were read in), not on the session inspected.
#[rstest]
#[tokio::test]
async fn enter_and_tab_in_the_expanded_forks_resume_the_fork() {
    use std::sync::Arc;

    use super::state::{InputAction, Pending};
    use super::{Outcome, accept, worker};

    let s = settings();
    let resumer = Arc::new(FakeResumer::default());
    let (requests, _responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());
    let mut state = loaded(&s, "", 1).await;
    let root = state.selected().unwrap().clone();
    many_children(&mut state, 2);
    // fork-00 forked from fork-01, so the tree lists fork-01 first, and fork-00 under it.
    let children = state.children.get_mut(&root.handle).unwrap();
    children[0].parent = Some(children[1].handle.clone());
    for child in state.children[&root.handle].clone() {
        state.plans.insert(child.handle.clone(), resumer.plan(&child).await);
    }
    let resumes =
        |state: &mut State, action| match accept(state, action, resumer.as_ref(), &requests, false)
        {
            Some(Outcome::Resume(plan) | Outcome::Edit(plan)) => plan.args.join(" "),
            other => panic!("{other:?}"),
        };

    assert_eq!(state.target(), Some(&root), "collapsed, it's the session inspected");
    assert!(resumes(&mut state, Pending::Resume).contains(root.handle.session.as_ref()));

    press(&mut state, &s, "c");
    assert_eq!(state.target().unwrap().handle.session.as_ref(), "fork-01");
    press(&mut state, &s, "down");
    assert_eq!(state.target().unwrap().handle.session.as_ref(), "fork-00");
    assert_eq!(press(&mut state, &s, "enter"), InputAction::Resume);
    assert!(resumes(&mut state, Pending::Resume).ends_with("fork-00"));
    assert_eq!(press(&mut state, &s, "tab"), InputAction::ReturnCommand);
    assert!(resumes(&mut state, Pending::Edit).ends_with("fork-00"));
    assert_eq!(state.selected(), Some(&root), "the selection stays on the session inspected");

    press(&mut state, &s, "esc");
    assert_eq!(state.target(), Some(&root));
}

/// Rows never overflow and the selected title keeps its room, at every width, in the modes that
/// show the most and the least; the split layout included.
#[rstest]
#[tokio::test]
async fn rows_fit_every_width(#[values(false, true)] global: bool) {
    let mut s = settings();
    if global {
        s.threads.filter_mode = Some(atuin_client::settings::AiSessionFilterMode::Global);
    }
    let mut state = loaded(&s, "", 0).await;
    let title = state.selected().unwrap().title.text.clone();
    for width in 60..=200u16 {
        let out = text(&render(&mut state, &s, width, 30));
        let selected = out.lines().find(|l| l.contains(" > ")).unwrap();
        // The list's part of the row, before the divider of a split layout.
        let row = selected.trim_start_matches([' ', '│']).split('│').next().unwrap();
        let shown = title.chars().take(27).collect::<String>();
        assert!(row.contains(&shown), "{width}: {row:?}");
        if global {
            // Another host's row is no different.
            let remote = out.lines().find(|l| l.contains("Bisect the aarch64")).unwrap();
            assert!(!remote.contains("@00000002"), "{width}: {remote}");
        }
    }
}

/// The header says when the search stopped at its limit.
#[rstest]
#[tokio::test]
async fn a_capped_list_says_so() {
    use atuin_client::ai_session::HarnessKind;

    use super::state::SEARCH_LIMIT;

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    state.results =
        (0..SEARCH_LIMIT).map(|i| fake::row(HarnessKind::Codex, &format!("s{i}"), "t")).collect();
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.lines().next().unwrap().ends_with("500+ threads"), "{out}");
}

/// A session used in the last [`LIVE_SECS`](super::state::LIVE_SECS) says so, and what resuming
/// it does if it's still open, without claiming it is; the fork is selected instead.
#[rstest]
#[tokio::test]
async fn the_chooser_says_a_session_was_recently_used() {
    use super::state::Pending;

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let row = state.selected().unwrap().clone();
    let resumer = FakeResumer::default();
    state.open_chooser(&row, resumer.continue_targets(&row), true, Pending::Resume);
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.contains("  1 Claude Code  resume · recently used — forks if open"), "{out}");
    assert!(out.contains("> 2 Claude Code  fork: new session, same history"), "{out}");
    press(&mut state, &s, "up");
    assert_eq!(press(&mut state, &s, "enter"), picked(&state, None, Pending::Resume));

    // Not once it has stopped.
    let mut state = with_chooser(&s, "flaky", Pending::Resume).await;
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.contains("> 1 Codex        resume "), "{out}");
    assert!(!out.contains("recently used"), "{out}");
}

/// The detail pane counts the forks (not the subagents). Tokens are left to Inspect.
#[rstest]
#[tokio::test]
async fn the_detail_pane_counts_the_forks() {
    let out = frame(&settings(), "", 0, 150, 40).await;
    assert!(out.contains("142 messages · 1 fork · started"), "{out}");
    // No activity chart.
    assert!(!out.contains("over 3h") && !out.contains('█'), "{out}");
    assert!(!out.contains("tokens"), "{out}");
    // This host goes without saying.
    assert!(!out.contains("@wintermute"), "{out}");
}

// --- scrolling the preview, and keeping it steady -------------------------------------------------

fn wheel(state: &mut State, settings: &Settings, down: bool, column: u16, row: u16) {
    use crossterm::event::{Event, KeyModifiers, MouseEvent, MouseEventKind};
    let kind = if down {
        MouseEventKind::ScrollDown
    } else {
        MouseEventKind::ScrollUp
    };
    let event = Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
    let _ = state.handle_input(settings, &event);
}

/// The strip's lines (from the selected session's fork count), borders and scrollbar stripped.
fn strip(out: &str) -> String {
    section(out, "1 fork", "╰").join("\n")
}

/// At the top the strip is the overview (each part a line or two); scrolled, it is the parts in
/// full, one after another, with a scrollbar, down to the end of the last reply and no further.
#[rstest]
#[tokio::test]
async fn the_strip_scrolls_through_the_parts_in_full() {
    use super::state::Pane;

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let top = text(&render(&mut state, &s, 100, 30));
    assert!(strip(&top).contains("first  Build atuin ai resume"), "{top}");
    assert!(strip(&top).contains("last   Grouping done"), "{top}");
    assert!(top.contains('┃'), "a scrollbar, the text being longer: {top}");

    state.scroll_pane(Pane::Strip, 3);
    let out = text(&render(&mut state, &s, 100, 30));
    let scrolled = strip(&out);
    assert!(scrolled.contains("• resume on enter, edit on tab"), "{scrolled}");
    assert!(!scrolled.contains("first  Build"), "{scrolled}");
    // The metadata line stays put.
    assert!(out.contains("│       1 fork"), "{out}");

    state.scroll_pane(Pane::Strip, 10_000);
    let out = text(&render(&mut state, &s, 100, 30));
    let end = strip(&out);
    assert!(end.contains("Tool calls and reasoning stay out of the preview."), "{end}");
    let scroll = &state.scrolls[Pane::Strip as usize];
    assert!(!scroll.more);
    assert_eq!(scroll.offset, scroll.len - scroll.height, "clamped to the end");

    // Another session starts at the top.
    state.list.selected = 1;
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.contains("first  "), "{out}");
    state.list.selected = 0;
    let out = text(&render(&mut state, &s, 100, 30));
    assert_eq!(strip(&out), strip(&top));
}

/// The wheel scrolls the preview it is over, and moves the selection over the list. The mouse
/// reports screen rows, which an inline viewport's panes are drawn at.
#[rstest]
#[case::fullscreen(0)]
#[case::inline(12)]
#[tokio::test]
async fn the_wheel_scrolls_the_pane_under_it(#[case] origin: u16) {
    use ratatui::backend::Backend as _;
    use ratatui::{TerminalOptions, Viewport};

    use super::state::Pane;

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let mut themes = ThemeManager::builtin_only();
    let theme = themes.load_theme("default");
    let mut backend = TestBackend::new(100, 42);
    backend.set_cursor_position((0, origin)).unwrap();
    let viewport = if origin == 0 {
        Viewport::Fullscreen
    } else {
        Viewport::Inline(30)
    };
    let mut terminal = Terminal::with_options(backend, TerminalOptions { viewport }).unwrap();
    let mut draw = |state: &mut State| {
        terminal.draw(|f| state.draw(f, &s, theme)).unwrap();
    };
    draw(&mut state);

    let area = state.scrolls[Pane::Strip as usize].area.unwrap();
    assert!(area.y >= origin, "{area:?}");
    wheel(&mut state, &s, true, area.x + 5, area.y + 1);
    assert_eq!(state.scrolls[Pane::Strip as usize].offset, super::state::WHEEL_LINES);
    assert_eq!(state.list.selected, 0, "the selection stays");
    draw(&mut state);
    wheel(&mut state, &s, false, area.x + 5, area.bottom() - 1);
    assert_eq!(state.scrolls[Pane::Strip as usize].offset, 0);

    // Over the list (a few rows above the strip): the selection moves up, as it looks.
    wheel(&mut state, &s, false, area.x + 5, area.y - 4);
    assert_eq!(state.list.selected, 1);
    wheel(&mut state, &s, true, area.x + 5, area.y - 4);
    assert_eq!(state.list.selected, 0);
    // The row above the viewport is the shell's, not the picker's.
    if origin > 0 {
        let above = state.scrolls[Pane::Strip as usize].area.unwrap().y - origin;
        assert!(above > 0);
    }
}

/// The keys scroll whichever preview is showing: the strip, the pane beside the list, or
/// Inspect's conversation (whose fields stay put).
#[rstest]
#[case::strip(0, 100, "│       1 fork")]
#[case::side(0, 150, "Claude Code · claude-opus-4-5")]
#[case::inspect(1, 100, "Harness ID 7f3c9a12")]
#[tokio::test]
async fn the_keys_scroll_the_preview_showing(
    #[case] tab: usize,
    #[case] width: u16,
    #[case] fixed: &str,
) {
    let s = settings();
    let mut state = loaded(&s, "", tab).await;
    let top = text(&render(&mut state, &s, width, 30));
    let _ = press(&mut state, &s, "shift-down");
    let _ = press(&mut state, &s, "alt-down");
    let _ = press(&mut state, &s, "shift-pagedown");
    let out = text(&render(&mut state, &s, width, 30));
    assert_ne!(out, top);
    assert!(out.contains(fixed), "{out}");
    assert!(!out.contains("First prompt") || tab == 0, "scrolled past its heading: {out}");
    assert_eq!(state.list.selected, 0, "the selection stays");
    let _ = press(&mut state, &s, "shift-pageup");
    let _ = press(&mut state, &s, "alt-up");
    let _ = press(&mut state, &s, "shift-up");
    let _ = press(&mut state, &s, "shift-up");
    assert_eq!(text(&render(&mut state, &s, width, 30)), top);
}

/// Moving to a session whose preview isn't read yet keeps showing the last one (not an empty
/// preview, which also shrank the strip and moved the list) until it is, or [`HOLD`] passes.
///
/// [`HOLD`]: super::state::HOLD
#[rstest]
#[tokio::test]
async fn the_preview_never_blanks_between_selections() {
    use std::time::{Duration, Instant};

    use super::state::HOLD;

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let before = text(&render(&mut state, &s, 100, 30));
    state.preview_drawn(Instant::now());
    let input_row = |out: &str| out.lines().position(|l| l.contains("ctrl-r ")).unwrap();

    let next = state.results[1].clone();
    let preview = state.previews.remove(&next.handle).unwrap();
    state.list.selected = 1;
    let held = text(&render(&mut state, &s, 100, 30));
    state.preview_drawn(Instant::now());
    assert!(strip(&held).contains("first  Build atuin ai resume"), "{held}");
    assert!(!held.contains('…') || held.contains("search.…"), "no placeholder: {held}");
    assert_eq!(input_row(&held), input_row(&before), "the list doesn't move");
    assert!(state.hold_ends().is_some());

    // Past the hold, the session selected, waiting; the strip keeps its height.
    let later = Instant::now() + HOLD + Duration::from_millis(1);
    assert_eq!(state.preview_row_at(later).unwrap().handle, next.handle);

    state.apply_preview(next.handle.clone(), preview);
    assert_eq!(state.preview_row().unwrap().handle, next.handle);
    let after = text(&render(&mut state, &s, 100, 30));
    assert!(!strip(&after).contains("Build atuin ai resume"), "{after}");
    assert_eq!(input_row(&after), input_row(&before));
    assert_eq!(state.hold_ends(), None);
}

/// A live refresh reads the selected session's preview again: until the new one comes, the
/// frame is exactly what it was.
#[rstest]
#[tokio::test]
async fn a_refresh_keeps_the_frame_as_it_was() {
    for width in [100, 150] {
        let s = settings();
        let mut state = loaded(&s, "", 0).await;
        let before = text(&render(&mut state, &s, width, 30));
        let (generation, filter) = state.refresh().unwrap();
        let selected = state.selected().unwrap().handle.clone();
        assert!(state.wants_preview(&selected), "the live session's preview is read again");
        assert_eq!(text(&render(&mut state, &s, width, 30)), before);
        let rows = FakeSource::new().search(&filter).await.unwrap();
        state.apply_results(generation, rows);
        assert_eq!(text(&render(&mut state, &s, width, 30)), before);
    }
}

/// With `preview.strategy = "auto"`, the strip grows to fit a session's text but doesn't shrink
/// for a shorter one, so the list stays where it is as the selection moves.
#[rstest]
#[tokio::test]
async fn the_automatic_strip_height_only_grows() {
    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let input_row = |out: &str| out.lines().position(|l| l.contains("ctrl-r ")).unwrap();
    let tall = input_row(&text(&render(&mut state, &s, 100, 30)));
    let short = state
        .results
        .iter()
        .position(|r| r.title.text.starts_with("Prototype a live theme preview"))
        .unwrap();
    state.list.selected = short;
    assert_eq!(input_row(&text(&render(&mut state, &s, 100, 30))), tall);

    // Opened on the short one, it is short; the tall one grows it.
    let mut state = loaded(&s, "", 0).await;
    state.list.selected = short;
    let first = input_row(&text(&render(&mut state, &s, 100, 30)));
    state.list.selected = 0;
    assert!(input_row(&text(&render(&mut state, &s, 100, 30))) < first);
}

/// In a linked worktree, the workspace is the worktree's own checkout and the branch its own
/// `HEAD`, not the main checkout's.
#[cfg(unix)]
#[rstest]
fn a_worktree_is_its_own_workspace_and_branch() {
    use std::path::Path;

    use atuin_client::settings::AiSessionFilterMode as FilterMode;

    let git = |dir: &Path, args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=atuin", "-c", "user.email=atuin@example.com"])
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main");
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", "trunk"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let worktree = tmp.path().join("feature-wt");
    git(&main, &["worktree", "add", "-q", "-b", "feature", worktree.to_str().unwrap()]);
    let deep = worktree.join("src");
    std::fs::create_dir_all(&deep).unwrap();

    assert_eq!(super::checkout(&main), (Some(main.clone()), Some("trunk".to_owned())));
    let (root, branch) = super::checkout(&deep);
    assert_eq!(root.as_deref(), Some(worktree.as_path()));
    assert_eq!(branch.as_deref(), Some("feature"));

    // The workspace and branch filters search the worktree's directory, on its branch.
    let s = settings();
    let mut ctx = fake::context();
    ctx.cwd = deep;
    ctx.git_root = root;
    ctx.branch = branch;
    let mut state = State::new(&s, ctx, "");
    state.mode = FilterMode::Branch;
    let filter = state.filter();
    assert_eq!(filter.db.workspace.as_deref(), Some(worktree.as_path()));
    assert_eq!(filter.db.branch.as_deref(), Some("feature"));

    // A detached worktree has no branch to filter by.
    git(&worktree, &["checkout", "-q", "--detach"]);
    assert_eq!(super::checkout(&worktree), (Some(worktree.clone()), None));
}

/// Enter on an expanded fork whose plan was asked for while browsing (and may since have given
/// way to another session's): the picker asks again, as an accept, and the answer finishes it,
/// though the root's plan is asked for after it.
#[rstest]
#[tokio::test]
async fn an_accept_always_gets_its_plan() {
    use std::sync::Arc;

    use super::state::{InputAction, PLAN, Pending};
    use super::{Outcome, accept, apply_response, complete, request_plan, worker};

    let s = settings();
    let resumer = Arc::new(FakeResumer::default());
    let (requests, mut responses) = worker::spawn(Arc::new(FakeSource::new()), resumer.clone());
    let mut state = loaded(&s, "", 1).await;
    let root = state.selected().unwrap().clone();
    many_children(&mut state, 2);
    state.plans.clear();
    press(&mut state, &s, "c");
    let fork = state.target().unwrap().clone();
    assert_ne!(fork.handle, root.handle);
    // Asked for earlier, never answered.
    state.requested.insert((fork.handle.clone(), PLAN));

    assert_eq!(press(&mut state, &s, "enter"), InputAction::Resume);
    assert_eq!(accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false), None);
    assert_eq!(state.pending, Some((fork.clone(), Pending::Resume)));
    // The selection settles on the root: its plan is asked for after the fork's.
    request_plan(&mut state, &requests, &root);

    let outcome = loop {
        let next = tokio::time::timeout(std::time::Duration::from_secs(10), responses.recv());
        let response = next.await.expect("the plan never came").unwrap();
        apply_response(&mut state, response);
        if let Some((row, pending)) = state.pending.clone()
            && state.plans.contains_key(&row.handle)
        {
            break complete(&mut state, &fork, pending, &requests);
        }
    };
    let Some(Outcome::Resume(plan)) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(plan.args.join(" ").ends_with(fork.handle.session.as_ref()), "{plan:?}");
}

/// Losing the daemon must repeat a partial search even when the index files haven't changed.
#[rstest]
#[tokio::test]
async fn a_stopped_reindex_repeats_the_search_without_skipping_the_backlog() {
    let mut state = loaded(&settings(), "picker", 0).await;
    state.rebuilding = Some(Rebuilding::Reindexing(42));
    assert!(state.next_search().unwrap().1.reindexing);
    state.rebuilding = Some(Rebuilding::Reindexing(50));
    assert!(state.next_search().is_none());
    state.rebuilding = None;
    assert!(!state.next_search().unwrap().1.reindexing);
}

/// While the daemon rebuilds the index, the status row says so (and how far it has got), the
/// picker otherwise as usable as ever; a message of its own takes the row meanwhile.
#[rstest]
#[case::replay(
    Rebuilding::Replay(1200, 5000),
    "rebuilding the threads index: 1200 of 5000 records; results may be incomplete"
)]
#[case::search(Rebuilding::Reindexing(42), "Reindexing threads (42%); results may be incomplete.")]
#[tokio::test]
async fn a_rebuild_in_progress_is_said_in_the_status_row(
    #[case] rebuilding: Rebuilding,
    #[case] line: &str,
) {
    use atuin_client::theme::Meaning;

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let before = text(&render(&mut state, &s, 100, 30));
    assert!(!before.contains(line), "{before}");

    state.rebuilding = Some(rebuilding);
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.lines().last().unwrap().contains(line), "{out}");
    assert!(out.contains("Add an interactive resume picker"), "the list still shows: {out}");
    let selected = state.list.selected;
    press(&mut state, &s, "up");
    assert_ne!(state.list.selected, selected, "and still moves");

    state.status = Some(("copied: claude --resume x".to_owned(), Meaning::AlertInfo));
    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.contains("copied: claude --resume x") && !out.contains(line), "{out}");
}

/// However small the terminal, every view draws without panicking: the list and Inspect (with
/// its forks collapsed and expanded), in each style, inverted or not, and with or without a
/// query, at widths 0-4 and heights 0-3, and a little beyond.
#[rstest]
#[tokio::test]
async fn tiny_terminals_draw_without_panicking(
    #[values(UiStyle::Full, UiStyle::Compact)] style: UiStyle,
    #[values(false, true)] invert: bool,
) {
    let mut s = settings();
    s.style = style;
    s.invert = invert;
    let widths: Vec<u16> = (0..=12).chain([40, 100, 200]).collect();
    let heights: Vec<u16> = (0..=8).chain([30]).collect();
    let views = [("", 0, false), ("flaky", 0, false), ("", 1, false), ("", 1, true)];
    for (query, tab, expanded) in views {
        let mut state = loaded(&s, query, tab).await;
        if expanded {
            many_children(&mut state, 5);
            press(&mut state, &s, "c");
        }
        for &width in &widths {
            for &height in &heights {
                render(&mut state, &s, width, height);
            }
        }
    }
}

/// A chooser taller than the picker (`inline_height = 4`) scrolls to keep the selected line in
/// sight, down and back up.
#[rstest]
#[tokio::test]
async fn a_clipped_chooser_keeps_the_selected_line_in_sight() {
    use super::state::Pending;

    let s = settings();
    let mut state = with_chooser(&s, "", Pending::Resume).await;
    let lines = ["1 Claude Code", "2 Claude Code", "3 Codex", "4 opencode", "5 Pi"];
    let steps = [(None, 0), (Some("down"), 1), (Some("down"), 2), (Some("down"), 3)];
    let back = [(Some("down"), 4), (Some("up"), 3), (Some("up"), 2), (Some("up"), 1)];
    for (key, n) in steps.into_iter().chain(back) {
        if let Some(key) = key {
            press(&mut state, &s, key);
        }
        let out = text(&render(&mut state, &s, 100, 4));
        assert!(out.contains(&format!("> {}", lines[n])), "line {}: {out}", n + 1);
    }
}

// --- catching up with sync ----------------------------------------------------------------------

/// A resumer whose catching up of this host's sessions does `caught`, and the selected session's
/// plan from it; and a worker over a source holding the selected session's synced rows.
async fn catching_up(
    state: &mut State,
    caught: super::catchup::CatchUp,
) -> (
    std::sync::Arc<FakeResumer>,
    super::worker::Requests,
    tokio::sync::mpsc::UnboundedReceiver<super::worker::Response>,
) {
    use std::sync::Arc;

    let row = state.selected().unwrap().clone();
    let resumer = Arc::new(FakeResumer {
        catch_up: Some(caught),
        ..FakeResumer::default()
    });
    state.plans.insert(row.handle.clone(), resumer.plan(&row).await);
    let source =
        FakeSource::new().with_synced(&row.handle, fake::synced_rows_of(&row.handle, true));
    let (requests, responses) = super::worker::spawn(Arc::new(source), resumer.clone());
    (resumer, requests, responses)
}

/// The choice catching up needs for `why`: this copy is at `d`, the other host's head; this
/// host's `y` is the newest.
async fn held(why: super::catchup::Why) -> super::catchup::CatchUp {
    use super::catchup::{CatchUp, Held, branches};

    let source = FakeSource::from_rows(Vec::new())
        .with_synced(&fake::synced_handle(), fake::synced_rows(true));
    let analysis = source.analyse(&fake::synced_handle()).await.unwrap().unwrap();
    let copy = fake::local_tip(&["a", "b", "c", "d"], Some("d"));
    CatchUp::Choice(Box::new(Held {
        why,
        harness: atuin_client::ai_session::HarnessKind::ClaudeCode,
        plan: as_is_plan(),
        branches: branches(&analysis, Some(&copy), fake::THIS_HOST_ID),
        chosen: 0,
    }))
}

fn as_is_plan() -> super::ResumePlan {
    super::ResumePlan {
        program: "claude".to_owned(),
        args: vec!["--resume".to_owned(), "as-is".to_owned()],
        cwd: None,
        cwd_requirement: atuin_common::harnesstools::resume::CwdRequirement::Preferred,
        native_path: None,
    }
}

/// Enter on a session whose copy is here catches it up with sync first, through the worker as a
/// restore goes, then resumes it; what was written is said once the picker is gone.
#[rstest]
#[tokio::test]
async fn a_copy_here_is_caught_up_then_resumed() {
    use super::catchup::CatchUp;
    use super::state::{Pending, RESTORE};
    use super::worker::Response;
    use super::{Outcome, accept, respond};

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let status = "caught up: 2 messages from @00000002".to_owned();
    let caught = CatchUp::Ready {
        plan: as_is_plan(),
        status: Some(status.clone()),
    };
    let (resumer, requests, _responses) = catching_up(&mut state, caught).await;
    let row = state.selected().unwrap().clone();

    assert_eq!(accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false), None);
    assert!(state.requested.contains(&(row.handle.clone(), RESTORE)));
    assert_eq!(state.status.clone().unwrap().0, "catching up with sync…");

    let caught = resumer.catch_up(&FakeSource::new(), &row, None).await;
    let response = Response::CaughtUp(row.handle.clone(), caught);
    let outcome = respond(&mut state, response, resumer.as_ref(), &requests);
    assert_eq!(outcome, Some(Outcome::Resume(as_is_plan())));
    assert_eq!(state.note, Some(status));
}

/// A catch-up answered after the user moved off the session is dropped: the session's plan still
/// catches it up, so the next enter on it asks again rather than resuming the copy unchecked.
#[rstest]
#[case::ready(false)]
#[case::failed(true)]
#[tokio::test]
async fn a_catch_up_nobody_waits_on_is_dropped(#[case] failed: bool) {
    use super::catchup::CatchUp;
    use super::resumer::NotResumable;
    use super::state::{Pending, RESTORE};
    use super::worker::Response;
    use super::{accept, respond};

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let caught = CatchUp::Ready {
        plan: as_is_plan(),
        status: Some("caught up: 2 messages from @00000002".to_owned()),
    };
    let (resumer, requests, _responses) = catching_up(&mut state, caught).await;
    let row = state.selected().unwrap().clone();
    assert_eq!(accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false), None);
    // The user moves on.
    state.pending = None;

    let caught = if failed {
        Err(NotResumable::CatchUp("it changed".to_owned()))
    } else {
        resumer.catch_up(&FakeSource::new(), &row, None).await
    };
    let response = Response::CaughtUp(row.handle.clone(), caught);
    assert_eq!(respond(&mut state, response, resumer.as_ref(), &requests), None);
    assert_eq!(state.note, None);
    assert!(!state.requested.contains(&(row.handle.clone(), RESTORE)));
    let plan = state.plans.get(&row.handle).cloned().unwrap().unwrap();
    assert!(plan.catch_up, "still to be caught up: {plan:?}");

    // Enter on it again catches it up again.
    assert_eq!(accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false), None);
    assert!(state.requested.contains(&(row.handle.clone(), RESTORE)));
}

/// Catching up that needs a choice opens the chooser on it, saying why: this copy as it is
/// first, then a fork line per head, newest first, the newest preselected when an agent here has
/// the session open. Picking the copy resumes it as it is; picking the older head forks from
/// the rows on its branch.
#[rstest]
#[case::live(crate::resume_tui::catchup::Why::Live, "Claude Code is running this session here", 1)]
#[case::diverged(
    crate::resume_tui::catchup::Why::Diverged,
    "this copy went another way than this machine's",
    0
)]
#[tokio::test]
async fn a_choice_offers_the_copy_as_it_is_and_a_fork_per_head(
    #[case] why: super::catchup::Why,
    #[case] status: &str,
    #[case] selected: usize,
) {
    use super::chooser::Destination;
    use super::state::{InputAction, Pending, Picked};
    use super::worker::Response;
    use super::{Outcome, accept, finish_fork, pick, respond};

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let (resumer, requests, mut responses) = catching_up(&mut state, held(why).await).await;
    let row = state.selected().unwrap().clone();
    assert_eq!(accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false), None);
    let caught = resumer.catch_up(&FakeSource::new(), &row, None).await;
    let response = Response::CaughtUp(row.handle.clone(), caught);
    assert_eq!(respond(&mut state, response, resumer.as_ref(), &requests), None);
    assert!(state.pending.is_none());
    assert_eq!(state.status.clone().unwrap().0, status);
    assert_eq!(state.chooser.as_ref().expect("the chooser opens").selected, selected);

    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.contains("1 Claude Code  this copy as is"), "{out}");
    let newest = "2 Claude Code  fork this machine's · +2 since they split · 55m ago";
    assert!(out.contains(newest), "{out}");
    let older = "3 Claude Code  fork @00000002's · 57m ago";
    assert!(out.contains(older), "{out}");

    // The copy as it is.
    let line = state.chooser.as_ref().unwrap().line(0);
    assert_eq!(line, Destination::AsIs(Box::new(as_is_plan())));
    let as_is = Picked {
        row: row.clone(),
        line,
        action: Pending::Resume,
    };
    let outcome = pick(&mut state, as_is, resumer.as_ref(), &requests);
    assert_eq!(outcome, Some(Outcome::Resume(as_is_plan())));

    // The older head, forked from its own rows.
    let InputAction::Pick(picked) = press(&mut state, &s, "3") else {
        panic!("picks");
    };
    let Picked {
        line: Destination::Fork(Some(branch)),
        ..
    } = picked.as_ref()
    else {
        panic!("{picked:?}");
    };
    assert_eq!(branch.head.source_id.as_ref(), "d");
    assert_eq!(pick(&mut state, *picked, resumer.as_ref(), &requests), None, "waits");
    let id = state.continued;
    let forked = loop {
        let next = tokio::time::timeout(std::time::Duration::from_secs(10), responses.recv());
        match next.await.expect("the worker is stuck").expect("the worker stopped") {
            Response::Forked(n, forked) if n == id => break forked,
            _ => {}
        }
    };
    let rows = resumer.forks.lock()[0].rows.clone().expect("the head's rows");
    let ids: Vec<&str> = rows.iter().map(|r| r.source_id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c", "d"]);
    let (_, status) = finish_fork(&mut state, id, forked).unwrap();
    assert_eq!(status, "forked into a new Claude Code session");
}

/// A choice for a copy that can be switched to another machine's branch offers that first,
/// after the copy as it is, which stays preselected: one switch line per head it can be switched
/// to, then the fork lines. Picking it switches the copy (in the worker, as a fork is written)
/// and resumes it, saying so.
#[rstest]
#[tokio::test]
async fn a_choice_offers_to_switch_the_copy_to_another_branch() {
    use super::catchup::{CatchUp, Held, Why, branches};
    use super::chooser::Destination;
    use super::state::{InputAction, Pending, Picked};
    use super::worker::Response;
    use super::{Outcome, accept, finish_switch, pick, respond};

    let source = FakeSource::from_rows(Vec::new())
        .with_synced(&fake::synced_handle(), fake::synced_rows(true));
    let analysis = source.analyse(&fake::synced_handle()).await.unwrap().unwrap();
    // This copy went on to `y` here; host 2's `d` is the branch named.
    let copy = fake::local_tip(&["a", "b", "x", "y"], Some("y"));
    let mut branches = branches(&analysis, Some(&copy), fake::THIS_HOST_ID);
    branches[1].switch = true;
    let held = CatchUp::Choice(Box::new(Held {
        why: Why::Diverged,
        harness: atuin_client::ai_session::HarnessKind::ClaudeCode,
        plan: as_is_plan(),
        branches,
        chosen: 1,
    }));

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let (resumer, requests, mut responses) = catching_up(&mut state, held).await;
    let row = state.selected().unwrap().clone();
    assert_eq!(accept(&mut state, Pending::Resume, resumer.as_ref(), &requests, false), None);
    let caught = resumer.catch_up(&FakeSource::new(), &row, None).await;
    let response = Response::CaughtUp(row.handle.clone(), caught);
    assert_eq!(respond(&mut state, response, resumer.as_ref(), &requests), None);
    assert_eq!(state.status.clone().unwrap().0, "this copy went another way than @00000002's");
    assert_eq!(state.chooser.as_ref().expect("the chooser opens").selected, 0, "as is");

    let out = text(&render(&mut state, &s, 100, 30));
    assert!(out.contains("> 1 Claude Code  this copy as is"), "{out}");
    let switch = "2 Claude Code  switch to @00000002's · replaces this copy, yours stays in atuin";
    assert!(out.contains(switch), "{out}");
    assert!(out.contains("3 Claude Code  fork this machine's"), "{out}");
    assert!(out.contains("4 Claude Code  fork @00000002's"), "{out}");
    assert!(
        !out.contains("5 Claude Code"),
        "one switch line per head it can be switched to: {out}"
    );

    let InputAction::Pick(picked) = press(&mut state, &s, "2") else {
        panic!("picks");
    };
    let Picked {
        line: Destination::Switch(branch),
        ..
    } = picked.as_ref()
    else {
        panic!("{picked:?}");
    };
    assert_eq!(branch.head.source_id.as_ref(), "d");
    assert_eq!(pick(&mut state, *picked, resumer.as_ref(), &requests), None, "waits");
    assert_eq!(state.status.clone().unwrap().0, "switching to @00000002's…");
    let id = state.continued;
    let switched = loop {
        let next = tokio::time::timeout(std::time::Duration::from_secs(10), responses.recv());
        match next.await.expect("the worker is stuck").expect("the worker stopped") {
            Response::Switched(n, switched) if n == id => break switched,
            _ => {}
        }
    };
    assert_eq!(*resumer.switches.lock(), [atuin_client::ai_session::SourceId::from(
        "d".to_owned()
    )]);
    let plan = switched.as_ref().unwrap().plan.clone();
    let (outcome, status) = finish_switch(&mut state, id, switched).unwrap();
    assert_eq!(outcome, Outcome::Resume(plan));
    assert_eq!(
        status,
        format!(
            "switched to @00000002's branch: 4 messages (your copy is at {})",
            fake::SWITCHED_BACKUP
        )
    );
}

/// The fork is preselected when an agent here has the session open, as its plan says, however
/// lately it was written to.
#[rstest]
#[case::open_but_quiet(true, false, 1)]
#[case::written_to_lately_but_closed(false, true, 0)]
#[tokio::test]
async fn a_session_open_here_preselects_the_fork(
    #[case] live: bool,
    #[case] recent: bool,
    #[case] selected: usize,
) {
    use super::resumer::Resume;
    use super::state::Pending;

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let at = state.list.selected;
    if !recent {
        state.results[at].active_at = fake::now() - jiff::SignedDuration::from_hours(24);
    }
    let row = state.results[at].clone();
    let plan = FakeResumer::default().plan(&row).await.unwrap().plan;
    let resume = Resume {
        catch_up: true,
        live,
        ..Resume::ready(plan)
    };
    state.plans.insert(row.handle.clone(), Ok(resume));
    let targets = FakeResumer::default().continue_targets(&row);
    state.open_chooser(&row, targets, true, Pending::Resume);
    assert_eq!(state.chooser.as_ref().unwrap().selected, selected);
}

fn mouse(
    state: &mut State,
    settings: &Settings,
    kind: crossterm::event::MouseEventKind,
    at: (u16, u16),
) -> super::state::InputAction {
    use crossterm::event::{Event, KeyModifiers, MouseEvent};
    let event = Event::Mouse(MouseEvent {
        kind,
        column: at.0,
        row: at.1,
        modifiers: KeyModifiers::NONE,
    });
    state.handle_input(settings, &event)
}

/// A drag selects the preview's text, shown reversed, kept to the pane it started in, and
/// letting go copies it; a click copies nothing.
#[rstest]
#[tokio::test]
async fn a_drag_copies_the_text_under_it() {
    use crossterm::event::{MouseButton, MouseEventKind};

    use super::state::{InputAction, Pane};

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let _ = render(&mut state, &s, 100, 30);
    let area = state.scrolls[Pane::Strip as usize].area.unwrap();
    let row = (area.y..area.bottom())
        .find(|&y| {
            let line: String =
                (area.x..area.right()).map(|x| state.screen[(x, y)].symbol()).collect();
            line.contains("first  Build atuin ai resume")
        })
        .unwrap();

    let left = MouseButton::Left;
    mouse(&mut state, &s, MouseEventKind::Down(left), (area.x, row));
    // Past the bottom of the screen: kept to the strip.
    mouse(&mut state, &s, MouseEventKind::Drag(left), (area.right() + 5, 200));
    let out = render(&mut state, &s, 100, 30);
    assert!(out[(area.x + 2, row)].modifier.contains(ratatui::style::Modifier::REVERSED));
    let InputAction::CopyText(text) = mouse(&mut state, &s, MouseEventKind::Up(left), (0, 0))
    else {
        panic!("nothing copied");
    };
    assert!(text.starts_with("first  Build atuin ai resume"), "no border or margin: {text}");
    assert!(!text.contains("[ GLOBAL"), "the input row is outside the strip: {text}");
    assert!(!text.contains('─'), "not the strip's bottom border: {text}");
    assert!(state.selection.is_none());

    mouse(&mut state, &s, MouseEventKind::Down(left), (area.x + 3, row));
    let click = mouse(&mut state, &s, MouseEventKind::Up(left), (area.x + 3, row));
    assert_eq!(click, InputAction::Continue);
}

/// The detail pane beside the list has no border: a drag over all of it copies its text,
/// without the scrollbar beside it.
#[rstest]
#[tokio::test]
async fn a_drag_over_the_side_pane_copies_its_text() {
    use crossterm::event::{MouseButton, MouseEventKind};

    use super::state::{InputAction, Pane};

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let _ = render(&mut state, &s, 200, 30);
    let text = state.scrolls[Pane::Side as usize].text.unwrap();
    let left = MouseButton::Left;
    mouse(&mut state, &s, MouseEventKind::Down(left), (text.x, text.y));
    mouse(&mut state, &s, MouseEventKind::Drag(left), (300, 300));
    let InputAction::CopyText(copied) = mouse(&mut state, &s, MouseEventKind::Up(left), (0, 0))
    else {
        panic!("nothing copied");
    };
    assert!(copied.contains("First prompt"), "{copied}");
    assert!(copied.lines().all(|l| !l.ends_with('┃') && !l.ends_with('│')), "{copied}");
}

/// A click before the first frame (nothing drawn to select) selects nothing, rather than
/// clamping to an empty area.
#[rstest]
#[tokio::test]
async fn a_click_with_nothing_drawn_selects_nothing() {
    use crossterm::event::{MouseButton, MouseEventKind};

    use super::state::InputAction;

    let s = settings();
    let mut state = loaded(&s, "", 0).await;
    let left = MouseButton::Left;
    mouse(&mut state, &s, MouseEventKind::Down(left), (3, 3));
    assert!(state.selection.is_none());
    mouse(&mut state, &s, MouseEventKind::Drag(left), (9, 4));
    let up = mouse(&mut state, &s, MouseEventKind::Up(left), (9, 4));
    assert_eq!(up, InputAction::Continue);
}
