//! Reads a document from one listing of its elements.

use std::collections::HashMap;

use atuin_common::string::insert_before_chars;
use futures::future;
use futures::stream::{self, StreamExt as _};
use tokio::time::Instant;

use super::super::bus::{Bus, IN_FLIGHT, Object, Subtree};
use super::super::normalize::{EMBEDDED, Layout, name_labels_children};
use super::super::quirks::{self, WebElement};
use super::super::roles::{AtspiRole, Within};
use super::budget::ListingBudget;
use super::element::{RoleFailure, UnknownRoles, answered_role, classify_web_element, option_mark};
use super::fetch::{Indexed, optional};
use super::flat::{
    Flat, SubtreeChildren, Subtrees, TreeParents, assemble_rendered, parents_and_depth,
};
use crate::backend::{Error, Mark, Node, Role, Visibility};
use crate::content::{has_words, uses_name};
use crate::layout::Frame;
use crate::urls::is_visitable;

/// Returned internally when a listing round reaches its deadline.
struct OutOfTime;

/// Whether the page leaves room for a space between two touching children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gap {
    Space,
    Touching,
}

/// The outcome of trying to read a document from a single AT-SPI `Collection` listing.
pub enum ListingOutcome {
    /// The listing completed within the node and time limits.
    Listed(Listed),
    /// The document couldn't be listed, so the caller should fall back to walking the document.
    ///
    /// This happens when listing is unsupported, or when the document is too large, too deep, or
    /// inconsistent.
    Fallback,
    /// The read deadline expired during listing, so the caller should stop reading this
    /// document and report [`Completeness::OutOfTime`](crate::backend::Completeness::OutOfTime).
    OutOfTime,
}

/// The elements of a document listing, each at its index.
struct Elements<'a> {
    objects: &'a [Object],
    shapes: &'a [Shape],
    subtrees: &'a Subtrees,
}

/// Where two children of `parent` meet, at `seam.offset` in the parent's text.
struct Junction {
    parent: usize,
    before: usize,
    after: usize,
    seam: quirks::Seam,
}

/// Whether each element of a listing is readable: its own role is known and readable, and its
/// parent is readable.
fn readable_elements(shapes: &[Shape], parents: &[Option<usize>]) -> Vec<bool> {
    let mut readable = vec![false; shapes.len()];
    update_readable(shapes, parents, &mut readable);
    readable
}

/// Recomputes `readable` in place from `shapes` and `parents`.
fn update_readable(shapes: &[Shape], parents: &[Option<usize>], readable: &mut [bool]) {
    // A parent always comes before its children, so one pass settles every element.
    for index in 0..shapes.len() {
        let shape = &shapes[index];
        let own = shape.answer.is_ok() && shape.role.is_readable();
        readable[index] = own && parents[index].is_none_or(|parent| readable[parent]);
    }
}

/// Counts elements under readable parents whose role or web-element lookup failed.
fn collect_unknown_roles(
    shapes: &[Shape],
    parents: &[Option<usize>],
    readable: &[bool],
) -> UnknownRoles {
    let mut unknown_roles = UnknownRoles::default();
    for (index, shape) in shapes.iter().enumerate() {
        if parents[index].is_none_or(|parent| readable[parent])
            && let Err(failure) = shape.answer
        {
            unknown_roles.add(failure);
        }
    }
    unknown_roles
}

/// The junctions between the children of `parents` where Chromium may have left out a blank.
fn junctions(
    elements: &Elements<'_>,
    parents: &[usize],
    lengths: &HashMap<usize, usize>,
    content: &[Content],
) -> Vec<Junction> {
    let mut junctions = Vec::new();
    let mut children = Vec::new();
    let mut pieces = Vec::new();
    for &parent in parents {
        children.clear();
        children.extend(elements.subtrees.children(parent));
        pieces.clear();
        let mut all_resolved = true;
        for &child in &children {
            if elements.shapes[child].is_run() {
                let Some(&characters) = lengths.get(&child) else {
                    all_resolved = false;
                    break;
                };
                pieces.push(quirks::Piece::Run { characters });
            } else {
                let text = content[child].text.as_deref();
                pieces.push(quirks::Piece::Embedded { text });
            }
        }
        if !all_resolved {
            continue;
        }
        let text = content[parent].text.as_deref().unwrap_or_default();
        let Some(seams) = quirks::seams(text, &pieces) else {
            continue;
        };
        junctions.extend(seams.into_iter().map(|seam| Junction {
            parent,
            before: children[seam.before],
            after: children[seam.after],
            seam,
        }));
    }
    junctions
}

/// Builds the tree of a document from the shapes and the content of its listing.
///
/// Nodes whose role lookup failed are marked [`Visibility::Hidden`], non-visitable URLs are
/// omitted from serialized nodes, and children of unreadable or unknown-role nodes are dropped
/// so listed trees match walked trees.
fn assemble_listing(shapes: &[Shape], content: Vec<Content>) -> Option<Node> {
    let listing = shapes.iter().zip(content).map(|(shape, content)| Flat {
        node: Node {
            role: shape.role,
            native_role: shape.atspi().map(AtspiRole::native_name).unwrap_or_default(),
            url: content.url.filter(|url| is_visitable(url)),
            visibility: if shape.answer.is_ok() {
                Visibility::Showing
            } else {
                Visibility::Hidden
            },
            name: content.name,
            text: content.text,
            heading_level: content.heading_level,
            mark: content.mark,
            ..Node::default()
        },
        children: shape.children,
    });
    assemble_rendered(listing).ok()
}

/// A document that was read from a listing of its elements.
pub struct Listed {
    pub document: Node,
    /// The raw URL of the listed root document, preserved for `BrowserUi` classification before
    /// non-visitable URLs are filtered out of `Reading.url`.
    pub url: Option<String>,
    /// How many elements the document has, the document included.
    pub nodes: usize,
    /// The elements that did not tell their role, which the document leaves out.
    pub unknown_roles: UnknownRoles,
}

/// What places an element of a document listing in the tree.
struct Shape {
    /// The role of the element, or why the element did not tell its role.
    answer: Result<AtspiRole, RoleFailure>,
    role: Role,
    children: usize,
}

impl Shape {
    const fn placeholder() -> Self {
        Self {
            answer: Err(RoleFailure::Failed),
            role: Role::Container,
            children: 0,
        }
    }

    /// The role of the element, when the element answered for it.
    fn atspi(&self) -> Option<AtspiRole> {
        self.answer.ok()
    }

    /// Whether the element is a plain run of text. See
    /// [`normalize::is_run`](crate::platform::linux::normalize::is_run).
    fn is_run(&self) -> bool {
        self.atspi() == Some(AtspiRole::STATIC) && self.children == 0
    }

    /// Whether the element is a check box or a radio button.
    fn is_option(&self) -> bool {
        self.atspi().is_some_and(|atspi| atspi.is_option(Within::Document))
    }
}

/// The [`Layout`] of every element of a document listing that has text and plain-text runs.
struct Layouts(Vec<Option<Layout>>);

impl Layouts {
    fn new(shapes: &[Shape], subtrees: &Subtrees, content: &[Content]) -> Self {
        let layouts = content.iter().zip(shapes).enumerate().map(|(index, (content, shape))| {
            if shape.children == 0 {
                return None;
            }
            let text = content.text.as_deref()?;
            let runs = subtrees.children(index).filter(|&child| shapes[child].is_run()).count();
            if runs == 0 {
                return None;
            }
            Some(Layout::of(text, shape.children, runs))
        });
        Self(layouts.collect())
    }

    fn of(&self, index: usize) -> Option<Layout> {
        self.0[index]
    }
}

/// What a readable element of a document listing holds.
#[derive(Default)]
struct Content {
    /// The URL, when the element is a document, such as the listed root or a nested frame.
    url: Option<String>,
    name: String,
    text: Option<String>,
    heading_level: Option<u8>,
    mark: Mark,
}

/// Reads documents from listings of their elements, within the limits of one read.
pub struct Listing<'a> {
    bus: &'a Bus,
    deadline: Instant,
    /// The elements that the listing may add below the document.
    budget: &'a ListingBudget,
    /// How deep the tree of the document may nest, with the document at depth 0.
    max_depth: usize,
}

impl<'a> Listing<'a> {
    pub const fn new(
        bus: &'a Bus,
        deadline: Instant,
        budget: &'a ListingBudget,
        max_depth: usize,
    ) -> Self {
        Self {
            bus,
            deadline,
            budget,
            max_depth,
        }
    }
}

impl Listing<'_> {
    /// Reads the whole of `document`, whose role is `role`, from one listing of its elements.
    ///
    /// The listing makes every element known at once, so each round of calls goes out for all
    /// elements together, and only readable elements are asked for text.
    pub async fn read_document(&self, document: &Object, role: AtspiRole) -> ListingOutcome {
        if Instant::now() >= self.deadline {
            return ListingOutcome::OutOfTime;
        }
        let available = self.budget.available();
        let objects =
            match tokio::time::timeout_at(self.deadline, self.bus.subtree(document, available))
                .await
            {
                Err(_) => return ListingOutcome::OutOfTime,
                Ok(Ok(Subtree::Complete(objects))) => objects,
                Ok(Ok(Subtree::Exceeded)) => return ListingOutcome::Fallback,
                Ok(Err(Error::NoAnswer)) if Instant::now() >= self.deadline => {
                    return ListingOutcome::OutOfTime;
                }
                Ok(Err(_)) => return ListingOutcome::Fallback,
            };
        let Some(reservation) = self.budget.reserve(objects.len() - 1) else {
            return ListingOutcome::Fallback;
        };
        let objects = &objects;
        // The listing starts with the document itself.
        let mut shapes = Vec::with_capacity(objects.len());
        shapes.resize_with(objects.len(), Shape::placeholder);
        if self
            .stream_each(
                0..objects.len(),
                |index| self.fetch_shape(&objects[index], (index == 0).then_some(role)),
                |index, shape| shapes[index] = shape,
            )
            .await
            .is_err()
        {
            return ListingOutcome::OutOfTime;
        }
        let Ok(TreeParents { parents, max_depth }) =
            parents_and_depth(shapes.iter().map(|shape| shape.children))
        else {
            return ListingOutcome::Fallback;
        };
        if max_depth > self.max_depth {
            return ListingOutcome::Fallback;
        }
        if Instant::now() >= self.deadline {
            return ListingOutcome::OutOfTime;
        }
        let mut readable = readable_elements(&shapes, &parents);
        if self.mark_web_terminals(objects, &mut shapes, &readable).await.is_err() {
            return ListingOutcome::OutOfTime;
        }
        update_readable(&shapes, &parents, &mut readable);
        let unknown_roles = collect_unknown_roles(&shapes, &parents, &readable);

        let subtrees = Subtrees::new(&parents);
        let elements = Elements {
            objects,
            shapes: &shapes,
            subtrees: &subtrees,
        };
        // Chromium repeats a plain run of text inside the text of its parent. The text of the
        // parent tells whether a run needs a call of its own, so the runs come second.
        let mut content: Vec<Content> = Vec::new();
        content.resize_with(objects.len(), Content::default);
        let non_runs =
            (0..objects.len()).filter(|&index| readable[index] && !shapes[index].is_run());
        if self.fetch_contents_into(&elements, non_runs, &mut content).await.is_err() {
            return ListingOutcome::OutOfTime;
        }
        let layouts = Layouts::new(&shapes, &subtrees, &content);
        let runs = (0..objects.len()).filter(|&index| {
            readable[index]
                && shapes[index].is_run()
                && parents[index]
                    .is_none_or(|parent| layouts.of(parent) != Some(Layout::RunsInText))
        });
        if self.fetch_contents_into(&elements, runs, &mut content).await.is_err() {
            return ListingOutcome::OutOfTime;
        }
        if self.restore_blanks(&elements, &layouts, &mut content).await.is_err() {
            return ListingOutcome::OutOfTime;
        }
        let root_url = content.first().and_then(|root| root.url.clone());
        let Some(document) = assemble_listing(&shapes, content) else {
            return ListingOutcome::Fallback;
        };
        reservation.keep();
        ListingOutcome::Listed(Listed {
            document,
            url: root_url,
            nodes: objects.len(),
            unknown_roles,
        })
    }

    /// Classifies candidate elements inside readable subtrees as web terminals or standalone
    /// live regions. See [`classify_web_element`].
    async fn mark_web_terminals(
        &self,
        objects: &[Object],
        shapes: &mut [Shape],
        readable: &[bool],
    ) -> Result<(), OutOfTime> {
        let candidates: Vec<usize> = (0..shapes.len())
            .filter(|&index| {
                readable[index] && shapes[index].atspi().is_some_and(quirks::may_be_web_terminal)
            })
            .collect();
        if candidates.is_empty() {
            return Ok(());
        }
        self.stream_each(
            candidates,
            |index| classify_web_element(self.bus, &objects[index]),
            |index, outcome| {
                let shape = &mut shapes[index];
                match outcome {
                    Ok(WebElement::Terminal) => shape.role = Role::Terminal,
                    Ok(WebElement::LiveRegion) => shape.role = Role::Controls,
                    Ok(WebElement::Normal) => {}
                    Err(failure) => {
                        shape.answer = Err(failure);
                        shape.role = Role::Container;
                    }
                }
            },
        )
        .await
    }

    /// Fetches the content of the elements at `indices` directly into `content`.
    async fn fetch_contents_into(
        &self,
        elements: &Elements<'_>,
        indices: impl IntoIterator<Item = usize>,
        content: &mut [Content],
    ) -> Result<(), OutOfTime> {
        self.stream_each(
            indices,
            |index| self.fetch_content(&elements.objects[index], &elements.shapes[index]),
            |index, value| content[index] = value,
        )
        .await
    }

    /// Puts back the blanks that Chromium leaves out of the text of an element, where the
    /// page shows them between two of the element's children. See [`quirks::Piece`].
    async fn restore_blanks(
        &self,
        elements: &Elements<'_>,
        layouts: &Layouts,
        content: &mut [Content],
    ) -> Result<(), OutOfTime> {
        // Only an element that repeats its runs inside its own text can lose a blank there.
        let parents_with_runs: Vec<usize> = (0..elements.objects.len())
            .filter(|&index| {
                layouts.of(index) == Some(Layout::RunsInText)
                    && content[index].text.as_ref().is_some_and(|text| {
                        quirks::may_lack_blanks(text, elements.shapes[index].children)
                    })
            })
            .collect();
        if parents_with_runs.is_empty() {
            return Ok(());
        }
        let lengths = self.run_lengths(elements, &parents_with_runs).await?;
        let junctions = junctions(elements, &parents_with_runs, &lengths, content);
        if junctions.is_empty() {
            return Ok(());
        }
        let gaps = self.measure_gaps(elements, &junctions).await?;
        let mut start = 0;
        for group in junctions.chunk_by(|a, b| a.parent == b.parent) {
            let group_gaps = &gaps[start..start + group.len()];
            start += group.len();
            if !group_gaps.contains(&Gap::Space) {
                continue;
            }
            let offsets = group
                .iter()
                .zip(group_gaps)
                .filter(|(_, gap)| **gap == Gap::Space)
                .map(|(junction, _)| junction.seam.offset);
            if let Some(text) = &mut content[group[0].parent].text {
                *text = insert_before_chars(text, ' ', offsets);
            }
        }
        Ok(())
    }

    /// The number of characters of every run of text below `parents`, by index.
    async fn run_lengths(
        &self,
        elements: &Elements<'_>,
        parents: &[usize],
    ) -> Result<HashMap<usize, usize>, OutOfTime> {
        struct ParentRuns<'a> {
            shapes: &'a [Shape],
            subtrees: &'a Subtrees,
            parents: std::slice::Iter<'a, usize>,
            children: Option<SubtreeChildren<'a>>,
        }

        impl Iterator for ParentRuns<'_> {
            type Item = usize;

            fn next(&mut self) -> Option<usize> {
                loop {
                    if let Some(children) = &mut self.children {
                        for child in children {
                            if self.shapes[child].is_run() {
                                return Some(child);
                            }
                        }
                    }
                    let &parent = self.parents.next()?;
                    self.children = Some(self.subtrees.children(parent));
                }
            }
        }

        let runs = ParentRuns {
            shapes: elements.shapes,
            subtrees: elements.subtrees,
            parents: parents.iter(),
            children: None,
        };
        let mut lengths = HashMap::new();
        self.stream_each(
            runs,
            |index| self.bus.character_count(&elements.objects[index]),
            |index, count| {
                if let Some(len) = count.ok().and_then(|n| usize::try_from(n).ok()) {
                    lengths.insert(index, len);
                }
            },
        )
        .await?;
        Ok(lengths)
    }

    /// Measures whether the page shows room for a blank at each junction.
    async fn measure_gaps(
        &self,
        elements: &Elements<'_>,
        junctions: &[Junction],
    ) -> Result<Vec<Gap>, OutOfTime> {
        let mut gaps = vec![Gap::Touching; junctions.len()];
        self.stream_each(
            0..junctions.len(),
            |index| {
                let junction = &junctions[index];
                async move {
                    let (before, after) = future::join(
                        self.bus.character_extents(
                            &elements.objects[junction.before],
                            junction.seam.last,
                        ),
                        self.bus.character_extents(&elements.objects[junction.after], 0),
                    )
                    .await;
                    if before.zip(after).is_some_and(|(before, after)| {
                        Frame::from(before).leaves_room_for(after.into())
                    }) {
                        Gap::Space
                    } else {
                        Gap::Touching
                    }
                }
            },
            |index, gap| gaps[index] = gap,
        )
        .await?;
        Ok(gaps)
    }

    /// Fetches what places an element in the tree. `known_role` is the role of the element
    /// when the caller already has it.
    async fn fetch_shape(&self, object: &Object, known_role: Option<AtspiRole>) -> Shape {
        let role = async {
            match known_role {
                Some(role) => Ok(role),
                None => answered_role(self.bus.role(object).await),
            }
        };
        let (answer, children) = future::join(role, self.bus.child_count(object)).await;
        Shape {
            answer,
            role: answer.map_or(Role::Container, AtspiRole::role),
            children: children.unwrap_or(0),
        }
    }

    /// Fetches what a readable element holds.
    async fn fetch_content(&self, object: &Object, shape: &Shape) -> Content {
        if shape.role == Role::Secret {
            return Content::default();
        }
        let (text, heading_level, state, url) = future::join4(
            optional(
                (shape.role != Role::Row).then_some(async { self.bus.text(object).await.ok() }),
            ),
            optional((shape.role == Role::Heading).then(|| self.bus.heading_level(object))),
            optional(shape.is_option().then_some(async { self.bus.state(object).await.ok() })),
            optional(
                (shape.role == Role::Document)
                    .then(|| self.bus.document_url(object, quirks::DOCUMENT_URL_ATTRIBUTES)),
            ),
        )
        .await;
        let mut text = text;
        if shape.role == Role::ListItem
            && let Some(text) = &mut text
        {
            quirks::strip_list_bullet(text);
        }
        let needs_name = text.as_deref().is_none_or(|text| {
            !text.split(EMBEDDED).any(has_words) && !name_labels_children(shape.role, text)
        });
        let name = if needs_name && uses_name(shape.role) {
            self.bus.name(object).await.unwrap_or_default()
        } else {
            String::new()
        };
        Content {
            url,
            name,
            text,
            heading_level,
            mark: state.map_or(Mark::None, option_mark),
        }
    }

    /// Runs `fetch` concurrently for `indices` up to [`IN_FLIGHT`] at a time, passing each
    /// result to `on_result` as it completes and aborting if [`deadline`](Self::deadline)
    /// expires.
    async fn stream_each<T, F>(
        &self,
        indices: impl IntoIterator<Item = usize>,
        fetch: impl Fn(usize) -> F,
        mut on_result: impl FnMut(usize, T),
    ) -> Result<(), OutOfTime>
    where
        F: Future<Output = T>,
    {
        let mut stream = stream::iter(indices)
            .map(|index| {
                let result = fetch(index);
                async move {
                    Indexed {
                        index,
                        value: result.await,
                    }
                }
            })
            .buffer_unordered(IN_FLIGHT);
        tokio::time::timeout_at(self.deadline, async {
            while let Some(Indexed { index, value }) = stream.next().await {
                on_result(index, value);
            }
        })
        .await
        .map_err(|_| OutOfTime)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn shape(atspi: Option<AtspiRole>, children: usize) -> Shape {
        Shape {
            answer: atspi.ok_or(RoleFailure::Failed),
            role: atspi.map_or(Role::Container, AtspiRole::role),
            children,
        }
    }

    fn content(text: Option<&str>) -> Content {
        Content {
            text: text.map(str::to_owned),
            ..Content::default()
        }
    }

    #[rstest]
    fn an_element_without_a_role_is_read_as_nothing() {
        let shapes = [
            shape(Some(AtspiRole::DOCUMENT_WEB), 2),
            shape(None, 1),
            shape(Some(AtspiRole::PARAGRAPH), 0),
            shape(Some(AtspiRole::PARAGRAPH), 0),
        ];
        let parents = [None, Some(0), Some(1), Some(0)];
        assert_eq!(readable_elements(&shapes, &parents), [true, false, false, true]);
    }

    /// The shape of xterm.js in VS Code: the terminal element, its accessibility tree, and a row.
    #[rstest]
    fn a_terminal_is_read_as_nothing() {
        let mut terminal = shape(Some(AtspiRole::SECTION), 1);
        terminal.role = Role::Terminal;
        let shapes = [
            shape(Some(AtspiRole::DOCUMENT_WEB), 2),
            terminal,
            shape(Some(AtspiRole::SECTION), 1),
            shape(Some(AtspiRole::LIST_ITEM), 0),
            shape(Some(AtspiRole::PARAGRAPH), 0),
        ];
        let parents = [None, Some(0), Some(1), Some(2), Some(0)];
        assert_eq!(readable_elements(&shapes, &parents), [true, false, false, false, true]);
    }

    #[rstest]
    fn assemble_listing_hides_unknown_roles_and_drops_unreadable_subtrees() {
        let mut terminal = shape(Some(AtspiRole::SECTION), 1);
        terminal.role = Role::Terminal;
        let mut live_region = shape(Some(AtspiRole::SECTION), 1);
        live_region.role = Role::Controls;
        let shapes = [
            shape(Some(AtspiRole::DOCUMENT_WEB), 4),
            shape(None, 1),
            shape(Some(AtspiRole::PARAGRAPH), 0),
            terminal,
            shape(Some(AtspiRole::LIST_ITEM), 0),
            live_region,
            shape(Some(AtspiRole::PARAGRAPH), 0),
            shape(Some(AtspiRole::PARAGRAPH), 0),
        ];
        let contents = vec![
            content(None),
            content(None),
            content(Some("secret inside unknown")),
            content(None),
            content(Some("shell output")),
            content(None),
            content(Some("live status")),
            content(Some("visible paragraph")),
        ];
        let doc = assemble_listing(&shapes, contents).expect("listing assembles");
        assert_eq!(doc.children.len(), 4);

        // Unknown-role node is hidden and has its children dropped.
        assert_eq!(doc.children[0].visibility, Visibility::Hidden);
        assert!(doc.children[0].children.is_empty());

        // Terminal node stays showing as a marker leaf, with its subtree dropped.
        assert_eq!(doc.children[1].role, Role::Terminal);
        assert_eq!(doc.children[1].visibility, Visibility::Showing);
        assert!(doc.children[1].children.is_empty());

        // Standalone live-region (Controls) keeps its leaf role and drops its subtree.
        assert_eq!(doc.children[2].role, Role::Controls);
        assert!(doc.children[2].children.is_empty());

        // Readable sibling keeps its content.
        assert_eq!(doc.children[3].role, Role::Paragraph);
        assert_eq!(doc.children[3].text.as_deref(), Some("visible paragraph"));
    }

    #[rstest]
    #[case::visitable_root_and_iframe(
        Some("https://atuin.sh/docs"),
        Some("https://embed.example/widget"),
        Some("https://atuin.sh/docs"),
        Some("https://embed.example/widget")
    )]
    #[case::non_visitable_root_and_iframe(
        Some("chrome://omnibox-popup.top-chrome/"),
        Some("about:blank"),
        None,
        None
    )]
    #[case::browser_settings_root_visitable_iframe(
        Some("chrome://settings/"),
        Some("https://docs.example/help"),
        None,
        Some("https://docs.example/help")
    )]
    #[case::visitable_root_devtools_iframe(
        Some("file:///tmp/notes.html"),
        Some("devtools://devtools/bundled/inspector.html"),
        Some("file:///tmp/notes.html"),
        None
    )]
    fn assemble_listing_keeps_only_visitable_urls_on_nodes(
        #[case] root_url: Option<&str>,
        #[case] iframe_url: Option<&str>,
        #[case] expected_root_url: Option<&str>,
        #[case] expected_iframe_url: Option<&str>,
    ) {
        let shapes =
            [shape(Some(AtspiRole::DOCUMENT_WEB), 1), shape(Some(AtspiRole::DOCUMENT_WEB), 0)];
        let contents = vec![
            Content {
                url: root_url.map(str::to_owned),
                ..Content::default()
            },
            Content {
                url: iframe_url.map(str::to_owned),
                ..Content::default()
            },
        ];
        let doc = assemble_listing(&shapes, contents).expect("listing assembles");
        assert_eq!(doc.url.as_deref(), expected_root_url);
        assert_eq!(doc.children[0].url.as_deref(), expected_iframe_url);
    }

    #[rstest]
    fn update_readable_and_unknown_roles_reflect_post_classification_mutations() {
        use crate::backend::Completeness;

        // Tree:
        // 0: Document (3 children: 1, 4, 6)
        // 1: Section -> later reclassified as Terminal (1 child: 2)
        //   2: Unknown-role node inside Terminal (1 child: 3) -- ignored once 1 is Terminal
        //     3: Paragraph
        // 4: Section -> later fails web-element lookup with TimedOut (1 child: 5)
        //   5: Paragraph
        // 6: Unknown-role node directly under Document with Failed (0 children)
        let mut shapes = [
            shape(Some(AtspiRole::DOCUMENT_WEB), 3),
            shape(Some(AtspiRole::SECTION), 1),
            shape(None, 1),
            shape(Some(AtspiRole::PARAGRAPH), 0),
            shape(Some(AtspiRole::SECTION), 1),
            shape(Some(AtspiRole::PARAGRAPH), 0),
            shape(None, 0),
        ];
        let parents = [None, Some(0), Some(1), Some(2), Some(0), Some(4), Some(0)];

        let mut readable = readable_elements(&shapes, &parents);
        assert_eq!(readable, [true, true, false, false, true, true, false]);

        // Before classification, both node 2 (parent 1 is readable) and node 6 count as unknown.
        let before = collect_unknown_roles(&shapes, &parents, &readable);
        assert_eq!(before.count(), 2);
        assert!(!before.timed_out());
        assert_eq!(before.completeness(Completeness::Complete), Completeness::Complete);

        // Apply web-terminal classification outcomes and recompute readability.
        shapes[1].role = Role::Terminal;
        shapes[4].answer = Err(RoleFailure::TimedOut);
        shapes[4].role = Role::Container;
        update_readable(&shapes, &parents, &mut readable);
        assert_eq!(readable, [true, false, false, false, false, false, false]);

        // Node 2 is now inside an unreadable terminal subtree so it is excluded; node 4 (TimedOut)
        // and node 6 (Failed) both sit under the readable root document and are counted.
        let after = collect_unknown_roles(&shapes, &parents, &readable);
        assert_eq!(after.count(), 2);
        assert!(after.timed_out());
        assert_eq!(after.completeness(Completeness::Complete), Completeness::OutOfTime);
    }
}
