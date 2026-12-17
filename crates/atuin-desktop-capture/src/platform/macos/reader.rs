//! Reads a window into a tree of [`Node`]s.

use std::borrow::Cow;
use std::sync::LazyLock;
use std::time::Instant;

use core_foundation::base::CFType;
use core_foundation::boolean::CFBoolean;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_foundation::url::CFURL;

use super::element::{
    AttributeNames, AttributeValues, AxStr, Element, Elements, PairKind, elements_of, is_text,
    pair_of, str_of, string_from, string_of,
};
use super::quirks::{self, Placed, WebElement};
use super::roles::{self, Context, ControlKind, Parent, Scope};
use crate::backend::{Completeness, Extent, Limits, Loading, Node, ReadStats, Role};
use crate::content::{has_words, uses_name};
use crate::layout::{Frame, reading_order};
use crate::urls;

const MAX_DEPTH: usize = 150;

/// The attributes that one batched call fetches for every element. The call returns their
/// values in this order.
#[derive(Clone, Copy)]
enum Attribute {
    Role,
    Subrole,
    Title,
    Value,
    Description,
    Children,
    Position,
    Size,
    Url,
    Loaded,
    TitleElement,
    Header,
    ClassList,
}

impl Attribute {
    const ALL: [Self; 13] = [
        Self::Role,
        Self::Subrole,
        Self::Title,
        Self::Value,
        Self::Description,
        Self::Children,
        Self::Position,
        Self::Size,
        Self::Url,
        Self::Loaded,
        Self::TitleElement,
        Self::Header,
        Self::ClassList,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Role => "AXRole",
            Self::Subrole => "AXSubrole",
            Self::Title => "AXTitle",
            Self::Value => "AXValue",
            Self::Description => "AXDescription",
            Self::Children => "AXChildren",
            Self::Position => "AXPosition",
            Self::Size => "AXSize",
            Self::Url => "AXURL",
            Self::Loaded => "AXLoaded",
            Self::TitleElement => "AXTitleUIElement",
            Self::Header => "AXHeader",
            Self::ClassList => "AXDOMClassList",
        }
    }
}

/// Index of `AXDocument` in [`ROOT_ATTRIBUTES`].
const ROOT_DOCUMENT_INDEX: usize = Attribute::ALL.len();

static ELEMENT_ATTRIBUTES: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(Attribute::ALL.map(Attribute::name)));

static ROOT_ATTRIBUTES: LazyLock<AttributeNames> = LazyLock::new(|| {
    AttributeNames::new([
        Attribute::Role.name(),
        Attribute::Subrole.name(),
        Attribute::Title.name(),
        Attribute::Value.name(),
        Attribute::Description.name(),
        Attribute::Children.name(),
        Attribute::Position.name(),
        Attribute::Size.name(),
        Attribute::Url.name(),
        Attribute::Loaded.name(),
        Attribute::TitleElement.name(),
        Attribute::Header.name(),
        Attribute::ClassList.name(),
        "AXDocument",
    ])
});

static HEADING_ATTRIBUTES: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(["AXTitle", "AXDescription"]));

/// Application-specific reader quirks selected from the window's bundle id.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AppQuirks {
    None,
    Numbers,
}

impl AppQuirks {
    fn for_bundle(bundle_id: Option<&str>) -> Self {
        if quirks::is_numbers(bundle_id) {
            Self::Numbers
        } else {
            Self::None
        }
    }
}

/// The attributes of one element. Strings stay CoreFoundation strings until a read needs them as
/// text.
struct Raw {
    role: CFString,
    subrole: Option<CFString>,
    title: Option<CFString>,
    value: Option<CFType>,
    description: Option<CFString>,
    children: Elements,
    frame: Option<Frame>,
    url: Option<CFURL>,
    /// Whether a web area has finished loading. Other elements do not tell.
    loaded: Option<bool>,
    /// The label that names a control, which is an element of its own.
    title_element: Option<Element>,
    /// The group of a table that holds the headings of its columns, or the heading of a column.
    header: Option<Element>,
    /// Classification of web elements from `AXDOMClassList`.
    web_element: WebElement,
}

impl Raw {
    fn from_values(values: &AttributeValues) -> Option<Self> {
        let value = |attribute: Attribute| values.get(attribute as usize);
        let text = |attribute: Attribute| values.text(attribute as usize);
        let position = value(Attribute::Position).and_then(|v| pair_of(&v, PairKind::Point));
        let size = value(Attribute::Size).and_then(|v| pair_of(&v, PairKind::Size));
        Some(Self {
            role: text(Attribute::Role)?,
            subrole: text(Attribute::Subrole),
            title: text(Attribute::Title),
            value: value(Attribute::Value),
            description: text(Attribute::Description),
            children: value(Attribute::Children).map(|v| elements_of(&v)).unwrap_or_default(),
            frame: position.zip(size).map(|([x, y], [width, height])| Frame {
                x,
                y,
                width,
                height,
            }),
            url: value(Attribute::Url).and_then(|v| v.downcast::<CFURL>()),
            loaded: value(Attribute::Loaded)
                .and_then(|v| v.downcast::<CFBoolean>())
                .map(bool::from),
            title_element: value(Attribute::TitleElement).and_then(Element::from_value),
            header: value(Attribute::Header).and_then(Element::from_value),
            web_element: value(Attribute::ClassList)
                .map_or(WebElement::Normal, |classes| quirks::classify_web_element(&classes)),
        })
    }

    fn role(&self) -> AxStr<'_> {
        str_of(&self.role)
    }

    fn subrole(&self) -> Option<AxStr<'_>> {
        self.subrole.as_ref().map(str_of)
    }

    fn title(&self) -> Option<AxStr<'_>> {
        self.title.as_ref().map(str_of)
    }

    /// The text of an element with `role`, which only runs of text, labels, and fields have.
    fn text_for(&self, role: Role) -> Option<String> {
        if matches!(role, Role::InlineText | Role::Label | Role::Editable) {
            self.value.as_ref().and_then(string_of)
        } else {
            None
        }
    }

    /// The level of a heading, which its value states.
    fn heading_level(&self) -> Option<u8> {
        self.value
            .as_ref()
            .and_then(CFType::downcast::<CFNumber>)
            .and_then(|n| n.to_i32())
            .and_then(|level| u8::try_from(level).ok())
    }

    /// The name of an element without kept children: the paired label, its title, or its
    /// description.
    fn name(&mut self, label: Option<String>, app_quirks: AppQuirks) -> String {
        if let Some(label) = label {
            return label;
        }
        let is_numbers_cell = app_quirks == AppQuirks::Numbers && *self.role() == *"AXCell";
        let title = match (is_numbers_cell, self.title.take()) {
            (true, Some(title)) => quirks::cell_title(string_from(&title)),
            (false, Some(title)) => Some(string_from(&title)),
            (_, None) => None,
        };
        title
            .filter(|title| !title.is_empty())
            .or_else(|| self.description.as_ref().map(string_from))
            .unwrap_or_default()
    }
}

/// The attributes fetched for the root window, including `AXDocument`.
struct RootFetch {
    raw: Raw,
    document_url: Option<String>,
}

/// A built node together with whether it contributes visible rendered content.
struct BuiltNode {
    node: Node,
    has_content: bool,
}

/// Built child nodes together with whether any child contributes visible rendered content.
#[derive(Default)]
struct BuiltChildren {
    nodes: Vec<Node>,
    has_content: bool,
}

/// What a read of a window found.
pub struct WindowRead {
    /// The window and the elements in view inside it.
    pub root: Node,
    pub loading: Loading,
    /// The URL of the window's document or the first visitable web area that the read reached.
    pub url: Option<String>,
    /// How many documents the read reached.
    pub documents: usize,
    pub stats: ReadStats,
}

/// Reads windows into trees, within the limits of one read.
pub struct Reader {
    app_quirks: AppQuirks,
    extent: Extent,
    deadline: Instant,
    max_nodes: usize,
    nodes: usize,
    completeness: Completeness,
    loading: Loading,
    url: Option<String>,
    /// How many documents the walk reached.
    documents: usize,
}

impl Reader {
    /// Reads `window` within `limits`. Returns `None` when the window doesn't answer.
    pub fn read_window(
        window: &Element,
        limits: Limits,
        bundle_id: Option<&str>,
    ) -> Option<WindowRead> {
        let mut reader = Self::new(limits, bundle_id);
        let RootFetch { raw, document_url } = reader.fetch_root(window)?;
        let scope = Scope::root(raw.frame);
        let mut root = reader.node(raw, scope, None).map(|built| built.node).unwrap_or_default();
        root.role = Role::Window;
        // An editor reports its file in `AXDocument`; a browser reports its page on its web area.
        let url = document_url.filter(|url| urls::is_visitable(url)).or(reader.url);
        Some(WindowRead {
            root,
            loading: reader.loading,
            url,
            documents: reader.documents,
            stats: ReadStats {
                nodes: reader.nodes,
                completeness: reader.completeness,
                unknown_roles: 0,
            },
        })
    }

    fn new(limits: Limits, bundle_id: Option<&str>) -> Self {
        Self {
            app_quirks: AppQuirks::for_bundle(bundle_id),
            extent: limits.extent,
            deadline: Instant::now() + limits.budget,
            max_nodes: limits.max_nodes,
            nodes: 0,
            completeness: Completeness::Complete,
            loading: Loading::Finished,
            url: None,
            documents: 0,
        }
    }

    /// Checks whether the read still has budget before making an auxiliary AX call.
    fn has_time(&mut self) -> bool {
        if self.completeness != Completeness::Complete {
            return false;
        }
        if Instant::now() >= self.deadline {
            self.completeness = Completeness::OutOfTime;
            return false;
        }
        true
    }

    /// Records [`Completeness::OutOfTime`] when an AX call returned `None` after the deadline.
    fn check_deadline_after_miss(&mut self) {
        if self.completeness == Completeness::Complete && Instant::now() >= self.deadline {
            self.completeness = Completeness::OutOfTime;
        }
    }

    /// Fetches the root window's attributes together with `AXDocument` in one call.
    fn fetch_root(&mut self, window: &Element) -> Option<RootFetch> {
        let values = self.fetch_values(window, &ROOT_ATTRIBUTES)?;
        let raw = Raw::from_values(&values)?;
        let document_url = values.text(ROOT_DOCUMENT_INDEX).map(|text| string_from(&text));
        Some(RootFetch { raw, document_url })
    }

    /// Fetches the attributes of `element` in one call.
    fn fetch(&mut self, element: &Element) -> Option<Raw> {
        let values = self.fetch_values(element, &ELEMENT_ATTRIBUTES)?;
        Raw::from_values(&values)
    }

    fn fetch_values(
        &mut self,
        element: &Element,
        attributes: &AttributeNames,
    ) -> Option<AttributeValues> {
        if self.nodes >= self.max_nodes {
            self.completeness = Completeness::Truncated;
            return None;
        }
        if Instant::now() >= self.deadline {
            self.completeness = Completeness::OutOfTime;
            return None;
        }
        self.nodes += 1;
        let Some(values) = element.attributes(attributes) else {
            self.check_deadline_after_miss();
            return None;
        };
        Some(values)
    }

    /// Converts a fetched element and its visible descendants. Returns `None` for an element
    /// that is out of view or doesn't carry content.
    ///
    /// `label` is the text of the label that names the element, when the label is an element
    /// of its own.
    fn node(&mut self, mut raw: Raw, scope: Scope, label: Option<String>) -> Option<BuiltNode> {
        let whole_document = self.extent == Extent::Document && scope.context == Context::Document;
        if !whole_document && quirks::is_out_of_view(raw.frame, scope.clip, scope.context) {
            return None;
        }
        if scope.context == Context::Application {
            if let Some(node) = choice(&raw, label.as_deref()) {
                let has_content = has_words(&node.name);
                return Some(BuiltNode { node, has_content });
            }
            // A combo box without a label sits in a format bar, such as TextEdit's font size.
            if *raw.role() == *"AXComboBox" {
                return None;
            }
        }
        let ax_role = str_of(&raw.role);
        let role = roles::role_in(
            &ax_role,
            raw.subrole().as_deref(),
            raw.title().as_deref(),
            raw.web_element,
            scope,
        )?;
        let native_role = roles::native_role(&ax_role);
        if role == Role::Terminal {
            return Some(BuiltNode {
                node: Node {
                    role,
                    native_role,
                    ..Node::default()
                },
                has_content: true,
            });
        }
        if !role.is_readable() {
            return None;
        }
        let inner = scope.inside(role, &ax_role, raw.frame);
        let mark = roles::mark_of(&ax_role, raw.value.as_ref());
        drop(ax_role);
        let url = raw
            .url
            .take()
            .filter(|_| role == Role::Document)
            .map(|url| string_from(&url.get_string()))
            .filter(|url| urls::is_visitable(url));
        if role == Role::Document {
            self.enter_document(&raw, url.as_deref());
        }
        let text = raw.text_for(role);
        let heading_level = if role == Role::Heading {
            raw.heading_level()
        } else {
            None
        };
        let raw_children = std::mem::take(&mut raw.children);
        let BuiltChildren {
            nodes: children,
            has_content: children_have_content,
        } = if text.as_deref().is_none_or(str::is_empty) && inner.depth < MAX_DEPTH {
            self.children(raw_children, raw.header.as_ref(), inner)
        } else {
            BuiltChildren::default()
        };
        // Check kept children rather than raw AX children so titles, descriptions, and paired
        // labels survive when every raw child was skipped or blank.
        let name = if children.is_empty() {
            raw.name(label, self.app_quirks)
        } else {
            String::new()
        };
        let own_content =
            text.as_deref().is_some_and(has_words) || (uses_name(role) && has_words(&name));
        let has_content = own_content || children_have_content;
        Some(BuiltNode {
            node: Node {
                role,
                mark,
                heading_level,
                url,
                text,
                name,
                children,
                native_role,
                ..Node::default()
            },
            has_content,
        })
    }

    /// Notes a document that the walk reached: whether it is loading, and its visitable URL when
    /// it is the first.
    fn enter_document(&mut self, raw: &Raw, url: Option<&str>) {
        if raw.loaded == Some(false) {
            self.loading = Loading::InProgress;
        }
        self.documents += 1;
        if self.url.is_none()
            && let Some(url) = url
            && urls::is_visitable(url)
        {
            self.url = Some(url.to_owned());
        }
    }

    /// Converts the children of an element in reading order, pairing labels with their controls.
    ///
    /// `header` is the group that holds the headings of a table's columns.
    fn children(
        &mut self,
        elements: Elements,
        header: Option<&Element>,
        scope: Scope,
    ) -> BuiltChildren {
        let mut fetched = Vec::new();
        for element in elements {
            if self.completeness != Completeness::Complete {
                break;
            }
            if let Some(raw) = self.fetch(&element) {
                fetched.push(Fetched {
                    element,
                    raw,
                    label: None,
                    taken: false,
                });
            }
        }
        self.pair_labels(&mut fetched, scope);
        let headings = if scope.parent == Parent::Table && scope.context == Context::Application {
            self.column_headings(&fetched, header)
        } else {
            Vec::new()
        };
        let header_row = column_header(headings);
        let header_has_content = header_row
            .as_ref()
            .is_some_and(|row| row.children.iter().any(|heading| has_words(&heading.name)));
        let mut placed = Vec::new();
        let mut any_content = false;
        for fetched in fetched {
            if fetched.taken {
                continue;
            }
            let frame = fetched.raw.frame;
            // A blank element adds nothing to the text, and its frame would disturb reading
            // order. A blank cell stays so later cells remain aligned in their columns.
            if let Some(built) = self.node(fetched.raw, scope, fetched.label)
                && (built.node.role == Role::Cell || built.has_content)
            {
                any_content |= built.has_content;
                placed.push(Placed {
                    node: built.node,
                    frame,
                });
            }
        }
        let nodes = match scope.context {
            Context::Application => in_reading_order(placed, header_row),
            Context::Document => {
                quirks::unwrap_inline_groups(&mut placed);
                quirks::restore_word_gaps(&mut placed);
                placed.into_iter().map(|placed| placed.node).collect()
            }
        };
        BuiltChildren {
            nodes,
            has_content: any_content || header_has_content,
        }
    }

    /// Pairs visible controls among `fetched` siblings with the labels that name them.
    fn pair_labels(&mut self, fetched: &mut [Fetched], scope: Scope) {
        let whole_document = self.extent == Extent::Document && scope.context == Context::Document;
        for index in 0..fetched.len() {
            let raw = &fetched[index].raw;
            if !whole_document && quirks::is_out_of_view(raw.frame, scope.clip, scope.context) {
                continue;
            }
            if !roles::is_labelled(&raw.role(), raw.subrole().as_deref()) {
                continue;
            }
            let Some(FoundLabel { sibling, text }) = self.label_of(&fetched[index].raw, fetched)
            else {
                continue;
            };
            let raw = &fetched[index].raw;
            // A control with another name of its own, such as a check box under the heading of
            // its group, keeps its name, and the label stays a line of its own.
            let has_other_name = [&raw.title, &raw.description]
                .into_iter()
                .flatten()
                .map(str_of)
                .find(|name| !name.trim().is_empty())
                .is_some_and(|name| *name != *text);
            if has_other_name {
                continue;
            }
            if let Some(sibling) = sibling {
                fetched[sibling].taken = true;
            }
            fetched[index].label = Some(text);
        }
    }

    /// Finds the label of the control `raw` among its siblings, gating any auxiliary AX lookup
    /// on [`Self::deadline`].
    fn label_of(&mut self, raw: &Raw, fetched: &[Fetched]) -> Option<FoundLabel> {
        let is_label = |raw: &Raw| *raw.role() == *"AXStaticText";
        if let Some(label) = &raw.title_element {
            let sibling = fetched
                .iter()
                .position(|sibling| is_label(&sibling.raw) && &sibling.element == label);
            let text = match sibling {
                Some(sibling) => fetched[sibling].raw.value.as_ref().and_then(string_of),
                None => {
                    if !self.has_time() {
                        return None;
                    }
                    let text = label.string("AXValue");
                    if text.is_none() {
                        self.check_deadline_after_miss();
                    }
                    text
                }
            };
            return Some(FoundLabel {
                sibling,
                text: text?,
            });
        }
        // A pop-up button of a save panel repeats the label beside it as its title.
        let title = raw.title().filter(|title| !title.trim().is_empty())?;
        let sibling = fetched.iter().position(|sibling| {
            is_label(&sibling.raw) && sibling.raw.value.as_ref().is_some_and(|v| is_text(v, &title))
        })?;
        Some(FoundLabel {
            sibling: Some(sibling),
            text: (*title).to_owned(),
        })
    }

    /// Returns the column headings of a table from its columns or its header group, bounded by
    /// [`Self::deadline`].
    fn column_headings(&mut self, children: &[Fetched], header: Option<&Element>) -> Vec<Node> {
        let mut nodes = Vec::new();
        for child in children {
            if *child.raw.role() != *"AXColumn" {
                continue;
            }
            let Some(column_header) = &child.raw.header else {
                continue;
            };
            if !self.has_time() {
                break;
            }
            match column_header.string("AXTitle") {
                Some(title) => push_column_heading(&mut nodes, title, self.app_quirks),
                None => self.check_deadline_after_miss(),
            }
        }
        if nodes.is_empty()
            && let Some(header) = header
            && self.has_time()
        {
            for heading in header.elements("AXChildren") {
                if !self.has_time() {
                    break;
                }
                let Some(values) = heading.attributes(&HEADING_ATTRIBUTES) else {
                    self.check_deadline_after_miss();
                    continue;
                };
                let title = values
                    .text(0)
                    .map(|text| string_from(&text))
                    .filter(|title| !title.trim().is_empty())
                    .or_else(|| values.text(1).map(|text| string_from(&text)));
                if let Some(title) = title {
                    push_column_heading(&mut nodes, title, self.app_quirks);
                }
            }
        }
        nodes
    }
}

fn push_column_heading(nodes: &mut Vec<Node>, title: String, app_quirks: AppQuirks) {
    let title = match app_quirks {
        AppQuirks::Numbers => quirks::cell_title(title),
        AppQuirks::None => Some(title),
    };
    if let Some(name) = title.filter(|name| !name.trim().is_empty()) {
        nodes.push(Node {
            role: Role::ColumnHeader,
            native_role: Cow::Borrowed("AXColumn"),
            name,
            ..Node::default()
        });
    }
}

/// An element with its attributes.
struct Fetched {
    element: Element,
    raw: Raw,
    /// The text of the label that names the element, when a label among its siblings names it.
    label: Option<String>,
    /// Whether the element is a label that names a sibling, which leaves it out.
    taken: bool,
}

/// The label of a control: its text, and the sibling that shows it, when one does.
struct FoundLabel {
    sibling: Option<usize>,
    text: String,
}

/// The row that names the columns of a table, when it names two or more.
fn column_header(headings: Vec<Node>) -> Option<Node> {
    (headings.len() >= 2).then(|| Node {
        role: Role::Row,
        native_role: Cow::Borrowed("AXHeader"),
        children: headings,
        ..Node::default()
    })
}

/// Orders the elements of an application's view as a person reads them, after `header`.
///
/// AppKit lists the elements of a view in the order that they were added, which need not be the
/// order on screen. For example, a save sheet lists its location before its question.
fn in_reading_order(mut placed: Vec<Placed>, header: Option<Node>) -> Vec<Node> {
    let mut out = Vec::with_capacity(usize::from(header.is_some()) + placed.len());
    out.extend(header);
    if placed.len() <= 1 {
        out.extend(placed.into_iter().map(|placed| placed.node));
        return out;
    }
    let rects: Vec<_> = placed.iter().map(|placed| placed.frame.map(Frame::on_pixels)).collect();
    for index in reading_order(&rects) {
        out.push(std::mem::take(&mut placed[index].node));
    }
    out
}

/// Reads a pop-up button or a one-line field that a label names as the label and the value,
/// such as `"Dock position on screen: Bottom"` or `"Save As: Untitled"`.
///
/// A pop-up button without a label is a control of a toolbar or a format bar, such as a font
/// menu, and doesn't carry content. A field without a label keeps its role.
fn choice(raw: &Raw, label: Option<&str>) -> Option<Node> {
    let ax_role = raw.role();
    let kind = roles::control_kind(&ax_role, raw.subrole().as_deref())?;
    let title = raw.title();
    let label = match kind {
        ControlKind::Field => label,
        ControlKind::PopUpButton => label.or(title.as_deref()),
    };
    let label = label.map(str::trim).filter(|label| !label.is_empty())?;
    let value = raw.value.as_ref().and_then(|value| value.downcast::<CFString>());
    let value = value.as_ref().map(str_of);
    let value = value.as_deref().unwrap_or_default().trim();
    // A pop-up button without a value is a menu, such as Chrome's tab search.
    if kind == ControlKind::PopUpButton && value.is_empty() {
        return None;
    }
    let separator = match (label.ends_with(':'), value.is_empty()) {
        (_, true) => "",
        (true, false) => " ",
        (false, false) => ": ",
    };
    let name = format!("{label}{separator}{value}");
    Some(Node {
        role: Role::Label,
        native_role: roles::native_role(&ax_role),
        name,
        ..Node::default()
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use core_foundation::base::TCFType;
    use rstest::rstest;

    use super::*;

    fn raw_element(role: &str) -> Raw {
        Raw {
            role: CFString::new(role),
            subrole: None,
            title: None,
            value: None,
            description: None,
            children: Elements::default(),
            frame: None,
            url: None,
            loaded: None,
            title_element: None,
            header: None,
            web_element: WebElement::Normal,
        }
    }

    #[rstest]
    fn attributes_are_listed_in_their_order() {
        for (index, attribute) in Attribute::ALL.into_iter().enumerate() {
            assert_eq!(attribute as usize, index);
        }
    }

    /// `Raw::name` scopes Numbers suffix stripping to Numbers windows and keeps titles intact for
    /// other applications.
    #[rstest]
    #[case::numbers(AppQuirks::Numbers, "q1, Column header cell", "q1")]
    #[case::other_app(AppQuirks::None, "q1, Column header cell", "q1, Column header cell")]
    fn cell_title_quirk_applies_only_to_numbers(
        #[case] quirks: AppQuirks,
        #[case] title: &str,
        #[case] expected: &str,
    ) {
        let mut raw = raw_element("AXCell");
        raw.title = Some(CFString::new(title));
        assert_eq!(raw.name(None, quirks), expected);
    }

    /// Non-visitable URLs are dropped by `enter_document`, and visitable URLs are kept. For
    /// example, `chrome://` and `vscode-file://` URLs are dropped.
    #[rstest]
    #[case::visitable(Some("https://example.com/page"), Some("https://example.com/page"))]
    #[case::internal_chrome(Some("chrome://settings/"), None)]
    #[case::internal_vscode(Some("vscode-file://vscode-app/index.html"), None)]
    #[case::about_blank(Some("about:blank"), None)]
    fn enter_document_drops_non_visitable_urls(
        #[case] url: Option<&str>,
        #[case] expected: Option<&str>,
    ) {
        let mut reader = Reader::new(Limits::default(), None);
        let raw = raw_element("AXWebArea");
        reader.enter_document(&raw, url);
        assert_eq!(reader.url.as_deref(), expected);
        assert_eq!(reader.documents, 1);
    }

    /// `in_reading_order` short-circuits zero and single-element inputs and reorders multi-element
    /// inputs without losing nodes.
    #[rstest]
    fn in_reading_order_handles_single_and_multiple_elements() {
        let node = |name: &str| Node {
            role: Role::Label,
            name: name.to_owned(),
            ..Node::default()
        };
        let single = vec![Placed {
            node: node("only"),
            frame: None,
        }];
        let ordered = in_reading_order(single, None);
        assert_eq!(ordered.len(), 1);
        assert_eq!(ordered[0].name, "only");

        let multiple = vec![
            Placed {
                node: node("bottom"),
                frame: Some(Frame {
                    x: 0.0,
                    y: 40.0,
                    width: 100.0,
                    height: 20.0,
                }),
            },
            Placed {
                node: node("top"),
                frame: Some(Frame {
                    x: 0.0,
                    y: 0.0,
                    width: 100.0,
                    height: 20.0,
                }),
            },
        ];
        let ordered = in_reading_order(multiple, Some(node("header")));
        let names: Vec<_> = ordered.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["header", "top", "bottom"]);
    }

    /// `has_time` transitions the reader to `Completeness::OutOfTime` once the deadline passes.
    #[rstest]
    fn deadline_marks_reader_out_of_time() {
        let mut reader = Reader::new(
            Limits {
                max_nodes: 100,
                budget: Duration::ZERO,
                extent: Extent::Visible,
            },
            None,
        );
        assert!(!reader.has_time());
        assert_eq!(reader.completeness, Completeness::OutOfTime);
    }

    /// `choice` formats pop-up buttons and labelled fields with borrowed `native_role`s.
    #[rstest]
    fn choice_formats_popup_and_field_controls() {
        let mut popup = raw_element("AXPopUpButton");
        popup.title = Some(CFString::new("Position"));
        popup.value = Some(CFString::new("Bottom").as_CFType());
        let node = choice(&popup, None).expect("popup choice");
        assert_eq!(node.name, "Position: Bottom");
        assert!(matches!(node.native_role, Cow::Borrowed("AXPopUpButton")));

        let mut field = raw_element("AXTextField");
        field.value = Some(CFString::new("Untitled").as_CFType());
        assert!(choice(&field, None).is_none());
        let node = choice(&field, Some("Save As:")).expect("labelled field");
        assert_eq!(node.name, "Save As: Untitled");
        assert!(matches!(node.native_role, Cow::Borrowed("AXTextField")));
    }
}
