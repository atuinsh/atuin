//! Rebuilds a tree from its elements in depth-first order.

use crate::backend::Node;

/// One element of a depth-first listing.
#[derive(Debug, Default)]
pub struct Flat {
    /// The element without its children.
    pub node: Node,
    /// How many of the elements that follow are children of this element.
    pub children: usize,
}

/// The listing does not describe one whole tree.
#[derive(Debug, PartialEq, Eq)]
pub struct Inconsistent;

/// The parent map and maximum depth of a depth-first listing.
#[derive(Debug, PartialEq, Eq)]
pub struct TreeParents {
    /// For each element, the index of its parent, or `None` for the root.
    pub parents: Vec<Option<usize>>,
    /// How far below the root at depth 0 the deepest element sits.
    pub max_depth: usize,
}

/// Builds the tree that `listing` describes, keeping every element.
///
/// Fails when the child counts ask for more elements than the listing holds, or when elements
/// are left over after the tree is complete.
#[cfg(test)]
pub fn assemble(listing: impl IntoIterator<Item = Flat>) -> Result<Node, Inconsistent> {
    assemble_with(listing, |_| true)
}

/// Builds the tree that `listing` describes, dropping the children of any node for which
/// [`Node::is_rendered`] is false.
///
/// Unreadable or hidden nodes themselves remain as leaves under rendered parents, matching the
/// shape that a breadth-first walk produces.
pub fn assemble_rendered(listing: impl IntoIterator<Item = Flat>) -> Result<Node, Inconsistent> {
    assemble_with(listing, Node::is_rendered)
}

fn assemble_with(
    listing: impl IntoIterator<Item = Flat>,
    keep_children: impl Fn(&Node) -> bool,
) -> Result<Node, Inconsistent> {
    struct Pending {
        node: Node,
        missing: usize,
        keep_children: bool,
    }

    let mut listing = listing.into_iter();
    let mut open: Vec<Pending> = Vec::new();
    let mut root = None;
    while let Some(mut flat) = listing.next() {
        if root.is_some() {
            return Err(Inconsistent);
        }
        let parent_keeps = open.last().is_none_or(|parent| parent.keep_children);
        let keep = parent_keeps && keep_children(&flat.node);
        if keep {
            // Bound the reservation by the remaining elements that the iterator promises so an
            // inconsistent child count can't trigger a huge allocation.
            let reserve = flat.children.min(listing.size_hint().0);
            flat.node.children.reserve(reserve);
        }
        open.push(Pending {
            node: flat.node,
            missing: flat.children,
            keep_children: keep,
        });
        while let Some(done) = open.pop_if(|top| top.missing == 0) {
            match open.last_mut() {
                Some(parent) => {
                    if parent.keep_children {
                        parent.node.children.push(done.node);
                    }
                    parent.missing -= 1;
                }
                None => root = Some(done.node),
            }
        }
    }
    root.filter(|_| open.is_empty()).ok_or(Inconsistent)
}

/// Finds the parent of every element and the maximum tree depth of a depth-first listing from
/// its child counts.
///
/// The first element is the root and doesn't have a parent. Fails under the same conditions as
/// [`assemble_rendered`].
pub fn parents_and_depth(
    child_counts: impl IntoIterator<Item = usize>,
) -> Result<TreeParents, Inconsistent> {
    struct Open {
        index: usize,
        missing: usize,
    }

    let child_counts = child_counts.into_iter();
    let mut parents = Vec::with_capacity(child_counts.size_hint().0);
    let mut open: Vec<Open> = Vec::new();
    let mut max_depth = 0;
    for (index, missing) in child_counts.enumerate() {
        match open.last_mut() {
            Some(parent) => {
                parents.push(Some(parent.index));
                parent.missing -= 1;
            }
            None if index == 0 => parents.push(None),
            None => return Err(Inconsistent),
        }
        max_depth = max_depth.max(open.len());
        open.push(Open { index, missing });
        while open.pop_if(|top| top.missing == 0).is_some() {}
    }
    if open.is_empty() && !parents.is_empty() {
        Ok(TreeParents { parents, max_depth })
    } else {
        Err(Inconsistent)
    }
}

/// The ends of the subtrees of a depth-first listing, for walking the children of an element.
pub struct Subtrees {
    /// For each element, the index that follows the last element of its subtree.
    ends: Vec<usize>,
}

impl Subtrees {
    /// Finds the subtrees from the parents that [`parents_and_depth`] found.
    pub fn new(parents: &[Option<usize>]) -> Self {
        let mut ends: Vec<usize> = (1..=parents.len()).collect();
        // A child comes after its parent, so a backward pass settles each child first.
        for (index, parent) in parents.iter().enumerate().rev() {
            if let Some(parent) = *parent {
                ends[parent] = ends[parent].max(ends[index]);
            }
        }
        Self { ends }
    }

    /// The indices of the children of the element at `index`, in order.
    pub fn children(&self, index: usize) -> SubtreeChildren<'_> {
        SubtreeChildren {
            ends: &self.ends,
            next: index + 1,
            end: self.ends[index],
        }
    }
}

/// Iterator over the direct child indices of one node in a [`Subtrees`] index.
pub struct SubtreeChildren<'a> {
    ends: &'a [usize],
    next: usize,
    end: usize,
}

impl Iterator for SubtreeChildren<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        if self.next >= self.end {
            return None;
        }
        let child = self.next;
        self.next = self.ends.get(child).copied().unwrap_or(self.end);
        Some(child)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    fn flat(name: &str, children: usize) -> Flat {
        Flat {
            node: Node {
                name: name.to_owned(),
                ..Node::default()
            },
            children,
        }
    }

    /// Writes a tree as nested names, such as `a(b c(d))`.
    fn outline(node: &Node, out: &mut String) {
        out.push_str(&node.name);
        if !node.children.is_empty() {
            out.push('(');
            for (i, child) in node.children.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                outline(child, out);
            }
            out.push(')');
        }
    }

    fn flatten(node: &Node, out: &mut Vec<Flat>) {
        out.push(Flat {
            node: Node {
                children: Vec::new(),
                ..node.clone()
            },
            children: node.children.len(),
        });
        for child in &node.children {
            flatten(child, out);
        }
    }

    fn tree_depth(node: &Node) -> usize {
        node.children.iter().map(|child| 1 + tree_depth(child)).max().unwrap_or(0)
    }

    fn arb_tree() -> impl Strategy<Value = Node> {
        "[a-z]{1,4}"
            .prop_map(|name| Node {
                name,
                ..Node::default()
            })
            .prop_recursive(4, 32, 4, |inner| {
                ("[a-z]{1,4}", prop::collection::vec(inner, 0..4)).prop_map(|(name, children)| {
                    Node {
                        name,
                        children,
                        ..Node::default()
                    }
                })
            })
    }

    #[rstest]
    #[case::leaf(&[("a", 0)], Some("a"))]
    #[case::nested(&[("a", 2), ("b", 0), ("c", 1), ("d", 0)], Some("a(b c(d))"))]
    #[case::deep_then_sibling(&[("a", 2), ("b", 1), ("c", 1), ("d", 0), ("e", 0)], Some("a(b(c(d)) e)"))]
    #[case::too_few_elements(&[("a", 2), ("b", 0)], None)]
    #[case::left_over_elements(&[("a", 1), ("b", 0), ("c", 0)], None)]
    #[case::empty(&[], None)]
    fn listings_become_trees(#[case] listing: &[(&str, usize)], #[case] expected: Option<&str>) {
        let tree = assemble(listing.iter().map(|&(name, children)| flat(name, children)));
        let written = tree.map(|root| {
            let mut out = String::new();
            outline(&root, &mut out);
            out
        });
        assert_eq!(written.as_deref().ok(), expected);
    }

    #[rstest]
    #[case::leaf(&[0], Some((&[None][..], 0)))]
    #[case::nested(&[2, 0, 1, 0], Some((&[None, Some(0), Some(0), Some(2)][..], 2)))]
    #[case::deep_then_sibling(&[2, 1, 1, 0, 0], Some((&[None, Some(0), Some(1), Some(2), Some(0)][..], 3)))]
    #[case::too_few_elements(&[2, 0], None)]
    #[case::left_over_elements(&[1, 0, 0], None)]
    #[case::empty(&[], None)]
    fn child_counts_give_parents_and_depth(
        #[case] child_counts: &[usize],
        #[case] expected: Option<(&[Option<usize>], usize)>,
    ) {
        let found = parents_and_depth(child_counts.iter().copied());
        match (found, expected) {
            (Ok(tree), Some((expected_parents, expected_depth))) => {
                assert_eq!(tree.parents, expected_parents);
                assert_eq!(tree.max_depth, expected_depth);
            }
            (Err(Inconsistent), None) => {}
            _ => panic!("unexpected parents_and_depth result"),
        }
    }

    #[rstest]
    #[case::leaf(&[0], 0, &[])]
    #[case::root(&[2, 1, 1, 0, 0], 0, &[1, 4])]
    #[case::inner(&[3, 2, 0, 0, 0, 1, 0], 1, &[2, 3])]
    #[case::after_a_deep_sibling(&[3, 1, 1, 0, 0, 1, 0], 0, &[1, 4, 5])]
    fn subtrees_give_children(
        #[case] child_counts: &[usize],
        #[case] index: usize,
        #[case] expected: &[usize],
    ) {
        let tree =
            parents_and_depth(child_counts.iter().copied()).expect("the listing is one tree");
        let children: Vec<usize> = Subtrees::new(&tree.parents).children(index).collect();
        assert_eq!(children, expected);
    }

    fn flat_node(
        name: &str,
        role: crate::backend::Role,
        visibility: crate::backend::Visibility,
        children: usize,
    ) -> Flat {
        Flat {
            node: Node {
                name: name.to_owned(),
                role,
                visibility,
                ..Node::default()
            },
            children,
        }
    }

    #[rstest]
    fn assemble_rendered_keeps_unrendered_leaves_and_drops_their_subtrees() {
        use crate::backend::{Role, Visibility};

        let listing = [
            flat_node("doc", Role::Document, Visibility::Showing, 4),
            // Hidden container with a showing child inside: hidden node stays as a leaf.
            flat_node("hidden", Role::Container, Visibility::Hidden, 1),
            flat_node("inside-hidden", Role::Paragraph, Visibility::Showing, 0),
            // Unreadable terminal with nested readable descendants: terminal stays as a leaf.
            flat_node("term", Role::Terminal, Visibility::Showing, 1),
            flat_node("term-tree", Role::Container, Visibility::Showing, 1),
            flat_node("term-line", Role::Paragraph, Visibility::Showing, 0),
            // Secret field with a child: secret stays as a leaf.
            flat_node("pwd", Role::Secret, Visibility::Showing, 1),
            flat_node("pwd-child", Role::Paragraph, Visibility::Showing, 0),
            // Rendered container keeps its rendered children.
            flat_node("body", Role::Container, Visibility::Showing, 1),
            flat_node("visible", Role::Paragraph, Visibility::Showing, 0),
        ];
        let root = assemble_rendered(listing).expect("listing assembles");
        let mut out = String::new();
        outline(&root, &mut out);
        assert_eq!(out, "doc(hidden term pwd body(visible))");
    }

    #[rstest]
    #[case::hidden_root(crate::backend::Role::Document, crate::backend::Visibility::Hidden)]
    #[case::unreadable_root(crate::backend::Role::Terminal, crate::backend::Visibility::Showing)]
    fn assemble_rendered_drops_children_of_unrendered_root(
        #[case] role: crate::backend::Role,
        #[case] visibility: crate::backend::Visibility,
    ) {
        use crate::backend::{Role, Visibility};

        let listing = [
            flat_node("root", role, visibility, 2),
            flat_node("a", Role::Paragraph, Visibility::Showing, 0),
            flat_node("b", Role::Paragraph, Visibility::Showing, 0),
        ];
        let root = assemble_rendered(listing).expect("unrendered root still assembles");
        assert_eq!(root.name, "root");
        assert!(root.children.is_empty());
    }

    #[rstest]
    #[case::truncated_inside_dropped_subtree(vec![
        ("root", crate::backend::Role::Document, crate::backend::Visibility::Showing, 1),
        ("hidden", crate::backend::Role::Container, crate::backend::Visibility::Hidden, 2),
        ("only-one", crate::backend::Role::Paragraph, crate::backend::Visibility::Showing, 0),
    ])]
    #[case::trailing_after_dropped_subtree(vec![
        ("root", crate::backend::Role::Document, crate::backend::Visibility::Showing, 1),
        ("hidden", crate::backend::Role::Container, crate::backend::Visibility::Hidden, 1),
        ("inside", crate::backend::Role::Paragraph, crate::backend::Visibility::Showing, 0),
        ("extra", crate::backend::Role::Paragraph, crate::backend::Visibility::Showing, 0),
    ])]
    fn assemble_rendered_still_rejects_inconsistent_dropped_subtrees(
        #[case] entries: Vec<(&str, crate::backend::Role, crate::backend::Visibility, usize)>,
    ) {
        let listing = entries
            .into_iter()
            .map(|(name, role, visibility, children)| flat_node(name, role, visibility, children));
        assert_eq!(assemble_rendered(listing), Err(Inconsistent));
    }

    proptest! {
        #[rstest]
        fn flattened_trees_round_trip_through_assemble_and_subtrees(tree in arb_tree()) {
            let mut listing = Vec::new();
            flatten(&tree, &mut listing);
            let counts: Vec<usize> = listing.iter().map(|entry| entry.children).collect();

            let parsed = parents_and_depth(counts.iter().copied()).expect("valid listing has parents");
            prop_assert_eq!(parsed.parents.len(), counts.len());
            prop_assert_eq!(parsed.parents[0], None);
            prop_assert_eq!(parsed.max_depth, tree_depth(&tree));
            let subtrees = Subtrees::new(&parsed.parents);
            for (index, &expected_children) in counts.iter().enumerate() {
                let kids: Vec<usize> = subtrees.children(index).collect();
                prop_assert_eq!(kids.len(), expected_children);
                for &child in &kids {
                    prop_assert_eq!(parsed.parents[child], Some(index));
                }
            }

            let rebuilt = assemble(listing).expect("valid listing assembles");
            prop_assert_eq!(rebuilt, tree);

            // Adding a trailing leaf or dropping the last entry makes the listing inconsistent.
            let mut with_extra = counts.clone();
            with_extra.push(0);
            prop_assert_eq!(parents_and_depth(with_extra), Err(Inconsistent));

            let mut truncated = counts;
            truncated.pop();
            prop_assert_eq!(parents_and_depth(truncated), Err(Inconsistent));
        }
    }
}
