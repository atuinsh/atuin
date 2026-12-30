//! Builds an unpruned structural [`Outline`] of a macOS window without fetching text values.

use std::collections::HashSet;
use std::hash::Hash;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use super::element::{
    AttributeNames, Element, Elements, PairKind, elements_of, pair_of, str_of, string_from,
};
use super::quirks::{self, WebElement};
use super::roles::{self, Scope};
use crate::backend::{Completeness, Error, Role};
use crate::layout::Frame;
use crate::outline::{Outline, OutlineEntry, Skip};

/// The time budget for building a diagnostic outline.
const OUTLINE_BUDGET: Duration = Duration::from_secs(5);

/// Maximum traversal depth for outline walks, matching [`super::reader`].
const MAX_DEPTH: usize = 150;

/// The minimal attributes needed to classify and locate elements in an outline, omitting
/// `AXValue`, `AXDescription`, `AXURL`, `AXLoaded`, `AXTitleUIElement`, and `AXHeader`.
#[derive(Clone, Copy)]
enum OutlineAttribute {
    Role,
    Subrole,
    Title,
    Children,
    Position,
    Size,
    ClassList,
}

impl OutlineAttribute {
    const ALL: [Self; 7] = [
        Self::Role,
        Self::Subrole,
        Self::Title,
        Self::Children,
        Self::Position,
        Self::Size,
        Self::ClassList,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Role => "AXRole",
            Self::Subrole => "AXSubrole",
            Self::Title => "AXTitle",
            Self::Children => "AXChildren",
            Self::Position => "AXPosition",
            Self::Size => "AXSize",
            Self::ClassList => "AXDOMClassList",
        }
    }
}

static OUTLINE_ATTRIBUTES: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(OutlineAttribute::ALL.map(OutlineAttribute::name)));

/// One fetched node in an outline walk, ready to record and expand.
struct OutlinedNode<I> {
    entry: OutlineEntry,
    inner: Scope,
    children: I,
}

/// An unfetched element waiting on the depth-first outline stack.
struct OutlineStep<K> {
    element: K,
    /// `None` for the root window, whose clip frame comes from its own fetched frame.
    scope: Option<Scope>,
}

/// Lists the elements of `window` in depth-first pre-order without fetching their text, up to
/// `max_entries` elements.
///
/// # Errors
///
/// Fails with [`Error::NoAnswer`] when `window` does not answer.
pub fn outline(window: &Element, max_entries: usize) -> Result<Outline, Error> {
    let deadline = Instant::now() + OUTLINE_BUDGET;
    walk_outline(window.clone(), max_entries, deadline, Instant::now, fetch_element)
}

/// Walks an element tree rooted at `root` in depth-first pre-order, recording up to `max_entries`
/// entries before `deadline`.
fn walk_outline<K, I>(
    root: K,
    max_entries: usize,
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut fetch: impl FnMut(&K, Option<Scope>) -> Option<OutlinedNode<I>>,
) -> Result<Outline, Error>
where
    K: Eq + Hash + Clone,
    I: DoubleEndedIterator<Item = K>,
{
    if max_entries == 0 {
        return Ok(Outline {
            entries: Vec::new(),
            completeness: Completeness::Truncated,
        });
    }
    let mut entries = Vec::new();
    let mut completeness = Completeness::Complete;
    let mut visited = HashSet::from([root.clone()]);
    let mut stack = vec![OutlineStep {
        element: root,
        scope: None,
    }];
    while let Some(OutlineStep { element, scope }) = stack.pop() {
        if entries.len() >= max_entries {
            completeness = Completeness::Truncated;
            break;
        }
        if now() >= deadline {
            completeness = Completeness::OutOfTime;
            break;
        }
        let Some(node) = fetch(&element, scope) else {
            if entries.is_empty() {
                return Err(Error::NoAnswer);
            }
            if now() >= deadline {
                completeness = Completeness::OutOfTime;
                break;
            }
            continue;
        };
        entries.push(node.entry);
        if node.inner.depth < MAX_DEPTH {
            for child in node.children.rev() {
                if visited.insert(child.clone()) {
                    stack.push(OutlineStep {
                        element: child,
                        scope: Some(node.inner),
                    });
                }
            }
        }
    }
    Ok(Outline {
        entries,
        completeness,
    })
}

/// Fetches the outline attributes of `element` in one batched AX call.
fn fetch_element(element: &Element, scope: Option<Scope>) -> Option<OutlinedNode<Elements>> {
    let values = element.attributes(&OUTLINE_ATTRIBUTES)?;
    let value = |attr: OutlineAttribute| values.get(attr as usize);
    let text = |attr: OutlineAttribute| values.text(attr as usize);
    let role_cf = text(OutlineAttribute::Role)?;
    let subrole_cf = text(OutlineAttribute::Subrole);
    let title_cf = text(OutlineAttribute::Title);
    let children = value(OutlineAttribute::Children).map(|v| elements_of(&v)).unwrap_or_default();
    let position = value(OutlineAttribute::Position).and_then(|v| pair_of(&v, PairKind::Point));
    let size = value(OutlineAttribute::Size).and_then(|v| pair_of(&v, PairKind::Size));
    let frame = position.zip(size).map(|([x, y], [width, height])| Frame {
        x,
        y,
        width,
        height,
    });
    let web_element = value(OutlineAttribute::ClassList)
        .map_or(WebElement::Normal, |classes| quirks::classify_web_element(&classes));
    let scope = scope.unwrap_or_else(|| Scope::root(frame));
    let ax_role = str_of(&role_cf);
    let subrole = subrole_cf.as_ref().map(str_of);
    let title = title_cf.as_ref().map(str_of);
    let read_role =
        roles::role_in(&ax_role, subrole.as_deref(), title.as_deref(), web_element, scope);
    let role =
        read_role.unwrap_or_else(|| roles::role_of(&ax_role, subrole.as_deref(), scope.context));
    let skipped = if quirks::is_out_of_view(frame, scope.clip, scope.context) {
        Some(Skip::OutOfView)
    } else if read_role.is_some_and(Role::is_readable) {
        None
    } else {
        Some(Skip::Unreadable)
    };
    let inner = scope.inside(role, &ax_role, frame);
    let child_count = children.entries();
    Some(OutlinedNode {
        entry: OutlineEntry {
            depth: scope.depth,
            role,
            characters: None,
            frame,
            children: child_count,
            skipped,
            native_role: string_from(&role_cf),
        },
        inner,
        children,
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn make_node<I>(
        id: usize,
        scope: Option<Scope>,
        child_count: usize,
        children: I,
    ) -> OutlinedNode<I> {
        let scope = scope.unwrap_or_else(|| Scope::root(None));
        let inner = scope.inside(Role::Container, "AXGroup", None);
        OutlinedNode {
            entry: OutlineEntry {
                depth: scope.depth,
                native_role: format!("node-{id}"),
                role: Role::Container,
                characters: None,
                frame: None,
                children: child_count,
                skipped: None,
            },
            inner,
            children,
        }
    }

    #[rstest]
    fn outline_attributes_are_listed_in_order_and_omit_value() {
        for (index, attr) in OutlineAttribute::ALL.into_iter().enumerate() {
            assert_eq!(attr as usize, index);
            assert_ne!(attr.name(), "AXValue");
            assert_ne!(attr.name(), "AXDescription");
        }
    }

    /// Requesting zero entries returns a truncated empty outline without calling `fetch`.
    #[rstest]
    fn max_entries_zero_returns_truncated_without_fetching() {
        let start = Instant::now();
        let outline = walk_outline(
            0_usize,
            0,
            start + OUTLINE_BUDGET,
            || start,
            |_, _| -> Option<OutlinedNode<std::iter::Empty<usize>>> {
                panic!("fetch must not be called when max_entries is zero")
            },
        )
        .expect("zero max_entries succeeds");

        assert!(outline.entries.is_empty());
        assert_eq!(outline.completeness, Completeness::Truncated);
    }

    /// A wide tree truncates in pre-order and keeps the first children without fetching later ones.
    #[rstest]
    fn wide_tree_truncates_in_preorder_keeping_first_entries() {
        let start = Instant::now();
        let mut fetched = Vec::new();
        let outline = walk_outline(
            0_usize,
            10,
            start + OUTLINE_BUDGET,
            || start,
            |&id, scope| {
                fetched.push(id);
                let children = if id == 0 {
                    1..21
                } else {
                    0..0
                };
                let count = children.len();
                Some(make_node(id, scope, count, children))
            },
        )
        .expect("wide tree outline");

        assert_eq!(outline.completeness, Completeness::Truncated);
        assert_eq!(fetched, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let roles: Vec<_> =
            outline.entries.iter().map(|entry| entry.native_role.as_str()).collect();
        assert_eq!(roles, [
            "node-0", "node-1", "node-2", "node-3", "node-4", "node-5", "node-6", "node-7",
            "node-8", "node-9",
        ]);
    }

    /// A branching tree truncates in depth-first pre-order, recording depths accurately and
    /// avoiding fetches of unvisited sibling subtrees.
    #[rstest]
    fn deep_tree_truncates_in_preorder() {
        let start = Instant::now();
        let mut fetched = Vec::new();
        // Tree: 0 -> [1 -> [3, 4], 2 -> [5]].
        let outline = walk_outline(
            0_usize,
            4,
            start + OUTLINE_BUDGET,
            || start,
            |&id, scope| {
                fetched.push(id);
                let children: &[usize] = match id {
                    0 => &[1, 2],
                    1 => &[3, 4],
                    2 => &[5],
                    _ => &[],
                };
                Some(make_node(id, scope, children.len(), children.iter().copied()))
            },
        )
        .expect("deep tree outline");

        assert_eq!(outline.completeness, Completeness::Truncated);
        assert_eq!(fetched, [0, 1, 3, 4]);
        let depths: Vec<_> = outline.entries.iter().map(|entry| entry.depth).collect();
        assert_eq!(depths, [0, 1, 2, 2]);
    }

    /// Cycles back to ancestors or self are skipped so the walk terminates with `Complete`.
    #[rstest]
    fn cycles_do_not_loop_and_complete_cleanly() {
        let start = Instant::now();
        let outline = walk_outline(
            0_usize,
            32,
            start + OUTLINE_BUDGET,
            || start,
            |&id, scope| {
                let children: &[usize] = match id {
                    0 => &[1],
                    1 => &[0, 1, 2],
                    2 => &[1, 0],
                    _ => &[],
                };
                Some(make_node(id, scope, children.len(), children.iter().copied()))
            },
        )
        .expect("cyclic outline");

        assert_eq!(outline.completeness, Completeness::Complete);
        let roles: Vec<_> =
            outline.entries.iter().map(|entry| entry.native_role.as_str()).collect();
        assert_eq!(roles, ["node-0", "node-1", "node-2"]);
    }

    /// Chains deeper than `MAX_DEPTH` stop descending at depth `MAX_DEPTH - 1`.
    #[rstest]
    fn depth_stops_at_max_depth() {
        let start = Instant::now();
        let outline = walk_outline(
            0_usize,
            MAX_DEPTH * 2,
            start + OUTLINE_BUDGET,
            || start,
            |&id, scope| {
                let next = (id < MAX_DEPTH + 10).then_some(id + 1);
                let count = usize::from(next.is_some());
                Some(make_node(id, scope, count, next.into_iter()))
            },
        )
        .expect("deep chain outline");

        assert_eq!(outline.completeness, Completeness::Complete);
        assert_eq!(outline.entries.len(), MAX_DEPTH);
        assert_eq!(outline.entries.last().map(|entry| entry.depth), Some(MAX_DEPTH - 1));
    }

    /// Passing the deadline before the next fetch or during a failing child fetch ends the walk
    /// with `Completeness::OutOfTime`.
    #[rstest]
    fn deadline_expiry_returns_out_of_time() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(1);
        let mut ticks = 0_usize;
        let outline = walk_outline(
            0_usize,
            10,
            deadline,
            || {
                ticks += 1;
                if ticks <= 2 {
                    start
                } else {
                    deadline
                }
            },
            |&id, scope| {
                let children: &[usize] = match id {
                    0 => &[1, 2],
                    _ => &[],
                };
                Some(make_node(id, scope, children.len(), children.iter().copied()))
            },
        )
        .expect("timed out outline");

        assert_eq!(outline.completeness, Completeness::OutOfTime);
        assert_eq!(outline.entries.len(), 2);

        // A child fetch returning `None` after the deadline also reports `OutOfTime`.
        let expired = std::cell::Cell::new(false);
        let outline = walk_outline(
            0_usize,
            10,
            deadline,
            || {
                if expired.get() {
                    deadline
                } else {
                    start
                }
            },
            |&id, scope| match id {
                0 => Some(make_node(id, scope, 2, [1, 2].into_iter())),
                1 => {
                    expired.set(true);
                    None
                }
                _ => panic!("should stop after child timeout"),
            },
        )
        .expect("post-miss timeout outline");

        assert_eq!(outline.completeness, Completeness::OutOfTime);
        assert_eq!(outline.entries.len(), 1);
    }

    #[rstest]
    fn unresponsive_root_returns_no_answer() {
        let start = Instant::now();
        let err = walk_outline(
            0_usize,
            10,
            start + OUTLINE_BUDGET,
            || start,
            |_, _| -> Option<OutlinedNode<std::iter::Empty<usize>>> { None },
        )
        .unwrap_err();

        assert!(matches!(err, Error::NoAnswer));
    }
}
