//! Tree arena and per-walk summary totals for breadth-first AT-SPI reads.

use std::ops::Range;

use super::super::quirks;
use super::element::UnknownRoles;
use super::{Fetched, Origin};
use crate::backend::{Loading, Node, Reading, Role, Visibility, WindowKind};
use crate::layout::{Rect, reading_order};

/// What a walk of a window found.
pub struct Walked {
    pub reading: Reading,
    /// The URL of every showing document, in the order of the walk.
    pub document_urls: Vec<String>,
    /// How many showing documents the window holds.
    pub documents: usize,
    /// Whether a dialog or an alert covers the window. See [`quirks::dialog_covers_page`].
    pub dialog_covers_page: bool,
}

/// How the children of an element in an [`Arena`] are ordered when the tree is assembled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildOrder {
    /// Sort children by their screen positions to recover reading order.
    ByPosition,
    /// Keep the order in which the accessibility tree reported the children.
    InTreeOrder,
}

/// The elements that a walk fetched, each before its children.
#[derive(Default)]
pub struct Arena {
    nodes: Vec<Node>,
    /// The arena index of the parent of each element, or `None` for the root.
    parents: Vec<Option<usize>>,
    /// Where each element is on screen, when it was located.
    rects: Vec<Option<Rect>>,
    /// How the children of each element are ordered.
    child_orders: Vec<ChildOrder>,
    /// Whether each element is one that GTK 4 leaves out of the tree. See
    /// [`quirks::drop_repeated_text`].
    unlisted: Vec<bool>,
}

impl Arena {
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Adds `fetched` under `parent`, recording `child_order` for its children.
    pub fn push(&mut self, parent: Option<usize>, fetched: Fetched, child_order: ChildOrder) {
        self.nodes.push(fetched.node);
        self.parents.push(parent);
        self.rects.push(fetched.rect);
        self.child_orders.push(child_order);
        self.unlisted.push(fetched.atspi.is_some_and(quirks::is_unlisted_role));
    }

    /// The area that the window, the first element, covers on screen.
    pub fn window_area(&self) -> i64 {
        self.rects.first().copied().flatten().map_or(0, Rect::area)
    }

    /// Hangs every element under its parent, and returns the window with its tree.
    ///
    /// Outside documents, the children follow their reading order: toolkits report children
    /// in creation order, which GTK reverses in a grid.
    pub fn into_tree(self) -> Node {
        let Self {
            mut nodes,
            parents,
            rects,
            child_orders,
            unlisted,
        } = self;
        // The walk fetches level by level and keeps the order of each level, so the children
        // of each element lie next to each other in the arena.
        let mut child_ranges: Vec<Range<usize>> = vec![0..0; nodes.len()];
        for (index, parent) in parents.iter().enumerate() {
            let Some(parent) = *parent else {
                continue;
            };
            let range = &mut child_ranges[parent];
            if range.end != index {
                debug_assert_eq!(range.end, 0, "the children of an element lie together");
                range.start = index;
            }
            range.end = index + 1;
        }
        // Children always follow their parent, so walking from the back completes each element
        // before it moves into its parent.
        for index in (0..nodes.len()).rev() {
            let children = child_ranges[index].clone();
            // A document from a listing brought its children along and has none in the arena.
            if children.len() >= 2 && child_orders[index] == ChildOrder::ByPosition {
                let order = reading_order(&rects[children.clone()]);
                nodes[index].children = order
                    .into_iter()
                    .map(|i| std::mem::take(&mut nodes[children.start + i]))
                    .collect();
            } else if !children.is_empty() {
                nodes[index].children = children.map(|c| std::mem::take(&mut nodes[c])).collect();
            }
            if unlisted[index] {
                quirks::drop_repeated_text(&mut nodes[index]);
            }
        }
        nodes.into_iter().next().unwrap_or_default()
    }
}

/// What a walk counts across the elements that it fetched.
#[derive(Default)]
pub struct WalkTotals {
    /// The URL of every showing document, in the order of the walk.
    pub document_urls: Vec<String>,
    /// How many showing documents the window holds.
    pub documents: usize,
    /// The largest area that a showing terminal covers.
    terminal_area: i64,
    pub loading: Loading,
    /// How many elements came from listings of documents, on top of the arena.
    pub listed: usize,
    /// Whether a showing child of the window covers the page. See
    /// [`quirks::dialog_covers_page`].
    pub dialog_covers_page: bool,
    pub unknown_roles: UnknownRoles,
}

impl WalkTotals {
    /// Counts `fetched`, which hangs at `origin`, and takes its URL.
    pub fn record(&mut self, origin: Origin, fetched: &mut Fetched) {
        let showing = fetched.node.visibility == Visibility::Showing;
        if fetched.node.role == Role::Document && showing {
            self.documents += 1;
        }
        if origin.depth == 1 && showing && fetched.atspi.is_some_and(quirks::dialog_covers_page) {
            self.dialog_covers_page = true;
        }
        self.document_urls.extend(fetched.url.take());
        self.terminal_area = self.terminal_area.max(fetched.terminal.map_or(0, Rect::area));
        self.listed += fetched.listed;
        self.unknown_roles.merge(fetched.unknown_roles);
        if fetched.loading == Loading::InProgress {
            self.loading = Loading::InProgress;
        }
    }

    /// Whether the window is a terminal, which keeps out the title of a terminal emulator that
    /// capture doesn't know by name. Such a title usually names the running command.
    ///
    /// A window counts as a terminal when its own area is positive and a terminal covers at
    /// least half of it. An editor with a terminal panel stays an editor when window extents
    /// are missing or zero, and the read leaves out only the panel's content.
    pub const fn window_kind(&self, window_area: i64) -> WindowKind {
        if window_area > 0
            && self.terminal_area > 0
            && self.terminal_area.saturating_mul(2) >= window_area
        {
            WindowKind::Terminal
        } else {
            WindowKind::Other
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::super::super::roles::{AtspiRole, Within};
    use super::super::element::RoleFailure;
    use super::*;
    use crate::backend::Completeness;

    fn fetched(text: Option<&str>, atspi: AtspiRole) -> Fetched {
        Fetched {
            node: Node {
                text: text.map(str::to_owned),
                ..Node::default()
            },
            atspi: Some(atspi),
            state_answered: true,
            out_of_time: false,
            children: Vec::new(),
            url: None,
            loading: Loading::Finished,
            terminal: None,
            listed: 0,
            rect: None,
            within: Within::Window,
            unknown_roles: UnknownRoles::default(),
        }
    }

    #[rstest]
    #[case::missing_window_extents(500, 0, WindowKind::Other)]
    #[case::negative_window_area(500, -100, WindowKind::Other)]
    #[case::no_terminal(0, 1_000, WindowKind::Other)]
    #[case::embedded_terminal_panel(499, 1_000, WindowKind::Other)]
    #[case::half_window_terminal(500, 1_000, WindowKind::Terminal)]
    #[case::full_window_terminal(1_000, 1_000, WindowKind::Terminal)]
    fn window_kind_requires_positive_window_area_and_half_coverage(
        #[case] terminal_area: i64,
        #[case] window_area: i64,
        #[case] expected: WindowKind,
    ) {
        let totals = WalkTotals {
            terminal_area,
            ..WalkTotals::default()
        };
        assert_eq!(totals.window_kind(window_area), expected);
    }

    /// GNOME Calculator's spin row: an element that GTK 4 leaves out of the tree, whose text
    /// repeats the value of the spin button inside it.
    #[rstest]
    #[case::unlisted(AtspiRole::INVALID, None)]
    #[case::listed(AtspiRole::LABEL, Some("2"))]
    fn only_unlisted_elements_lose_the_text_that_their_children_repeat(
        #[case] row: AtspiRole,
        #[case] expected: Option<&str>,
    ) {
        let mut arena = Arena::default();
        arena.push(None, fetched(None, AtspiRole::FRAME), ChildOrder::ByPosition);
        arena.push(Some(0), fetched(Some("2"), row), ChildOrder::ByPosition);
        arena.push(Some(1), fetched(Some("2"), AtspiRole::SPIN_BUTTON), ChildOrder::ByPosition);
        let window = arena.into_tree();
        assert_eq!(window.children[0].text.as_deref(), expected);
    }

    #[rstest]
    #[case::a_showing_alert(1, AtspiRole::ALERT, Visibility::Showing, true)]
    #[case::a_hidden_dialog(1, AtspiRole::DIALOG, Visibility::Hidden, false)]
    #[case::a_deeper_dialog(2, AtspiRole::DIALOG, Visibility::Showing, false)]
    #[case::a_panel(1, AtspiRole::STATIC, Visibility::Showing, false)]
    fn a_showing_dialog_of_the_window_covers_the_page(
        #[case] depth: usize,
        #[case] role: AtspiRole,
        #[case] visibility: Visibility,
        #[case] expected: bool,
    ) {
        let mut totals = WalkTotals::default();
        let origin = Origin {
            depth,
            ..Origin::root(Within::Window)
        };
        let mut child = fetched(None, role);
        child.node.visibility = visibility;
        totals.record(origin, &mut child);
        assert_eq!(totals.dialog_covers_page, expected);
    }

    #[rstest]
    #[case::none(&[], Completeness::Complete, 0)]
    #[case::a_failure(&[RoleFailure::Failed], Completeness::Complete, 1)]
    #[case::a_timeout(&[RoleFailure::Failed, RoleFailure::TimedOut], Completeness::OutOfTime, 2)]
    fn a_timed_out_role_call_makes_the_read_run_out_of_time(
        #[case] failures: &[RoleFailure],
        #[case] expected: Completeness,
        #[case] count: usize,
    ) {
        let mut totals = WalkTotals::default();
        for &failure in failures {
            let mut element = fetched(None, AtspiRole::LABEL);
            element.unknown_roles.add(failure);
            totals.record(Origin::root(Within::Window), &mut element);
        }
        assert_eq!(totals.unknown_roles.count(), count);
        assert_eq!(totals.unknown_roles.completeness(Completeness::Complete), expected);
    }

    #[rstest]
    fn each_element_takes_its_children_in_reading_order() {
        let at = |text: &str, y: i32| {
            let mut element = fetched(Some(text), AtspiRole::LABEL);
            element.rect = Some(Rect {
                x: 0,
                y,
                width: 10,
                height: 10,
            });
            element
        };
        let mut arena = Arena::default();
        arena.push(None, fetched(None, AtspiRole::FRAME), ChildOrder::ByPosition);
        arena.push(Some(0), at("a", 0), ChildOrder::ByPosition);
        arena.push(Some(0), at("b", 10), ChildOrder::InTreeOrder);
        // GTK 3 lists the children of a grid in reverse order.
        arena.push(Some(1), at("a2", 10), ChildOrder::ByPosition);
        arena.push(Some(1), at("a1", 0), ChildOrder::ByPosition);
        arena.push(Some(2), at("b2", 10), ChildOrder::InTreeOrder);
        arena.push(Some(2), at("b1", 0), ChildOrder::InTreeOrder);
        let window = arena.into_tree();
        let texts = |node: &Node| -> Vec<String> {
            node.children.iter().filter_map(|child| child.text.clone()).collect()
        };
        assert_eq!(texts(&window), ["a", "b"]);
        assert_eq!(texts(&window.children[0]), ["a1", "a2"]);
        assert_eq!(texts(&window.children[1]), ["b2", "b1"], "a document keeps its order");
    }

    #[rstest]
    fn a_window_with_one_child_keeps_it() {
        let mut arena = Arena::default();
        arena.push(None, fetched(None, AtspiRole::FRAME), ChildOrder::ByPosition);
        arena.push(Some(0), fetched(Some("a"), AtspiRole::LABEL), ChildOrder::ByPosition);
        let window = arena.into_tree();
        assert_eq!(window.children.len(), 1);
    }
}
