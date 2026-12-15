//! The adjustments that specific applications or web engines need on macOS, in one place.
//!
//! The rest of the backend follows rules that hold for every application that answers the AX API.
//! An adjustment belongs here when it exists because of one application or engine. Each item
//! documents **Differs**, **Observed**, and **Scope**. Filesystem and bundle loaders for private
//! window translations live in [`super::private`].

use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::string::CFString;

use super::element::{AttributeNames, Element, Elements, Pid, elements_of, str_of};
use super::ffi;
use super::roles::Context;
use crate::backend::{Node, Role};
use crate::layout::Frame;
use crate::private_windows::PrivateTitles;

/// The bundle identifier of Apple Numbers.
pub const NUMBERS: &str = "com.apple.Numbers";

/// How long an application needs to build its tree once [`wake`] asks for it.
///
/// - **Differs:** native AppKit applications expose their accessibility trees immediately, whereas
///   browsers and Electron applications build theirs lazily after the first request.
/// - **Observed:** Chrome and VS Code on macOS 26.6 were readable within 2 seconds. Safari on
///   macOS 27.2 showed its page about a second after the first request.
/// - **Scope:** every application that [`wake`] asked to build its tree, for windows that do not
///   yet report a document.
pub const WAKE_TIME: Duration = Duration::from_secs(2);

/// How long after the first request [`wake`] asks an application again, if the application is
/// still frontmost.
///
/// - **Differs:** VS Code ignores the request when it is still launching, so the request that
///   comes when the application first activates builds the window's chrome instead of its editor.
///   A request a few seconds later builds the editor too.
/// - **Observed:** VS Code with `"editor.accessibilitySupport": "auto"` on macOS 13.7, 14.8,
///   and 15.7. Without the second request, the editor stayed empty until the user switched away
///   and back.
/// - **Scope:** every frontmost application once, because other applications have already built
///   their trees by then and ignore the second request.
pub const WAKE_AGAIN: Duration = Duration::from_secs(4);

/// Whether `bundle_id` identifies Apple Numbers.
pub fn is_numbers(bundle_id: Option<&str>) -> bool {
    bundle_id == Some(NUMBERS)
}

/// Chrome, Electron, and Numbers: asks `app` to build its accessibility tree.
///
/// - **Differs:** native applications always answer. Electron builds its tree when a client
///   sets `AXManualAccessibility`, which Electron documents. Chrome builds its tree once a
///   client reads the role of the application element. Numbers exposes the sheets of a
///   spreadsheet only when a client sets `AXEnhancedUserInterface`, as VoiceOver does; without
///   it, the canvas is an empty scroll area.
/// - **Observed:** Chrome and VS Code on macOS 26.6, and Numbers 15 on macOS 27.2. In Numbers,
///   the call reports an error, and the canvas lists its tables right after it.
/// - **Scope:** `AXManualAccessibility` and `AXRole` go to every application because they are
///   harmless on others. `AXEnhancedUserInterface` changes how some applications animate their
///   windows, so it goes to Numbers alone.
pub fn wake(app: &Element, bundle_id: Option<&str>) {
    app.set_true("AXManualAccessibility");
    let _ = app.attribute("AXRole");
    if is_numbers(bundle_id) {
        app.set_true("AXEnhancedUserInterface");
    }
}

/// Numbers: extracts the text of a cell or column heading from its title.
///
/// Returns `None` for a reference tab, which shows a column's or row's letter instead of content.
///
/// - **Differs:** a cell of Numbers puts its text in its title, followed by its kind for a
///   heading cell, as in `"q1, Column header cell"`, and corner cells combine both suffixes. The
///   table's header holds the letters above the columns as buttons titled
///   `"Column A reference tab"`.
/// - **Observed:** Numbers 15 on macOS 27.2, in English.
/// - **Scope:** applied only when the window belongs to Numbers ([`is_numbers`]).
pub fn cell_title(mut title: String) -> Option<String> {
    const SUFFIXES: [&str; 2] = [", Row header cell", ", Column header cell"];
    let reference_tab = (title.starts_with("Column ") || title.starts_with("Row "))
        && title.ends_with(" reference tab");
    if reference_tab {
        return None;
    }
    let mut text = title.as_str();
    loop {
        let before = text.len();
        for kind in SUFFIXES {
            if let Some(stripped) = text.strip_suffix(kind) {
                text = stripped;
            }
        }
        if text.len() == before {
            break;
        }
    }
    title.truncate(text.len());
    Some(title)
}

/// The system agents that show only prompts, by bundle id.
///
/// The listing of applications includes their windows above the modal panels, and capture records
/// their prompts as dialogs.
///
/// - **Differs:** their windows are standard windows, so the AX API does not mark them as
///   dialogs. SecurityAgent shows its password prompt at window layer 1000, above every layer
///   where an application's dialog can appear.
/// - **Observed:** on macOS 27.2: SecurityAgent's prompt for administrator access, which
///   `do shell script … with administrator privileges` shows, and universalAccessAuthWarn's
///   "Device Control and Data Access" prompt, which a process without the Accessibility
///   permission causes.
/// - **Scope:** capture leaves out universalAccessAuthWarn, as [`is_permission_alert`]
///   describes, so only `doctor` and `apps` list its prompt. Capture records SecurityAgent's
///   prompts.
const PROMPT_AGENTS: [&str; 2] = ["com.apple.SecurityAgent", PERMISSION_ALERT];

/// The bundle id of the agent that shows the alert asking whether a program may control this
/// computer.
pub const PERMISSION_ALERT: &str = "com.apple.accessibility.universalAccessAuthWarn";

/// Whether the application with this bundle id shows only prompts, which capture records as
/// dialogs.
pub fn shows_only_prompts(bundle_id: &str) -> bool {
    PROMPT_AGENTS.contains(&bundle_id)
}

/// GnuPG's pinentry: whether the application named `name` is a passphrase prompt, such as
/// `pinentry-mac`.
///
/// - **Differs:** the prompt is an ordinary window of an ordinary application that GnuPG starts
///   for each passphrase that it needs.
/// - **Observed:** GPG Suite and Homebrew name the program `pinentry-mac`.
/// - **Scope:** only the suggestion of applications to capture leaves it out. Capture records
///   its prompts as windows.
pub fn is_passphrase_prompt(name: &str) -> bool {
    name.get(.."pinentry".len()).is_some_and(|start| start.eq_ignore_ascii_case("pinentry"))
}

/// universalAccessAuthWarn: whether the application with this bundle id shows the Accessibility
/// permission alert, which capture leaves out.
///
/// - **Differs:** the alert stays open after the user grants the permission, unlike the prompts
///   of other agents, so capture would keep a segment of an alert that nobody looks at.
/// - **Observed:** after the helper asked for the permission, the alert's window was titled
///   "Accessibility Access" on macOS 13, 14, and 15, and "Device Control and Data Access" on
///   27.2. With `apps = "all"`, capture on 27.2 recorded the alert as a segment.
/// - **Scope:** capture leaves out every window of this agent, and setup asks the agent to quit
///   once the user grants the permission. See
///   [`close_permission_alert`](super::permission::close_permission_alert).
pub fn is_permission_alert(bundle_id: &str) -> bool {
    bundle_id == PERMISSION_ALERT
}

/// loginwindow: whether the application with this bundle id draws the lock screen, which capture
/// leaves out.
///
/// - **Differs:** the lock screen is an ordinary window of loginwindow, and the AX API reads
///   it when the screen is locked, unlike the windows of every other application. It shows the
///   date, the time, and the full names of the Mac's users.
/// - **Observed:** on macOS 15.7, loginwindow became the active application about a millisecond
///   before the session was marked as locked. Capture followed its window, titled "Login", and
///   stored the lock screen.
/// - **Scope:** capture skips reading when the screen is locked, and leaving loginwindow out
///   also covers the moment before capture learns of the lock.
pub fn is_login_window(bundle_id: &str) -> bool {
    bundle_id == "com.apple.loginwindow"
}

/// SecurityAgent: whether `title` is a placeholder rather than a real window title.
///
/// - **Differs:** SecurityAgent titles every prompt `"Untitled"`.
/// - **Observed:** the prompt for administrator access on macOS 27.2.
/// - **Scope:** applied only to windows of `com.apple.SecurityAgent`.
pub fn is_placeholder_title(bundle_id: &str, title: &str) -> bool {
    bundle_id == "com.apple.SecurityAgent" && title == "Untitled"
}

/// Finder: whether an image with `title` is a file icon whose title holds the file's name.
///
/// - **Differs:** Finder's icon view names its files only on their icons. Other applications
///   describe an image visually, if at all.
/// - **Observed:** Finder's icon view, whose file names were otherwise missing from the read.
/// - **Scope:** the reader applies this to images in application chrome across every application,
///   because no attribute distinguishes Finder's icons. Other applications rarely title an image,
///   and a titled image reads well as a label.
pub fn names_file_on_icon(title: Option<&str>) -> bool {
    title.is_some_and(|title| !title.is_empty())
}

/// What a web element's CSS classes say about its role for capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebElement {
    /// An ordinary web element.
    Normal,
    /// An xterm.js terminal or one of its parts (`xterm` or `xterm-*`).
    Terminal,
    /// A screen-reader live region (`live-region`), which repeats announcements rather than
    /// holding primary content.
    LiveRegion,
}

/// xterm.js: classifies a web element from its `AXDOMClassList`.
///
/// - **Differs:** AX roles do not distinguish an embedded web terminal, so xterm.js is identified
///   by CSS classes: `xterm` for the terminal container and `xterm-*` for its parts, such as
///   `xterm-accessibility-tree` and `xterm-helper-textarea`. Its screen-reader live region uses
///   the generic class `live-region`, which other web pages also use for announcements.
/// - **Observed:** VS Code 1.146 with `"editor.accessibilitySupport": "on"`, whose terminal rows
///   and live-region output were stored before this rule.
/// - **Scope:** every element with `AXDOMClassList`. `xterm` and `xterm-*` map to
///   [`WebElement::Terminal`], which renders as `[terminal]`. A standalone `live-region` maps to
///   [`WebElement::LiveRegion`], which is skipped as [`Role::Controls`] so non-terminal pages do
///   not render spurious `[terminal]` placeholders.
pub fn classify_web_element(classes: &CFType) -> WebElement {
    let Some(classes) = classes.downcast::<CFArray>() else {
        return WebElement::Normal;
    };
    let mut result = WebElement::Normal;
    for class in &classes {
        // SAFETY: the array holds live CoreFoundation objects, and wrapping retains the item.
        let class = unsafe { CFType::wrap_under_get_rule(*class) };
        let Some(class) = class.downcast::<CFString>() else {
            continue;
        };
        let class = str_of(&class);
        if *class == *"xterm" || class.starts_with("xterm-") {
            return WebElement::Terminal;
        }
        if *class == *"live-region" {
            result = WebElement::LiveRegion;
        }
    }
    result
}

/// Chrome: whether an element with `frame` is scrolled outside `clip` in `context`.
///
/// - **Differs:** Chrome clamps elements scrolled outside a web page to the edge of the viewport
///   and collapses their width or height to zero, whereas native views report their true
///   off-screen coordinates.
/// - **Observed:** long web pages in Chrome on macOS, where scrolled-out lines reported a zero
///   dimension on the edge of the document frame.
/// - **Scope:** elements inside [`Context::Document`] treat zero-area frames as out of view;
///   application chrome keeps zero-area containers because native wrappers can report empty
///   bounds while holding visible children.
pub fn is_out_of_view(frame: Option<Frame>, clip: Option<Frame>, context: Context) -> bool {
    let (Some(frame), Some(clip)) = (frame, clip) else {
        return false;
    };
    if frame.has_area() {
        !frame.intersects(clip)
    } else {
        context == Context::Document
    }
}

/// Chrome: whether a group with `subrole` wraps inline markup such as `<code>`.
///
/// - **Differs:** Chrome wraps styled inline runs in `AXGroup` elements whose subroles end in
///   `"StyleGroup"`. For example, inline code uses `AXCodeStyleGroup`.
/// - **Observed:** web pages with inline code spans in Chrome on macOS, which otherwise split a
///   sentence onto separate lines.
/// - **Scope:** applied to every `AXGroup` whose subrole ends with `"StyleGroup"`.
pub fn is_inline_style_group(subrole: Option<&str>) -> bool {
    subrole.is_some_and(|subrole| subrole.ends_with("StyleGroup"))
}

/// A converted element with the frame that places it among its siblings.
pub struct Placed {
    pub node: Node,
    pub frame: Option<Frame>,
}

/// Whether `node` is a plain run of text.
fn is_run(node: &Node) -> bool {
    node.role == Role::InlineText && node.children.is_empty()
}

/// Firefox: replaces a container holding one run of text beside another run on its line with
/// that run.
///
/// - **Differs:** Firefox wraps inline blocks, such as a log's line number, in an `AXGroup` of
///   their own, which would break the line when rendered as a block container.
/// - **Observed:** log views in Firefox on macOS, where line numbers appeared on their own line
///   above each log entry.
/// - **Scope:** applied to every document's child list before [`restore_word_gaps`].
pub fn unwrap_inline_groups(placed: &mut [Placed]) {
    for index in 0..placed.len() {
        let beside = [index.checked_sub(1), Some(index + 1)].into_iter().flatten();
        let shares_a_line = beside.filter(|&other| other < placed.len()).any(|other| {
            is_run(&placed[other].node)
                && placed[index]
                    .frame
                    .zip(placed[other].frame)
                    .is_some_and(|(frame, other)| frame.shares_line(other))
        });
        let node = &mut placed[index].node;
        if shares_a_line
            && node.role == Role::Container
            && node.children.len() == 1
            && is_run(&node.children[0])
        {
            *node = node.children.remove(0);
        }
    }
}

/// WebKit: inserts a space between adjacent runs of text when their on-screen frames leave room
/// between them.
///
/// - **Differs:** WebKit splits styled or columnar runs into separate `AXStaticText` elements
///   without including the visual space between them in either run's text.
/// - **Observed:** Safari on macOS, where gaps after line numbers or styled spans collapsed into
///   a single concatenated word.
/// - **Scope:** applied to every document's child list when both runs have frames and neither
///   boundary already holds whitespace.
pub fn restore_word_gaps(placed: &mut [Placed]) {
    for index in 1..placed.len() {
        let (before, after) = placed.split_at_mut(index);
        let (previous, next) = (&before[index - 1], &mut after[0]);
        if let (Some(previous_frame), Some(next_frame)) = (previous.frame, next.frame)
            && previous.node.role == Role::InlineText
            && next.node.role == Role::InlineText
            && previous_frame.leaves_room_for(next_frame)
            && previous
                .node
                .text
                .as_deref()
                .is_some_and(|text| !text.ends_with(char::is_whitespace))
            && let Some(text) = &mut next.node.text
            && !text.starts_with(char::is_whitespace)
        {
            text.insert(0, ' ');
        }
    }
}

/// Whether an element with `subrole` is a page's alert or dialog hosted inside a standalone
/// browser alert window.
///
/// The subroles are the two that Chromium gives a page's alert, which are the only subroles that
/// a standalone alert window was observed to hold.
pub fn is_page_alert(subrole: &str) -> bool {
    matches!(subrole, "AXApplicationDialog" | "AXApplicationAlertDialog")
}

/// Chrome: returns the page-alert element inside `window` when `window` is a standalone alert
/// window.
///
/// A standalone alert window is a window whose `window_subrole` is not `"AXStandardWindow"` and
/// whose only child has a subrole accepted by [`is_page_alert`]. Checking `window_subrole` first
/// avoids fetching `AXChildren` on every standard window.
///
/// - **Differs:** Chrome shows a page's alert in a window of its own rather than a sheet or
///   in-window group. The alert's window does not name the page's window in any attribute, so
///   [`window_showing`] locates the owning page window through the shared alert element.
/// - **Observed:** page alerts in Chrome, Edge, and Brave on macOS 27.2.1, in both normal and
///   private windows.
/// - **Scope:** [`super::dialogs::DialogProbe::window_class`] applies this to the windows of
///   every application, because a window that holds only an element with the subrole of a page's
///   alert holds such an alert in any browser. [`super::private`] applies this to the browsers
///   that mark private windows in their titles.
///
/// # Errors
///
/// Fails with the AX error when `AXChildren` or the child's `AXSubrole` cannot be read.
pub fn page_alert_in(
    window: &Element,
    window_subrole: Option<&str>,
) -> Result<Option<Element>, ffi::AXError> {
    if window_subrole == Some("AXStandardWindow") {
        return Ok(None);
    }
    let children = window.try_attribute("AXChildren")?;
    let children = children.as_ref().map(elements_of).unwrap_or_default();
    single_page_alert(children)
}

/// Returns the sole child of `children` if there is exactly one child and its subrole matches
/// [`is_page_alert`].
fn single_page_alert(mut children: Elements) -> Result<Option<Element>, ffi::AXError> {
    let (Some(child), None) = (children.next(), children.next()) else {
        return Ok(None);
    };
    let is_alert = child
        .try_attribute("AXSubrole")?
        .and_then(|value| value.downcast::<CFString>())
        .is_some_and(|subrole| is_page_alert(&str_of(&subrole)));
    Ok(is_alert.then_some(child))
}

static WINDOW_SHOWING_ATTRIBUTES: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(["AXSubrole", "AXChildren"]));

/// Chrome: finds the browser window of `pid` that owns `alert`, which is displayed inside
/// `alert_window`.
///
/// - **Differs:** Chromium's standalone page-alert window does not carry an AX link back to its
///   browser window, but the browser window holds the same `alert` element two levels down. Other
///   alert windows are skipped so an alert cannot adopt another alert's window.
/// - **Observed:** page alerts in Chrome, Edge, and Brave on macOS 27.2.1.
/// - **Scope:** called from [`super::private`] when inspecting a Chromium alert window. Returns
///   `Ok(None)` when no browser window owns `alert`, such as for a browser-level dialog.
///
/// # Errors
///
/// Fails with the AX error when any window list or child lookup cannot be read.
pub fn window_showing(
    alert: &Element,
    alert_window: &Element,
    pid: Pid,
) -> Result<Option<Element>, ffi::AXError> {
    let windows = Element::application(pid).try_attribute("AXWindows")?;
    for window in windows.as_ref().map(elements_of).unwrap_or_default() {
        if window == *alert_window {
            continue;
        }
        let values = window.try_attributes(&WINDOW_SHOWING_ATTRIBUTES)?;
        let subrole = values.try_get(0)?.and_then(|value| value.downcast::<CFString>());
        let children = values.try_get(1)?;
        let children = children.as_ref().map(elements_of).unwrap_or_default();
        if subrole.as_ref().map(str_of).as_deref() != Some("AXStandardWindow")
            && single_page_alert(children.clone())?.is_some()
        {
            continue;
        }
        for child in children {
            let grandchildren = child.try_attribute("AXChildren")?;
            if grandchildren
                .as_ref()
                .map(elements_of)
                .unwrap_or_default()
                .any(|grandchild| grandchild == *alert)
            {
                return Ok(Some(window));
            }
        }
    }
    Ok(None)
}

/// The library that the bundle of every Gecko application holds, below the bundle's root.
const GECKO_LIBRARY: &str = "Contents/MacOS/XUL";

/// Firefox and other Gecko browsers: whether the application bundle at `bundle` holds Gecko.
///
/// - **Differs:** Gecko browsers mark private windows with
///   [`FIREFOX_MARKER_ID`](crate::private_windows::FIREFOX_MARKER_ID) on the toolbar button that
///   clears the private session, and every Gecko app bundle ships `Contents/MacOS/XUL`.
/// - **Observed:** Firefox 160 on macOS 27.2. Normal windows do not carry the marker button.
/// - **Scope:** used by [`super::private`] to select Gecko private-window detection for Firefox,
///   LibreWolf, Zen, Thunderbird, and other Gecko bundles.
pub fn holds_gecko(bundle: &Path) -> bool {
    bundle.join(GECKO_LIBRARY).is_file()
}

/// Firefox: the English private-window title format, used when the toolbar button is absent.
///
/// - **Differs:** Firefox on macOS uses `<page> — Private Browsing` without the brand suffix
///   that Firefox appends on Linux.
/// - **Observed:** Firefox 160 on macOS 27.2.
/// - **Scope:** fallback title matching for Gecko browsers in [`super::private`].
pub fn gecko_private_titles() -> PrivateTitles {
    PrivateTitles::from_formats(["$1 — Private Browsing"], &["$1"])
}

/// Safari: whether `bundle_id` belongs to Safari or Safari Technology Preview.
///
/// - **Differs:** a private window differs from a normal one only in its title; both carry the
///   same `SafariWindow?IsSecure=false&UUID=…` identifier.
/// - **Observed:** Safari on macOS 27.2, whose private window was titled
///   `"#infra - Chat, Private Browsing"`.
/// - **Scope:** used by [`super::private`] to select Safari's localized private-window titles.
pub fn is_safari(bundle_id: &str) -> bool {
    matches!(bundle_id, "com.apple.Safari" | "com.apple.SafariTechnologyPreview")
}

/// Safari: whether the application bundle at `bundle` is Safari's, when its bundle id cannot be
/// looked up. See [`is_safari`].
pub fn is_safari_bundle(bundle: &Path) -> bool {
    bundle
        .file_name()
        .is_some_and(|name| name == "Safari.app" || name == "Safari Technology Preview.app")
}

/// The private framework that holds Safari's localized strings.
pub const SAFARI_FRAMEWORK: &str = "/System/Library/PrivateFrameworks/Safari.framework";

/// The localization keys for Safari's private-window titles.
///
/// The first key formats a window showing a page, and the second key formats an empty private
/// window.
pub const SAFARI_TITLE_KEYS: [&str; 2] =
    ["%@, Private Browsing", "Private Browsing (window title)"];

/// The placeholders that Cocoa's localized title formats use for the page's title.
pub const COCOA_PLACEHOLDERS: &[&str] = &["%1$@", "%@"];

/// Safari: the English private-window titles, used when Safari's translations cannot be read.
///
/// - **Differs:** the English text of the second key of [`SAFARI_TITLE_KEYS`] is
///   `"Private Browsing"`.
/// - **Observed:** Safari's `Localizable` table on macOS 27.2.
/// - **Scope:** starting set and fallback for [`super::private`]'s Safari title loader.
pub fn safari_english_titles() -> PrivateTitles {
    PrivateTitles::from_formats(["%@, Private Browsing", "Private Browsing"], COCOA_PLACEHOLDERS)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const WINDOW: Frame = Frame {
        x: 100.0,
        y: 100.0,
        width: 800.0,
        height: 600.0,
    };

    #[rstest]
    #[case::gpg_suite("pinentry-mac", true)]
    #[case::in_another_case("Pinentry-Mac", true)]
    #[case::application("Preview", false)]
    #[case::shorter_than_the_prefix("pin", false)]
    fn passphrase_prompts_match_by_name(#[case] name: &str, #[case] expected: bool) {
        assert_eq!(is_passphrase_prompt(name), expected);
    }

    #[rstest]
    #[case::plain("1350", Some("1350"))]
    #[case::column_heading("q1, Column header cell", Some("q1"))]
    #[case::corner_column_then_row("region, Column header cell, Row header cell", Some("region"))]
    #[case::corner_row_then_column("region, Row header cell, Column header cell", Some("region"))]
    #[case::reference_tab("Column A reference tab", None)]
    #[case::row_reference_tab("Row 1 reference tab", None)]
    #[case::text_that_mentions_a_tab(
        "Column notes, reference tab list",
        Some("Column notes, reference tab list")
    )]
    fn numbers_cells_lose_their_kind(#[case] title: &str, #[case] expected: Option<&str>) {
        assert_eq!(cell_title(title.to_owned()).as_deref(), expected);
    }

    #[rstest]
    #[case::vs_code(&["terminal", "xterm", "column-select", "focus"], WebElement::Terminal)]
    #[case::the_list_of_rows(&["xterm-accessibility-tree"], WebElement::Terminal)]
    #[case::the_input_field(&["xterm-helper-textarea"], WebElement::Terminal)]
    #[case::live_region_and_xterm(&["live-region", "xterm-accessibility"], WebElement::Terminal)]
    #[case::standalone_live_region(&["live-region"], WebElement::LiveRegion)]
    #[case::another_word(&["terminal-xterm-host"], WebElement::Normal)]
    #[case::no_class(&[], WebElement::Normal)]
    fn xterm_js_classifies_web_elements(#[case] classes: &[&str], #[case] expected: WebElement) {
        let classes: Vec<CFString> = classes.iter().map(|class| CFString::new(class)).collect();
        let classes = CFArray::from_CFTypes(&classes);
        assert_eq!(classify_web_element(&classes.as_CFType()), expected);
    }

    #[rstest]
    fn an_element_without_classes_is_normal() {
        assert_eq!(classify_web_element(&CFString::new("xterm").as_CFType()), WebElement::Normal);
    }

    #[rstest]
    #[case::inside(200.0, 200.0, true)]
    #[case::straddles_the_top(200.0, 90.0, true)]
    #[case::scrolled_below(200.0, 700.0, false)]
    #[case::scrolled_above(200.0, 50.0, false)]
    #[case::touching_the_edge(900.0, 200.0, false)]
    fn elements_outside_the_window_are_out_of_view(
        #[case] x: f64,
        #[case] y: f64,
        #[case] visible: bool,
    ) {
        let element = Frame {
            x,
            y,
            width: 50.0,
            height: 20.0,
        };
        assert_eq!(element.intersects(WINDOW), visible);
    }

    #[rstest]
    #[case::clamped_in_a_page(0.0, Context::Document, true)]
    #[case::empty_wrapper_in_app_chrome(0.0, Context::Application, false)]
    #[case::visible_in_a_page(20.0, Context::Document, false)]
    fn frames_without_area_are_out_of_view_only_in_documents(
        #[case] height: f64,
        #[case] context: Context,
        #[case] out_of_view: bool,
    ) {
        let frame = Frame {
            x: 150.0,
            y: 400.0,
            width: 500.0,
            height,
        };
        assert_eq!(is_out_of_view(Some(frame), Some(WINDOW), context), out_of_view);
    }

    #[rstest]
    #[case::dialog("AXDialog", false)]
    #[case::app_dialog("AXApplicationDialog", true)]
    #[case::app_alert_dialog("AXApplicationAlertDialog", true)]
    #[case::standard("AXStandardWindow", false)]
    fn page_alert_subroles(#[case] subrole: &str, #[case] expected: bool) {
        assert_eq!(is_page_alert(subrole), expected);
    }

    #[rstest]
    #[case::code_style(Some("AXCodeStyleGroup"), true)]
    #[case::standard(Some("AXStandardWindow"), false)]
    #[case::none(None, false)]
    fn inline_style_groups_match_suffix(#[case] subrole: Option<&str>, #[case] expected: bool) {
        assert_eq!(is_inline_style_group(subrole), expected);
    }

    #[rstest]
    fn unwrap_inline_groups_unwraps_single_run_beside_line() {
        let run = |text: &str| Node {
            role: Role::InlineText,
            text: Some(text.to_owned()),
            ..Node::default()
        };
        let mut placed = vec![
            Placed {
                node: Node {
                    role: Role::Container,
                    children: vec![run("42")],
                    ..Node::default()
                },
                frame: Some(Frame {
                    x: 0.0,
                    y: 0.0,
                    width: 20.0,
                    height: 16.0,
                }),
            },
            Placed {
                node: run("hello"),
                frame: Some(Frame {
                    x: 30.0,
                    y: 0.0,
                    width: 50.0,
                    height: 16.0,
                }),
            },
        ];

        unwrap_inline_groups(&mut placed);
        restore_word_gaps(&mut placed);

        assert_eq!(placed[0].node.role, Role::InlineText);
        assert_eq!(placed[0].node.text.as_deref(), Some("42"));
        assert_eq!(placed[1].node.text.as_deref(), Some(" hello"));
    }
}
