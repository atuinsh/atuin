//! Renders an accessibility tree as Markdown-like text.

use crate::backend::{Completeness, Mark, Node, Role, Visibility};
use crate::content::{has_words, is_icon, is_inline_shaped, uses_name};

#[derive(Debug, PartialEq, Eq)]
pub struct Rendered {
    pub text: String,
    pub completeness: Completeness,
}

/// What replaces the middle of a text that is too long.
const ELISION: &str = "\n[…]\n";

/// The line that stands for a terminal, whose content is never read.
const TERMINAL: &str = "[terminal]";

/// Renders the content under `root`.
///
/// A text that is longer than `max_bytes` keeps its beginning and its end, because the end of
/// a log is usually the part that matters.
#[must_use]
pub fn render(root: &Node, max_bytes: usize) -> Rendered {
    render_with(root, max_bytes, Markers::Write)
}

/// Renders the content under `root` without Markdown markers for headings, list items, or
/// options.
///
/// A text that is longer than `max_bytes` keeps its beginning and its end, as [`render`] does.
#[must_use]
pub fn render_plain(root: &Node, max_bytes: usize) -> Rendered {
    render_with(root, max_bytes, Markers::Omit)
}

fn render_with(root: &Node, max_bytes: usize, markers: Markers) -> Rendered {
    let mut writer = Writer::new(markers);
    let _ = writer.node(root, Flow::Own);
    let mut text = writer.out;
    text.truncate(text.trim_end().len());
    let completeness = if text.len() > max_bytes {
        let half = max_bytes / 2;
        let head = text.floor_char_boundary(half);
        let tail = text.ceil_char_boundary(text.len() - half);
        text.replace_range(head..tail, ELISION);
        Completeness::Truncated
    } else {
        Completeness::Complete
    };
    Rendered { text, completeness }
}

/// Whether `root` holds nothing that [`render`] would write.
///
/// This walks the tree without building any text.
#[must_use]
pub fn is_blank(root: &Node) -> bool {
    is_blank_with(root, Markers::Write)
}

/// Whether `root` holds nothing that rendering with `markers` would write.
fn is_blank_with(root: &Node, markers: Markers) -> bool {
    // The line that stands for a terminal shows where the terminal is.
    if root.role == Role::Terminal {
        return markers != Markers::Write || root.visibility != Visibility::Showing;
    }
    if !root.is_rendered() {
        return true;
    }
    // A row writes only its cells.
    let own = root.role != Role::Row
        && (root.text.as_deref().is_some_and(has_words)
            || (uses_name(root.role) && has_words(&root.name)));
    !own && root.children.iter().all(|child| is_blank_with(child, markers))
}

/// The first line of the text under `root`, cut to `max_chars` characters and an ellipsis.
///
/// The line has no Markdown marker of a heading, a list item, or an option, so a line that
/// starts with a `#` or a `-` of its own keeps it.
#[must_use]
pub fn first_line(root: &Node, max_chars: usize) -> String {
    let mut writer = Writer {
        until: Until::FirstBreak,
        ..Writer::new(Markers::Omit)
    };
    let _ = writer.node(root, Flow::Own);
    let mut line = writer.out;
    line.truncate(line.find('\n').unwrap_or(line.len()));
    line.truncate(line.trim_end().len());
    if let Some((cut, _)) = line.char_indices().nth(max_chars) {
        line.truncate(cut);
        line.push('…');
    }
    line
}

/// Whether the text starts lines with the Markdown markers of headings, list items, and options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Markers {
    Write,
    Omit,
}

/// How much of the tree a [`Writer`] writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Until {
    End,
    /// The writer stops after the first line break.
    FirstBreak,
}

/// What the writer emitted most recently, for collapsing adjacent terminal placeholders without
/// rescanning the output buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastWritten {
    Nothing,
    Text,
    Terminal,
}

/// Whether a subtree carries visible content, and whether the subtree wrote anything new.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ContentPresence {
    Blank,
    /// The subtree carries content that collapsed into earlier output. For example, an adjacent
    /// terminal placeholder collapses into the previous one.
    Collapsed,
    NonBlank,
}

/// A lossless rollback point for [`Writer`], preserving trailing spaces even if a later tentative
/// block trims them while flushing a line break.
#[derive(Clone, Copy)]
struct Checkpoint {
    len: usize,
    trailing_spaces: usize,
    prefix_end: usize,
    last: LastWritten,
    pending_break: bool,
    done: bool,
}

struct Writer {
    out: String,
    /// Where the prefix of the current line ends, when the line holds nothing else yet.
    prefix_end: usize,
    last: LastWritten,
    /// Whether the next visible output must start on a new line. Kept deferred so empty blocks
    /// never mutate bytes written before them.
    pending_break: bool,
    markers: Markers,
    until: Until,
    /// Whether the writer reached the point where [`until`](Self::until) stops it.
    done: bool,
    /// The buffers that rows render their cells into, which every row reuses.
    rows: Option<Box<RowBuffers>>,
}

/// The buffers of a row: one for the text of a cell, and one for the line of the row.
struct RowBuffers {
    cell: Writer,
    line: String,
}

/// Where an element's content goes relative to the text around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    /// The role decides whether the element starts a line of its own.
    Own,
    /// The element continues the line of the text around it.
    Inline,
}

/// What the children of an element sit in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Surroundings {
    /// A line of text, which an inline container continues.
    RunningText,
    /// Already inside an inline-shaped container, so every descendant continues the line without
    /// re-checking [`is_inline_shaped`].
    InlineSubtree,
    Blocks,
}

/// Where a node started in the output, for undoing the node when it didn't write any content.
#[derive(Clone, Copy)]
struct Opened {
    /// Whether the node is a block, which takes lines of its own.
    block: bool,
    /// Whether `open` emitted a Markdown prefix for this node.
    has_prefix: bool,
    /// Writer state immediately before the node opened.
    before: Checkpoint,
}

impl Writer {
    const fn new(markers: Markers) -> Self {
        Self {
            out: String::new(),
            prefix_end: 0,
            last: LastWritten::Nothing,
            pending_break: false,
            markers,
            until: Until::End,
            done: false,
            rows: None,
        }
    }

    /// Empties the writer for another text, and keeps its buffers.
    fn clear(&mut self) {
        self.out.clear();
        self.prefix_end = 0;
        self.last = LastWritten::Nothing;
        self.pending_break = false;
        self.done = false;
    }

    fn checkpoint(&self) -> Checkpoint {
        let trimmed = self.out.trim_end_matches(' ').len();
        Checkpoint {
            len: self.out.len(),
            trailing_spaces: self.out.len() - trimmed,
            prefix_end: self.prefix_end,
            last: self.last,
            pending_break: self.pending_break,
            done: self.done,
        }
    }

    fn restore(&mut self, cp: Checkpoint) {
        let base = cp.len - cp.trailing_spaces;
        self.out.truncate(base);
        self.out.extend(std::iter::repeat_n(' ', cp.trailing_spaces));
        self.prefix_end = cp.prefix_end;
        self.last = cp.last;
        self.pending_break = cp.pending_break;
        self.done = cp.done;
    }

    fn node(&mut self, node: &Node, flow: Flow) -> ContentPresence {
        if self.done {
            return ContentPresence::Blank;
        }
        if node.role == Role::Terminal {
            return self.terminal(node);
        }
        if !node.is_rendered() {
            return ContentPresence::Blank;
        }
        // Browsers expose inline formatting such as `<b>` or `<sup>` as a container. Inside
        // running text, such a container continues the line, and every descendant of an
        // inline-shaped container does too.
        let surroundings = if flow == Flow::Inline {
            Surroundings::InlineSubtree
        } else if holds_running_text(node.role) {
            Surroundings::RunningText
        } else {
            Surroundings::Blocks
        };
        let opened = self.open(node, flow);
        let presence = if node.role == Role::Row {
            self.cells(&node.children)
        } else {
            self.content(node, &opened, surroundings)
        };
        self.close(opened, presence);
        presence
    }

    /// Writes a line of its own that shows where the terminal `node` is. The line counts as
    /// layout, so a text without markers leaves it out.
    ///
    /// The parts of one terminal can stand side by side when a browser leaves the terminal
    /// element out of its tree, so a terminal right after another one doesn't add a line.
    fn terminal(&mut self, node: &Node) -> ContentPresence {
        if node.visibility != Visibility::Showing || self.markers != Markers::Write {
            return ContentPresence::Blank;
        }
        if self.last == LastWritten::Terminal {
            return ContentPresence::Collapsed;
        }
        self.break_line();
        self.text(TERMINAL);
        self.break_line();
        self.last = LastWritten::Terminal;
        ContentPresence::NonBlank
    }

    /// Starts `node`: a block on a line of its own, and then the marker that starts the line of
    /// the node, if the node has one: the hashes of a heading, the dash of a list item, or the
    /// box of an option.
    fn open(&mut self, node: &Node, flow: Flow) -> Opened {
        let before = self.checkpoint();
        let block = flow == Flow::Own && is_block(node.role);
        if block {
            self.break_line();
        }
        let has_prefix = self.markers == Markers::Write
            && (matches!(node.role, Role::Heading | Role::ListItem) || node.mark != Mark::None);
        if has_prefix {
            self.flush_break();
            if !self.done {
                match node.role {
                    Role::Heading => {
                        let level = usize::from(node.heading_level.unwrap_or(1).clamp(1, 6));
                        self.out.extend(std::iter::repeat_n('#', level));
                        self.out.push(' ');
                    }
                    Role::ListItem => self.out.push_str("- "),
                    _ => {}
                }
                match node.mark {
                    Mark::Checked => self.out.push_str("[x] "),
                    Mark::Unchecked => self.out.push_str("[ ] "),
                    Mark::None => {}
                }
                self.prefix_end = self.out.len();
            }
        }
        Opened {
            block,
            has_prefix,
            before,
        }
    }

    /// Ends a node that `open` started. A block or a prefix without content leaves nothing
    /// behind, and a block with content ends its line.
    fn close(&mut self, opened: Opened, presence: ContentPresence) {
        if presence != ContentPresence::NonBlank {
            if opened.block || opened.has_prefix {
                self.restore(opened.before);
            }
        } else if opened.block {
            self.break_line();
            if self.until == Until::FirstBreak {
                self.flush_break();
            }
        }
    }

    /// Writes the cells of one row of a table on a line of their own, set apart by `|`.
    fn cells(&mut self, cells: &[Node]) -> ContentPresence {
        let mut buffers = self.rows.take().unwrap_or_else(|| {
            Box::new(RowBuffers {
                cell: Self::new(self.markers),
                line: String::new(),
            })
        });
        let RowBuffers { cell: writer, line } = &mut *buffers;
        line.clear();
        let mut has_content = false;
        // A hidden cell keeps its place in the row, and unreadable controls take none.
        let columns = cells.iter().filter(|cell| {
            cell.role.is_readable()
                || (cell.role == Role::Terminal && cell.visibility == Visibility::Showing)
        });
        for (i, cell) in columns.enumerate() {
            if i > 0 {
                line.push_str(" | ");
            }
            if cell.visibility == Visibility::Hidden {
                continue;
            }
            writer.clear();
            let _ = writer.node(cell, Flow::Own);
            let text = writer.out.trim_end();
            for (j, part) in text.lines().enumerate() {
                if j > 0 {
                    line.push(' ');
                }
                line.push_str(part.trim());
            }
            has_content |= !text.is_empty();
        }
        if has_content {
            self.break_line();
            self.text(line.trim_end());
            self.break_line();
        }
        self.rows = Some(buffers);
        if has_content {
            ContentPresence::NonBlank
        } else {
            ContentPresence::Blank
        }
    }

    /// Writes the text and the children of `node`, which `opened` started.
    fn content(
        &mut self,
        node: &Node,
        opened: &Opened,
        surroundings: Surroundings,
    ) -> ContentPresence {
        match node.text.as_deref() {
            // An element's own text shows in place of its children. A run of blanks between
            // two inline elements is the space between them, provided the element has neither
            // children nor a readable name of its own.
            Some(text) if shows_own_text(node, text, opened) => {
                let presence = if has_words(text) {
                    ContentPresence::NonBlank
                } else {
                    ContentPresence::Blank
                };
                self.text(text);
                presence
            }
            _ => {
                // Render children first in a single pass. A name that toolkits build from an
                // element's children repeats them, so fall back to `node.name` only when every
                // child was blank.
                let before_children = self.checkpoint();
                // Two links with nothing between them are separate items, such as the links
                // of a navigation bar.
                let mut after_link = false;
                let mut presence = ContentPresence::Blank;
                for child in &node.children {
                    if self.done {
                        if !is_blank_with(child, self.markers) {
                            presence = ContentPresence::NonBlank;
                            break;
                        }
                        continue;
                    }
                    let link = child.role == Role::Link && child.visibility == Visibility::Showing;
                    if after_link && link && !self.at_line_start() {
                        self.out.push(' ');
                    }
                    presence = presence.max(self.node(child, child_flow(child, surroundings)));
                    after_link = link;
                }
                if presence == ContentPresence::Blank
                    && uses_name(node.role)
                    && has_words(&node.name)
                {
                    self.restore(before_children);
                    self.text(&node.name);
                    presence = ContentPresence::NonBlank;
                }
                presence
            }
        }
    }

    /// Whether the current line holds nothing except a Markdown prefix, or a line break is
    /// already pending before the next visible output.
    fn at_line_start(&self) -> bool {
        self.pending_break
            || self.out.is_empty()
            || self.out.ends_with('\n')
            || self.out.len() == self.prefix_end
    }

    /// Marks that the next visible output starts on a new line without mutating `self.out` yet.
    fn break_line(&mut self) {
        if !self.at_line_start() {
            self.pending_break = true;
        }
    }

    /// Commits a pending line break into `self.out`, trimming trailing spaces on the finished
    /// line and stopping when [`Until::FirstBreak`] is active.
    fn flush_break(&mut self) {
        if !self.pending_break {
            return;
        }
        self.pending_break = false;
        let trimmed = self.out.trim_end_matches(' ').len();
        self.out.truncate(trimmed);
        if !self.at_line_start() {
            self.out.push('\n');
            if self.until == Until::FirstBreak {
                self.done = true;
            }
        }
    }

    fn text(&mut self, text: &str) {
        if self.done {
            return;
        }
        let at_line_start = self.at_line_start();
        if !text.is_ascii() && text.contains(is_icon) {
            let mut chars = text.chars().filter(|&c| !is_icon(c)).peekable();
            if at_line_start {
                while chars.next_if(|c| c.is_whitespace()).is_some() {}
            }
            if chars.peek().is_none() {
                return;
            }
            self.flush_break();
            if self.done {
                return;
            }
            let written = self.out.len();
            if self.until == Until::FirstBreak {
                for c in chars {
                    self.out.push(c);
                    if c == '\n' {
                        self.done = true;
                        break;
                    }
                }
            } else {
                self.out.extend(chars);
            }
            if !self.out[written..].trim().is_empty() {
                self.last = LastWritten::Text;
            }
        } else {
            let text = if at_line_start {
                text.trim_start()
            } else {
                text
            };
            if text.is_empty() {
                return;
            }
            self.flush_break();
            if self.done {
                return;
            }
            let written = self.out.len();
            if self.until == Until::FirstBreak
                && let Some(line_end) = text.find('\n')
            {
                self.out.push_str(&text[..=line_end]);
                self.done = true;
            } else {
                self.out.push_str(text);
            }
            if !self.out[written..].trim().is_empty() {
                self.last = LastWritten::Text;
            }
        }
    }
}

/// Whether `node` renders its own `text` in place of its name and children.
fn shows_own_text(node: &Node, text: &str, opened: &Opened) -> bool {
    if has_words(text) {
        return true;
    }
    if opened.block || text.is_empty() || !node.children.is_empty() {
        return false;
    }
    !(uses_name(node.role) && has_words(&node.name))
}

const fn is_block(role: Role) -> bool {
    !matches!(role, Role::InlineText | Role::Link)
}

/// Whether an element with this role holds a line of text rather than other blocks.
///
/// List items and cells often hold blocks, such as a title and a description, which browsers
/// give the same role as inline formatting. Their containers continue the line only beside
/// words.
const fn holds_running_text(role: Role) -> bool {
    matches!(role, Role::Paragraph | Role::Heading | Role::Label | Role::Link | Role::InlineText)
}

/// How `child` flows in `surroundings`.
///
/// A container in running text continues the line when it holds nothing but text and links.
fn child_flow(child: &Node, surroundings: Surroundings) -> Flow {
    match surroundings {
        Surroundings::InlineSubtree => Flow::Inline,
        Surroundings::RunningText if child.role == Role::Container && is_inline_shaped(child) => {
            Flow::Inline
        }
        Surroundings::RunningText | Surroundings::Blocks => Flow::Own,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    fn node(role: Role, text: &str, children: Vec<Node>) -> Node {
        Node {
            role,
            text: (!text.is_empty()).then(|| text.to_owned()),
            children,
            ..Node::default()
        }
    }

    fn named(role: Role, name: &str) -> Node {
        Node {
            role,
            name: name.to_owned(),
            ..Node::default()
        }
    }

    fn hidden(mut node: Node) -> Node {
        node.visibility = Visibility::Hidden;
        node
    }

    fn rendered(root: &Node) -> String {
        render(root, usize::MAX).text
    }

    #[rstest]
    fn blocks_become_lines_with_markdown_prefixes() {
        let mut heading = node(Role::Heading, "Build failed", vec![]);
        heading.heading_level = Some(2);
        let root = node(Role::Document, "", vec![
            heading,
            node(Role::Paragraph, "one error", vec![]),
            node(Role::ListItem, "first", vec![]),
            named(Role::Label, "status: red"),
        ]);
        assert_eq!(rendered(&root), "## Build failed\none error\n- first\nstatus: red");
        assert_eq!(
            render_plain(&root, usize::MAX).text,
            "Build failed\none error\nfirst\nstatus: red"
        );
    }

    #[rstest]
    fn links_side_by_side_are_set_apart() {
        // The AX API on macOS has no placeholders: the children follow one another.
        let link = |name: &str| named(Role::Link, name);
        let bar = node(Role::Container, "", vec![
            link("Home"),
            link("Docs"),
            node(Role::InlineText, " ", vec![]),
            link("Blog"),
        ]);
        assert_eq!(rendered(&bar), "Home Docs Blog");
    }

    #[rstest]
    #[case::text("first point", Mark::None, "- first point")]
    #[case::checked("done", Mark::Checked, "- [x] done")]
    #[case::unchecked("todo", Mark::Unchecked, "- [ ] todo")]
    #[case::nothing("", Mark::None, "")]
    #[case::checked_nothing("", Mark::Checked, "")]
    fn list_items_get_a_marker(#[case] text: &str, #[case] mark: Mark, #[case] expected: &str) {
        let mut item = node(Role::ListItem, text, vec![]);
        item.mark = mark;
        assert_eq!(rendered(&item), expected);
    }

    #[rstest]
    #[case(Mark::Checked, "[x] Display line numbers")]
    #[case(Mark::Unchecked, "[ ] Display line numbers")]
    #[case(Mark::None, "Display line numbers")]
    fn options_show_their_state(#[case] mark: Mark, #[case] expected: &str) {
        let mut option = named(Role::Label, "Display line numbers");
        option.mark = mark;
        assert_eq!(rendered(&option), expected);
    }

    #[rstest]
    fn a_name_is_left_out_when_the_children_have_content() {
        // GNOME Shell: a label holds its text again in a child.
        let mut label = named(Role::Label, "Authentication Required");
        label.children = vec![node(Role::Editable, "Authentication Required", vec![])];
        // GTK 4: a cell is named after the image and the label inside it.
        let mut cell = named(Role::Cell, "GConf GConf");
        cell.children = vec![node(Role::Container, "", vec![
            named(Role::Controls, "GConf"),
            named(Role::Label, "GConf"),
        ])];
        let root = node(Role::Window, "", vec![label, cell, named(Role::Cell, "1 item")]);
        assert_eq!(rendered(&root), "Authentication Required\nGConf\n1 item");
    }

    #[rstest]
    fn rows_put_their_cells_on_one_line() {
        // GTK 4: a column view holds a row of headings and a row element for each item.
        let cell = |text| node(Role::Cell, "", vec![named(Role::Label, text)]);
        let row = |cells| node(Role::Row, "", cells);
        let root = node(Role::Container, "", vec![
            row(vec![named(Role::ColumnHeader, "Name"), named(Role::ColumnHeader, "Size")]),
            row(vec![cell("GConf"), cell("1 item")]),
            row(vec![cell("KDE"), named(Role::Controls, "expander"), cell("")]),
            hidden(row(vec![cell("scrolled away"), cell("3 items")])),
        ]);
        assert_eq!(rendered(&root), "Name | Size\nGConf | 1 item\nKDE |");
    }

    #[rstest]
    fn icon_glyphs_are_left_out() {
        // VS Code: each toolbar icon is a codicon character inside a label.
        let root = node(Role::Window, "", vec![
            node(Role::Label, "\u{eaf0}", vec![]),
            node(Role::Label, "\u{eab4} src", vec![]),
            node(Role::Label, "report.rs", vec![]),
        ]);
        assert_eq!(rendered(&root), "src\nreport.rs");
    }

    #[rstest]
    #[case::label_falls_back_to_name(
        Node {
            role: Role::Label,
            name: "Settings".to_owned(),
            text: Some("\u{eaf0}".to_owned()),
            ..Node::default()
        },
        "Settings"
    )]
    #[case::link_falls_back_to_name(
        Node {
            role: Role::Link,
            name: "Home".to_owned(),
            text: Some("\u{eaf0}".to_owned()),
            ..Node::default()
        },
        "Home"
    )]
    #[case::container_falls_back_to_children(
        Node {
            role: Role::Container,
            text: Some("\u{eaf0}".to_owned()),
            children: vec![node(Role::Label, "Explorer", vec![])],
            ..Node::default()
        },
        "Explorer"
    )]
    fn icon_only_text_does_not_hide_name_or_children(#[case] root: Node, #[case] expected: &str) {
        assert_eq!(rendered(&root), expected);
        assert_eq!(is_blank(&root), expected.is_empty());
    }

    #[rstest]
    #[case::blank_newline_child_in_link(
        node(Role::Paragraph, "", vec![
            node(Role::InlineText, "Hello ", vec![]),
            Node {
                role: Role::Link,
                name: "World".to_owned(),
                children: vec![node(Role::InlineText, "\n", vec![])],
                ..Node::default()
            },
        ]),
        "Hello World"
    )]
    #[case::empty_block_child_in_link(
        node(Role::Paragraph, "", vec![
            node(Role::InlineText, "hello ", vec![]),
            Node {
                role: Role::Link,
                name: "Docs".to_owned(),
                children: vec![node(Role::Paragraph, "", vec![])],
                ..Node::default()
            },
        ]),
        "hello Docs"
    )]
    #[case::empty_list_item_child_in_link(
        node(Role::Paragraph, "", vec![
            node(Role::InlineText, "hello ", vec![]),
            Node {
                role: Role::Link,
                name: "Docs".to_owned(),
                children: vec![node(Role::ListItem, "", vec![])],
                ..Node::default()
            },
        ]),
        "hello Docs"
    )]
    fn blank_children_rollback_preserves_prior_spaces_and_first_line(
        #[case] root: Node,
        #[case] expected: &str,
    ) {
        assert_eq!(rendered(&root), expected);
        assert_eq!(render_plain(&root, usize::MAX).text, expected);
        assert_eq!(first_line(&root, 100), expected);
    }

    #[rstest]
    #[case::trailing_spaces_before_short_block(
        node(Role::Paragraph, "", vec![
            node(Role::InlineText, "hello    ", vec![]),
            node(Role::Paragraph, "x", vec![]),
        ]),
        "hello\nx",
        "hello"
    )]
    #[case::trailing_spaces_before_single_char_block(
        node(Role::Paragraph, "", vec![
            node(Role::InlineText, "hello  ", vec![]),
            node(Role::Paragraph, "a", vec![]),
        ]),
        "hello\na",
        "hello"
    )]
    #[case::trailing_spaces_before_multibyte_block(
        node(Role::Paragraph, "", vec![
            node(Role::InlineText, "hello  ", vec![]),
            node(Role::Paragraph, "é", vec![]),
        ]),
        "hello\né",
        "hello"
    )]
    #[case::block_between_inline_runs(
        node(Role::Paragraph, "", vec![
            node(Role::InlineText, "hello", vec![]),
            node(Role::Paragraph, "world", vec![]),
            node(Role::InlineText, "oops", vec![]),
        ]),
        "hello\nworld\noops",
        "hello"
    )]
    #[case::link_with_newline_then_text(
        node(Role::Paragraph, "", vec![
            node(Role::InlineText, "Hello ", vec![]),
            Node {
                role: Role::Link,
                name: "World".to_owned(),
                children: vec![
                    node(Role::InlineText, "\n", vec![]),
                    node(Role::InlineText, "Real", vec![]),
                ],
                ..Node::default()
            },
        ]),
        "Hello \nReal",
        "Hello"
    )]
    #[case::inline_container_holding_space(
        node(Role::Paragraph, "", vec![
            node(Role::InlineText, "a", vec![]),
            node(Role::Container, "", vec![node(Role::InlineText, " ", vec![])]),
            node(Role::InlineText, "b", vec![]),
        ]),
        "a b",
        "a b"
    )]
    fn trailing_spaces_and_breaks_agree_between_plain_and_first_line(
        #[case] root: Node,
        #[case] expected_plain: &str,
        #[case] expected_first: &str,
    ) {
        assert_eq!(render_plain(&root, usize::MAX).text, expected_plain);
        assert_eq!(first_line(&root, 100), expected_first);
    }

    #[rstest]
    #[case::list_items(
        node(Role::Document, "", vec![
            node(Role::ListItem, "", vec![node(Role::Terminal, "", vec![])]),
            node(Role::ListItem, "", vec![node(Role::Terminal, "", vec![])]),
        ]),
        "- [terminal]"
    )]
    #[case::named_link_after_terminal(
        node(Role::Document, "", vec![
            node(Role::Terminal, "", vec![]),
            Node {
                role: Role::Link,
                name: "secret-cmd".to_owned(),
                children: vec![node(Role::Terminal, "", vec![])],
                ..Node::default()
            },
        ]),
        "[terminal]"
    )]
    fn collapsed_adjacent_terminals_leave_no_prefix_or_fallback_name(
        #[case] root: Node,
        #[case] expected: &str,
    ) {
        assert_eq!(rendered(&root), expected);
    }

    #[rstest]
    #[case::secret(Role::Secret)]
    #[case::controls(Role::Controls)]
    fn unreadable_roles_are_omitted(#[case] role: Role) {
        let root = node(Role::Window, "", vec![
            node(role, "hunter2", vec![node(Role::Label, "nested", vec![])]),
            node(Role::Paragraph, "kept", vec![]),
        ]);
        assert_eq!(rendered(&root), "kept");
    }

    #[rstest]
    #[case::showing(Visibility::Showing, "above\n[terminal]\nbelow")]
    #[case::hidden(Visibility::Hidden, "above\nbelow")]
    fn a_terminal_shows_as_a_line_without_its_content(
        #[case] visibility: Visibility,
        #[case] expected: &str,
    ) {
        let mut terminal = node(Role::Terminal, "ls ~/secrets", vec![named(Role::Label, "row")]);
        terminal.name = "zsh".to_owned();
        terminal.visibility = visibility;
        let root = node(Role::Window, "", vec![
            node(Role::Paragraph, "above", vec![]),
            terminal,
            node(Role::Paragraph, "below", vec![]),
        ]);
        assert_eq!(rendered(&root), expected);
        assert_eq!(first_line(&root.children[1], 80), "");
        assert_eq!(is_blank(&root.children[1]), visibility == Visibility::Hidden);
    }

    /// Safari leaves xterm.js's terminal element out, and shows its parts side by side.
    #[rstest]
    fn the_parts_of_a_terminal_show_as_one_line() {
        let part = || node(Role::Terminal, "", vec![]);
        let root = node(Role::Document, "", vec![
            node(Role::Paragraph, "above", vec![]),
            part(),
            part(),
            hidden(node(Role::Paragraph, "hidden", vec![])),
            part(),
            node(Role::Paragraph, "below", vec![]),
            part(),
        ]);
        assert_eq!(rendered(&root), "above\n[terminal]\nbelow\n[terminal]");
    }

    #[rstest]
    fn an_empty_prefix_does_not_join_the_lines_after_it() {
        let root = node(Role::Document, "", vec![
            node(Role::ListItem, "", vec![]),
            node(Role::Paragraph, "ab", vec![]),
            node(Role::Paragraph, "cd", vec![]),
        ]);
        assert_eq!(rendered(&root), "ab\ncd");
    }

    #[rstest]
    fn empty_blocks_leave_no_prefix_behind() {
        let root = node(Role::Document, "", vec![
            node(Role::ListItem, "", vec![node(Role::Container, "  ", vec![])]),
            node(Role::Heading, "", vec![]),
            node(Role::Paragraph, "text", vec![]),
        ]);
        assert_eq!(rendered(&root), "text");
    }

    #[rstest]
    #[case::first_line("Authentication Required\nNeeded to run true", "Authentication Required")]
    #[case::leading_newline("\nAuthentication Required\nDetails", "Authentication Required")]
    #[case::long(&"x".repeat(120), &format!("{}…", "x".repeat(100)))]
    #[case::a_hash_of_its_own("#4711 failed", "#4711 failed")]
    fn first_line_takes_the_text_up_to_the_first_break(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(first_line(&node(Role::Paragraph, text, vec![]), 100), expected);
    }

    #[rstest]
    fn first_line_leaves_out_markers() {
        let mut heading = node(Role::Heading, "Retry?", vec![]);
        heading.heading_level = Some(2);
        let mut option = named(Role::Label, "Remember");
        option.mark = Mark::Checked;
        for root in [heading, node(Role::ListItem, "Retry?", vec![]), option] {
            let expected = if root.role == Role::Label {
                "Remember"
            } else {
                "Retry?"
            };
            assert_eq!(first_line(&root, 100), expected);
        }
    }

    #[rstest]
    #[case::between_blocks(
        vec![node(Role::Paragraph, "first", vec![]), node(Role::Paragraph, "second", vec![])],
        "first\n"
    )]
    #[case::inside_a_text(
        vec![node(Role::Paragraph, "first\nsecond", vec![]), node(Role::Paragraph, "third", vec![])],
        "first\n"
    )]
    #[case::after_a_row(
        vec![node(Role::Row, "", vec![node(Role::Cell, "a", vec![]), node(Role::Cell, "b\nc", vec![])]), node(Role::Paragraph, "third", vec![])],
        "a | b c\n"
    )]
    fn the_first_line_is_written_without_the_rest(#[case] children: Vec<Node>, #[case] out: &str) {
        let mut writer = Writer {
            until: Until::FirstBreak,
            ..Writer::new(Markers::Omit)
        };
        let _ = writer.node(&node(Role::Container, "", children), Flow::Own);
        assert_eq!(writer.out, out);
    }

    #[rstest]
    fn rows_after_rows_reuse_their_buffers() {
        let cell = |text| node(Role::Cell, text, vec![]);
        let row = |cells| node(Role::Row, "", cells);
        let nested = node(Role::Cell, "", vec![row(vec![cell("inner a"), cell("inner b")])]);
        let root = node(Role::Container, "", vec![
            row(vec![cell("a"), cell("b")]),
            row(vec![nested, cell("c")]),
            row(vec![cell("d"), cell("e")]),
        ]);
        assert_eq!(rendered(&root), "a | b\ninner a | inner b | c\nd | e");
    }

    #[rstest]
    #[case::fits(100, "héllo\nwörld", Completeness::Complete)]
    #[case::keeps_both_ends(6, "hé\n[…]\nrld", Completeness::Truncated)]
    #[case::cuts_at_char_boundaries(4, "h\n[…]\nld", Completeness::Truncated)]
    fn long_output_keeps_its_beginning_and_end(
        #[case] max_bytes: usize,
        #[case] text: &str,
        #[case] completeness: Completeness,
    ) {
        let root = node(Role::Document, "", vec![
            node(Role::Paragraph, "héllo", vec![]),
            node(Role::Paragraph, "wörld", vec![]),
        ]);
        let expected = Rendered {
            text: text.to_owned(),
            completeness,
        };
        assert_eq!(render(&root, max_bytes), expected);
    }

    fn arb_role() -> impl Strategy<Value = Role> {
        prop_oneof![
            Just(Role::Window),
            Just(Role::Document),
            Just(Role::Heading),
            Just(Role::Paragraph),
            Just(Role::ListItem),
            Just(Role::Row),
            Just(Role::ColumnHeader),
            Just(Role::Cell),
            Just(Role::Label),
            Just(Role::InlineText),
            Just(Role::Link),
            Just(Role::Editable),
            Just(Role::Secret),
            Just(Role::Terminal),
            Just(Role::Controls),
            Just(Role::Container),
        ]
    }

    fn arb_text() -> impl Strategy<Value = String> {
        prop_oneof![
            Just(String::new()),
            Just(" ".to_owned()),
            Just("\n".to_owned()),
            Just("a  ".to_owned()),
            Just("é".to_owned()),
            Just("  \n\t ".to_owned()),
            Just("\u{eaf0}".to_owned()),
            Just("\u{eaf0} ".to_owned()),
            Just("\u{eaf0} word".to_owned()),
            "[a-z \n\u{eaf0}]{0,12}",
        ]
    }

    fn arb_leaf() -> impl Strategy<Value = Node> {
        (
            arb_role(),
            prop_oneof![Just(Visibility::Showing), Just(Visibility::Hidden)],
            arb_text(),
            prop::option::of(arb_text()),
            prop::option::of(1u8..=6),
            prop_oneof![Just(Mark::None), Just(Mark::Checked), Just(Mark::Unchecked)],
        )
            .prop_map(|(role, visibility, name, text, heading_level, mark)| Node {
                role,
                visibility,
                name,
                text,
                heading_level,
                mark,
                ..Node::default()
            })
    }

    fn arb_tree() -> impl Strategy<Value = Node> {
        arb_leaf().prop_recursive(4, 32, 4, |inner| {
            (arb_leaf(), prop::collection::vec(inner, 0..4))
                .prop_map(|(node, children)| Node { children, ..node })
        })
    }

    proptest! {
        #[rstest]
        fn is_blank_agrees_with_render(root in arb_tree()) {
            prop_assert_eq!(is_blank(&root), render(&root, usize::MAX).text.is_empty());
        }

        #[rstest]
        fn first_line_agrees_with_render_plain(root in arb_tree(), max_chars in 0usize..32) {
            let plain = render_plain(&root, usize::MAX).text;
            let first = plain.lines().next().unwrap_or("").trim_end();
            let expected = match first.char_indices().nth(max_chars) {
                Some((cut, _)) => format!("{}…", &first[..cut]),
                None => first.to_owned(),
            };
            prop_assert_eq!(first_line(&root, max_chars), expected);
        }
    }
}
