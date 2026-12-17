//! Maps macOS AX roles, subroles, and control states to capture's platform-neutral [`Role`] and
//! [`Mark`].

use std::borrow::Cow;

use core_foundation::base::CFType;
use core_foundation::number::CFNumber;

use super::quirks::{self, WebElement};
use crate::backend::{Mark, Role};
use crate::layout::Frame;

/// Whether an element is part of a document or part of the application chrome around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    Application,
    Document,
}

/// The parents whose children the AX API describes only as plain groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parent {
    Other,
    /// The groups directly inside a list are its items.
    List,
    /// A table lists every cell under its rows, and again under its columns and headers.
    Table,
}

impl Parent {
    pub fn of(role: &str) -> Self {
        match role {
            "AXList" => Self::List,
            // An outline is a table whose rows can hold more rows, such as Finder's list view.
            "AXTable" | "AXOutline" => Self::Table,
            _ => Self::Other,
        }
    }
}

/// Where a walk is: the kind of content around an element and the area that is in view.
#[derive(Clone, Copy)]
pub struct Scope {
    pub context: Context,
    /// The kind of parent, for parents whose kind decides the role of a child.
    pub parent: Parent,
    pub clip: Option<Frame>,
    pub depth: usize,
}

impl Scope {
    /// The scope of a window, whose area in view is the window's frame.
    pub const fn root(clip: Option<Frame>) -> Self {
        Self {
            context: Context::Application,
            parent: Parent::Other,
            clip,
            depth: 0,
        }
    }

    /// The scope of the children of an element with `role` and `ax_role` in this scope.
    ///
    /// A document's children are part of the document and lie in its frame.
    pub fn inside(self, role: Role, ax_role: &str, frame: Option<Frame>) -> Self {
        let document = role == Role::Document;
        Self {
            context: if document {
                Context::Document
            } else {
                self.context
            },
            parent: Parent::of(ax_role),
            clip: if document {
                frame.or(self.clip)
            } else {
                self.clip
            },
            depth: self.depth + 1,
        }
    }
}

/// A labelled application control that [`super::reader`] formats as `"<label>: <value>"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlKind {
    /// A pop-up button whose title or paired label names the choice.
    PopUpButton,
    /// A single-line text field or combo box whose paired label names the choice.
    Field,
}

/// Classifies an application control that may be formatted as a label-value choice.
pub fn control_kind(role: &str, subrole: Option<&str>) -> Option<ControlKind> {
    match role {
        "AXPopUpButton" => Some(ControlKind::PopUpButton),
        "AXTextField" | "AXComboBox" if subrole != Some("AXSecureTextField") => {
            Some(ControlKind::Field)
        }
        _ => None,
    }
}

/// Whether an element with `role` and `subrole` is a control that a sibling label can name.
pub fn is_labelled(role: &str, subrole: Option<&str>) -> bool {
    matches!(role, "AXCheckBox" | "AXRadioButton" | "AXPopUpButton" | "AXTextField" | "AXComboBox")
        && subrole != Some("AXSecureTextField")
}

/// Returns the mark of a check box or radio button, which macOS reports as `1` or `0`.
pub fn mark_of(role: &str, value: Option<&CFType>) -> Mark {
    if !matches!(role, "AXCheckBox" | "AXRadioButton") {
        return Mark::None;
    }
    match value.and_then(CFType::downcast::<CFNumber>).and_then(|n| n.to_i32()) {
        Some(0) => Mark::Unchecked,
        Some(_) => Mark::Checked,
        None => Mark::None,
    }
}

/// Returns the read role of an element in `scope`.
///
/// Returns `None` for table children other than rows, because a table lists its cells again under
/// its columns and headers.
pub fn role_in(
    ax_role: &str,
    subrole: Option<&str>,
    title: Option<&str>,
    web_element: WebElement,
    scope: Scope,
) -> Option<Role> {
    match web_element {
        WebElement::Terminal => return Some(Role::Terminal),
        WebElement::LiveRegion => return Some(Role::Controls),
        WebElement::Normal => {}
    }
    Some(match (scope.parent, ax_role) {
        (Parent::List, "AXGroup") => Role::ListItem,
        (_, "AXImage")
            if scope.context == Context::Application && quirks::names_file_on_icon(title) =>
        {
            Role::Label
        }
        (Parent::Table, "AXRow") | (Parent::Other | Parent::List, _) => {
            role_of(ax_role, subrole, scope.context)
        }
        (Parent::Table, _) => return None,
    })
}

/// Maps an AX role and subrole to a [`Role`] in `context`, regardless of parent.
pub fn role_of(role: &str, subrole: Option<&str>, context: Context) -> Role {
    if subrole == Some("AXSecureTextField") {
        return Role::Secret;
    }
    // A segment of a segmented control is a button of a format bar or a view switcher,
    // regardless of what its role says.
    if subrole == Some("AXSegment") {
        return Role::Controls;
    }
    match role {
        "AXWindow" | "AXSheet" | "AXDrawer" => Role::Window,
        "AXWebArea" => Role::Document,
        "AXHeading" => Role::Heading,
        "AXStaticText" if context == Context::Document => Role::InlineText,
        "AXGroup" if quirks::is_inline_style_group(subrole) => Role::InlineText,
        "AXStaticText" | "AXCheckBox" | "AXRadioButton" => Role::Label,
        "AXLink" => Role::Link,
        "AXTextArea" | "AXTextField" | "AXComboBox" => Role::Editable,
        "AXRow" => Role::Row,
        "AXCell" => Role::Cell,
        "AXMenuBar"
        | "AXMenuBarItem"
        | "AXMenu"
        | "AXMenuItem"
        | "AXMenuButton"
        | "AXToolbar"
        | "AXButton"
        | "AXPopUpButton"
        | "AXScrollBar"
        | "AXImage"
        | "AXSlider"
        | "AXIncrementor"
        | "AXSplitter"
        | "AXValueIndicator"
        | "AXProgressIndicator"
        | "AXBusyIndicator"
        | "AXColorWell"
        | "AXDisclosureTriangle"
        | "AXGrowArea"
        | "AXHandle"
        | "AXRuler"
        | "AXRulerMarker"
        | "AXDockItem"
        // The renderer writes its own list markers.
        | "AXListMarker" => Role::Controls,
        _ => Role::Container,
    }
}

/// Interns standard macOS AX role names to static string slices so [`crate::backend::Node`] avoids
/// heap allocation for common elements.
pub fn native_role(role: &str) -> Cow<'static, str> {
    let static_name = match role {
        "AXApplication" => "AXApplication",
        "AXBrowser" => "AXBrowser",
        "AXBusyIndicator" => "AXBusyIndicator",
        "AXButton" => "AXButton",
        "AXCell" => "AXCell",
        "AXCheckBox" => "AXCheckBox",
        "AXColorWell" => "AXColorWell",
        "AXColumn" => "AXColumn",
        "AXComboBox" => "AXComboBox",
        "AXDateField" => "AXDateField",
        "AXDisclosureLevel" => "AXDisclosureLevel",
        "AXDisclosureTriangle" => "AXDisclosureTriangle",
        "AXDockItem" => "AXDockItem",
        "AXDrawer" => "AXDrawer",
        "AXGrid" => "AXGrid",
        "AXGroup" => "AXGroup",
        "AXGrowArea" => "AXGrowArea",
        "AXHandle" => "AXHandle",
        "AXHeader" => "AXHeader",
        "AXHeading" => "AXHeading",
        "AXHelpTag" => "AXHelpTag",
        "AXImage" => "AXImage",
        "AXIncrementor" => "AXIncrementor",
        "AXLayoutArea" => "AXLayoutArea",
        "AXLayoutItem" => "AXLayoutItem",
        "AXLevelIndicator" => "AXLevelIndicator",
        "AXLink" => "AXLink",
        "AXList" => "AXList",
        "AXListMarker" => "AXListMarker",
        "AXMatte" => "AXMatte",
        "AXMenu" => "AXMenu",
        "AXMenuBar" => "AXMenuBar",
        "AXMenuBarItem" => "AXMenuBarItem",
        "AXMenuButton" => "AXMenuButton",
        "AXMenuItem" => "AXMenuItem",
        "AXMenuItemCheckMark" => "AXMenuItemCheckMark",
        "AXOutline" => "AXOutline",
        "AXOutlineRow" => "AXOutlineRow",
        "AXPopUpButton" => "AXPopUpButton",
        "AXPopover" => "AXPopover",
        "AXProgressIndicator" => "AXProgressIndicator",
        "AXRadioButton" => "AXRadioButton",
        "AXRadioGroup" => "AXRadioGroup",
        "AXRelevanceIndicator" => "AXRelevanceIndicator",
        "AXRow" => "AXRow",
        "AXRuler" => "AXRuler",
        "AXRulerMarker" => "AXRulerMarker",
        "AXScrollArea" => "AXScrollArea",
        "AXScrollBar" => "AXScrollBar",
        "AXSegmentedControl" => "AXSegmentedControl",
        "AXSheet" => "AXSheet",
        "AXSlider" => "AXSlider",
        "AXSplitGroup" => "AXSplitGroup",
        "AXSplitter" => "AXSplitter",
        "AXStaticText" => "AXStaticText",
        "AXSystemWide" => "AXSystemWide",
        "AXTabGroup" => "AXTabGroup",
        "AXTable" => "AXTable",
        "AXTextArea" => "AXTextArea",
        "AXTextField" => "AXTextField",
        "AXTimeField" => "AXTimeField",
        "AXToolbar" => "AXToolbar",
        "AXUnknown" => "AXUnknown",
        "AXValueIndicator" => "AXValueIndicator",
        "AXWebArea" => "AXWebArea",
        "AXWindow" => "AXWindow",
        _ => return Cow::Owned(role.to_owned()),
    };
    Cow::Borrowed(static_name)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("AXTextField", Some("AXSecureTextField"), Context::Application, Role::Secret)]
    #[case("AXStaticText", None, Context::Document, Role::InlineText)]
    #[case("AXStaticText", None, Context::Application, Role::Label)]
    #[case("AXWebArea", None, Context::Application, Role::Document)]
    #[case("AXMenuBar", None, Context::Application, Role::Controls)]
    #[case("AXCheckBox", Some("AXSegment"), Context::Application, Role::Controls)]
    #[case("AXCheckBox", None, Context::Application, Role::Label)]
    #[case("AXGroup", Some("AXCodeStyleGroup"), Context::Document, Role::InlineText)]
    #[case("AXGroup", Some("AXLandmarkMain"), Context::Document, Role::Container)]
    #[case("AXListMarker", None, Context::Document, Role::Controls)]
    #[case("AXGroup", None, Context::Document, Role::Container)]
    fn ax_roles_map_to_roles(
        #[case] role: &str,
        #[case] subrole: Option<&str>,
        #[case] context: Context,
        #[case] expected: Role,
    ) {
        assert_eq!(role_of(role, subrole, context), expected);
    }

    #[rstest]
    #[case::terminal("AXGroup", WebElement::Terminal, Parent::Other, Some(Role::Terminal))]
    #[case::live_region("AXGroup", WebElement::LiveRegion, Parent::Other, Some(Role::Controls))]
    #[case::list_group("AXGroup", WebElement::Normal, Parent::List, Some(Role::ListItem))]
    #[case::table_row("AXRow", WebElement::Normal, Parent::Table, Some(Role::Row))]
    #[case::table_column("AXColumn", WebElement::Normal, Parent::Table, None)]
    fn role_in_applies_web_and_parent_rules(
        #[case] ax_role: &str,
        #[case] web_element: WebElement,
        #[case] parent: Parent,
        #[case] expected: Option<Role>,
    ) {
        let scope = Scope {
            context: Context::Document,
            parent,
            clip: None,
            depth: 1,
        };
        assert_eq!(role_in(ax_role, None, None, web_element, scope), expected);
    }

    #[rstest]
    #[case::popup("AXPopUpButton", None, Some(ControlKind::PopUpButton))]
    #[case::text_field("AXTextField", None, Some(ControlKind::Field))]
    #[case::combo_box("AXComboBox", None, Some(ControlKind::Field))]
    #[case::secret_field("AXTextField", Some("AXSecureTextField"), None)]
    #[case::button("AXButton", None, None)]
    fn control_kind_distinguishes_popups_from_fields(
        #[case] role: &str,
        #[case] subrole: Option<&str>,
        #[case] expected: Option<ControlKind>,
    ) {
        assert_eq!(control_kind(role, subrole), expected);
    }

    #[rstest]
    fn standard_native_roles_do_not_allocate() {
        assert!(matches!(native_role("AXStaticText"), Cow::Borrowed("AXStaticText")));
        assert!(matches!(native_role("AXWindow"), Cow::Borrowed("AXWindow")));
        assert!(matches!(native_role("AXCustomWidget"), Cow::Owned(s) if s == "AXCustomWidget"));
    }
}
