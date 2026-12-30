//! The applications and windows on the desktop, as the window server and the workspace list
//! them.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::{Arc, LazyLock};

use atuin_common::string::StrExt as _;
use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use objc2_foundation::{NSFileManager, NSString};
use parking_lot::Mutex;

use super::element::{Element, Pid, str_of};
use super::{ffi, quirks};
use crate::backend::Screen;

/// The longest that one AX call may take. A hung application doesn't answer any call.
const MESSAGING_TIMEOUT_SECS: f32 = 1.0;

/// The window layer of the ordinary windows of every application.
const NORMAL_LAYER: i32 = 0;
/// The highest window layer where a dialog can appear: the layer of modal panels, where the
/// system agents show their prompts. The layers in between hold floating panels.
const MODAL_PANEL_LAYER: i32 = 8;

/// How many consecutive scans retry a missing bundle-id lookup for a process above
/// [`MODAL_PANEL_LAYER`] before treating the process as a non-agent.
const MAX_MISSING_BUNDLE_RETRIES: u8 = 3;

/// A constant `CFString` that can be shared across threads.
struct SharedCFString(CFString);

// SAFETY: an immutable `CFString` is safe to share across threads.
unsafe impl Send for SharedCFString {}
// SAFETY: an immutable `CFString` is safe to share across threads.
unsafe impl Sync for SharedCFString {}

static SCREEN_LOCKED_KEY: LazyLock<SharedCFString> =
    LazyLock::new(|| SharedCFString(CFString::from_static_string("CGSSessionScreenIsLocked")));

/// The bundle id of an application, such as `com.apple.Safari`.
///
/// The id stays the same in every language, unlike the application's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleId(Arc<str>);

impl BundleId {
    #[cfg(test)]
    pub fn new(id: &str) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The bundle ids of running applications. A lookup that succeeds is kept until the process
/// exits.
#[derive(Default)]
pub struct BundleIds(Mutex<HashMap<Pid, BundleId>>);

impl BundleIds {
    /// Returns the bundle id of the application with the process id `pid`.
    ///
    /// A failed lookup is tried again on the next call, so that a lookup that failed for a
    /// moment is not remembered for the life of the process.
    pub fn get(&self, pid: Pid) -> Option<BundleId> {
        if let Some(bundle_id) = self.0.lock().get(&pid) {
            return Some(bundle_id.clone());
        }
        let bundle_id = BundleId(bundle_id(pid)?.into());
        self.0.lock().insert(pid, bundle_id.clone());
        Some(bundle_id)
    }

    /// Whether the application `pid` has a bundle id, and `matches` accepts the id.
    pub fn matches(&self, pid: Pid, matches: impl FnOnce(&str) -> bool) -> bool {
        self.get(pid).is_some_and(|bundle_id| matches(bundle_id.as_str()))
    }

    /// Forgets the bundle id of `pid`, whose process exited. A new process can reuse the id.
    pub fn forget(&self, pid: Pid) {
        self.0.lock().remove(&pid);
    }

    /// Forgets the bundle ids of the processes that `kept` rejects.
    pub fn retain(&self, kept: impl Fn(&Pid) -> bool) {
        self.0.lock().retain(|pid, _| kept(pid));
    }
}

/// Tracks a process above [`MODAL_PANEL_LAYER`] whose bundle id has not been resolved yet.
#[derive(Clone, Copy)]
struct MissingBundle {
    pid: Pid,
    attempts: u8,
}

/// The processes that own windows on screen, as the last scan found them. The lists keep their
/// allocations from one scan to the next.
#[derive(Default)]
pub struct WindowOwners {
    /// The applications whose windows capture reads, frontmost first.
    pub readable: Vec<Pid>,
    /// The processes that own a window above the modal panels and are confirmed not to be system
    /// prompt agents, or whose bundle id remained absent across [`MAX_MISSING_BUNDLE_RETRIES`]
    /// scans.
    ///
    /// Such a process can own many of those windows. For example, the menu bar's process owns one
    /// for each menu bar item.
    others: Vec<Pid>,
    /// The `others` of the scan before.
    earlier_others: Vec<Pid>,
    /// Processes above [`MODAL_PANEL_LAYER`] whose bundle id lookup returned `None` on this scan,
    /// so subsequent scans can retry transient LaunchServices registration delays.
    missing: Vec<MissingBundle>,
    /// The `missing` entries of the scan before.
    earlier_missing: Vec<MissingBundle>,
}

impl WindowOwners {
    /// Lists the owners of the windows on screen.
    ///
    /// Capture reads normal windows, modal panels, and the prompts of system agents, which can
    /// sit above every other layer.
    pub fn collect(&mut self, bundles: &BundleIds) {
        self.begin_scan();
        visit_windows(|pid, layer| {
            self.classify_window(pid, layer, |pid| bundles.get(pid));
            ControlFlow::Continue(())
        });
    }

    fn begin_scan(&mut self) {
        self.readable.clear();
        std::mem::swap(&mut self.others, &mut self.earlier_others);
        self.others.clear();
        std::mem::swap(&mut self.missing, &mut self.earlier_missing);
        self.missing.clear();
    }

    fn classify_window(
        &mut self,
        pid: Pid,
        layer: i32,
        lookup: impl FnOnce(Pid) -> Option<BundleId>,
    ) {
        if self.readable.contains(&pid) {
            return;
        }
        if (NORMAL_LAYER..=MODAL_PANEL_LAYER).contains(&layer) {
            self.readable.push(pid);
            return;
        }
        if layer <= MODAL_PANEL_LAYER
            || self.others.contains(&pid)
            || self.missing.iter().any(|entry| entry.pid == pid)
        {
            return;
        }
        if self.earlier_others.contains(&pid) {
            self.others.push(pid);
            return;
        }
        match lookup(pid) {
            Some(bundle_id) if quirks::shows_only_prompts(bundle_id.as_str()) => {
                self.readable.push(pid);
            }
            Some(_) => {
                self.others.push(pid);
            }
            None => {
                let previous = self
                    .earlier_missing
                    .iter()
                    .find(|entry| entry.pid == pid)
                    .map_or(0, |entry| entry.attempts);
                let attempts = previous.saturating_add(1);
                if attempts >= MAX_MISSING_BUNDLE_RETRIES {
                    self.others.push(pid);
                } else {
                    self.missing.push(MissingBundle { pid, attempts });
                }
            }
        }
    }

    /// Forgets every owner, as when the screen locks.
    pub fn clear(&mut self) {
        self.readable.clear();
        self.others.clear();
        self.earlier_others.clear();
        self.missing.clear();
        self.earlier_missing.clear();
    }

    /// Whether the process `pid` owns a window on screen, regardless of whether capture reads it.
    pub fn owns_a_window(&self, pid: Pid) -> bool {
        self.readable.contains(&pid)
            || self.others.contains(&pid)
            || self.missing.iter().any(|entry| entry.pid == pid)
    }
}

/// Appends to `apps` the applications that a person works with, which are the ones with an
/// icon in the Dock, unless `apps` holds them already.
///
/// An application whose windows are all minimized doesn't own a window on screen, and its
/// windows are still worth reading.
pub fn append_regular_apps(apps: &mut Vec<Pid>) {
    autoreleasepool(|_| {
        let running = NSWorkspace::sharedWorkspace().runningApplications();
        for index in 0..running.count() {
            let app = running.objectAtIndex(index);
            let pid = Pid::new(app.processIdentifier());
            if app.activationPolicy() == NSApplicationActivationPolicy::Regular
                && !apps.contains(&pid)
            {
                apps.push(pid);
            }
        }
    });
}

/// Returns the process id of the frontmost application.
pub fn frontmost_pid() -> Option<Pid> {
    autoreleasepool(|_| {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        Some(Pid::new(app.processIdentifier()))
    })
}

/// Lists the applications whose windows capture may read: the ones that own a window on
/// screen, frontmost first, and then the other regular applications.
pub fn readable_apps(bundles: &BundleIds) -> Vec<Pid> {
    let mut owners = WindowOwners::default();
    owners.collect(bundles);
    let mut apps = owners.readable;
    append_regular_apps(&mut apps);
    apps
}

/// A terminal emulator's English name and macOS bundle identifiers.
struct Terminal {
    name: &'static str,
    bundles: &'static [&'static str],
}

/// Terminal emulators that capture leaves out.
///
/// An application's name follows the language of the system, whereas its bundle id stays the same.
const TERMINALS: &[Terminal] = &[
    Terminal {
        name: "Alacritty",
        bundles: &["org.alacritty"],
    },
    Terminal {
        name: "contour",
        bundles: &["org.contourterminal.Contour"],
    },
    Terminal {
        name: "cool-retro-term",
        bundles: &["com.yourcompany.cool-retro-term"],
    },
    Terminal {
        name: "Ghostty",
        bundles: &["com.mitchellh.ghostty"],
    },
    Terminal {
        name: "Hyper",
        bundles: &["co.zeit.hyper"],
    },
    Terminal {
        name: "iTerm2",
        bundles: &["com.googlecode.iterm2"],
    },
    Terminal {
        name: "kitty",
        bundles: &["net.kovidgoyal.kitty"],
    },
    Terminal {
        name: "rio",
        bundles: &["com.raphaelamorim.rio"],
    },
    Terminal {
        name: "Tabby",
        bundles: &["org.tabby"],
    },
    Terminal {
        name: "Terminal",
        bundles: &["com.apple.Terminal"],
    },
    Terminal {
        name: "Warp",
        bundles: &["dev.warp.Warp-Stable", "dev.warp.Warp-Preview", "dev.warp.Warp-Dev"],
    },
    Terminal {
        name: "WezTerm",
        bundles: &["com.github.wez.wezterm"],
    },
];

/// Whether `name` is the English name of a terminal emulator.
pub fn is_terminal_name(name: &str) -> bool {
    TERMINALS.iter().any(|terminal| terminal.name.eq_ignore_ascii_case(name))
}

/// The running application whose name in the language of the system is `name`, ignoring
/// case. A regular application, which has an icon in the Dock, comes before the others.
pub fn running_app_named(name: &str) -> Option<Pid> {
    if name.is_empty() {
        return None;
    }
    autoreleasepool(|pool| {
        let running = NSWorkspace::sharedWorkspace().runningApplications();
        let mut found = None;
        for index in 0..running.count() {
            let app = running.objectAtIndex(index);
            let matches = app.localizedName().is_some_and(|localized| {
                // SAFETY: `pool` is the innermost autorelease pool, and the slice does not escape.
                unsafe { localized.to_str(pool) }.eq_ignoring_case(name)
            });
            if !matches {
                continue;
            }
            let pid = Pid::new(app.processIdentifier());
            if app.activationPolicy() == NSApplicationActivationPolicy::Regular {
                return Some(pid);
            }
            found.get_or_insert(pid);
        }
        found
    })
}

/// The names of the installed terminal emulators in the language of the system, as Finder
/// shows them.
pub fn localized_terminal_names() -> Vec<String> {
    autoreleasepool(|_| {
        let workspace = NSWorkspace::sharedWorkspace();
        let files = NSFileManager::defaultManager();
        TERMINALS
            .iter()
            .flat_map(|terminal| terminal.bundles)
            .filter_map(|bundle_id| {
                let url = workspace
                    .URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle_id))?;
                let path = url.path()?;
                let mut name = files.displayNameAtPath(&path).to_string();
                if let Some(stem) = name.strip_suffix(".app") {
                    name.truncate(stem.len());
                }
                Some(name)
            })
            .collect()
    })
}

/// Returns the bundle id of the application with the process id `pid`.
fn bundle_id(pid: Pid) -> Option<String> {
    autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid.raw())?;
        Some(app.bundleIdentifier()?.to_string())
    })
}

/// Whether the application with this bundle id is a terminal emulator.
pub fn is_terminal_bundle(bundle_id: &str) -> bool {
    TERMINALS.iter().any(|terminal| terminal.bundles.contains(&bundle_id))
}

/// Whether the application `pid`, named `name`, is a terminal emulator.
pub fn is_terminal(pid: Pid, name: &str, bundles: &BundleIds) -> bool {
    bundles.matches(pid, is_terminal_bundle) || is_terminal_name(name)
}

/// Whether the running application `pid` is a terminal emulator, checking its bundle id first and
/// falling back to its localized name.
pub fn is_terminal_app(pid: Pid, bundles: &BundleIds) -> bool {
    if bundles.matches(pid, is_terminal_bundle) {
        return true;
    }
    autoreleasepool(|pool| {
        let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid.raw())
        else {
            return false;
        };
        let Some(localized) = app.localizedName() else {
            return false;
        };
        // SAFETY: `pool` is the innermost autorelease pool, and the slice does not escape.
        is_terminal_name(unsafe { localized.to_str(pool) })
    })
}

/// Whether `element` has the role of a window, sheet, or drawer.
///
/// Finder reports its desktop as its focused window when the user works on the desktop. The
/// desktop is a scroll area, which capture does not treat as a window.
pub fn is_window_element(element: &Element) -> bool {
    let Some(role) = element.attribute("AXRole").and_then(|value| value.downcast::<CFString>())
    else {
        return false;
    };
    matches!(&*str_of(&role), "AXWindow" | "AXSheet" | "AXDrawer")
}

/// Returns the focused window of `app`.
pub fn focused_window(app: Pid) -> Option<Element> {
    Element::application(app).element("AXFocusedWindow").filter(is_window_element)
}

/// Calls `visit` with the owner and the layer of every on-screen window, front to back.
fn visit_windows(mut visit: impl FnMut(Pid, i32) -> ControlFlow<()>) {
    let options = ffi::CG_WINDOW_LIST_ON_SCREEN_ONLY | ffi::CG_WINDOW_LIST_EXCLUDE_DESKTOP;
    // SAFETY: the function returns a new array that the caller owns, or null.
    let list = unsafe { ffi::CGWindowListCopyWindowInfo(options, 0) };
    if list.is_null() {
        return;
    }
    // SAFETY: `list` is a non-null array that the caller owns.
    let windows: CFArray = unsafe { CFArray::wrap_under_create_rule(list) };
    // SAFETY: `kCGWindowOwnerPID` is a constant symbol for the lifetime of the process.
    let pid_key_ref = unsafe { ffi::kCGWindowOwnerPID };
    // SAFETY: `pid_key_ref` is a valid constant string for the lifetime of the process.
    let pid_key = unsafe { CFString::wrap_under_get_rule(pid_key_ref) };
    // SAFETY: `kCGWindowLayer` is a constant symbol for the lifetime of the process.
    let layer_key_ref = unsafe { ffi::kCGWindowLayer };
    // SAFETY: `layer_key_ref` is a valid constant string for the lifetime of the process.
    let layer_key = unsafe { CFString::wrap_under_get_rule(layer_key_ref) };
    let number = |window: &CFDictionary, key: &CFString| {
        let value = window.find(key.as_CFTypeRef().cast())?;
        // SAFETY: the dictionary holds live CoreFoundation objects.
        unsafe { CFType::wrap_under_get_rule(*value) }.downcast::<CFNumber>()?.to_i32()
    };
    for window in &windows {
        // SAFETY: every entry of the window list is a dictionary.
        let window: CFDictionary = unsafe { CFDictionary::wrap_under_get_rule((*window).cast()) };
        if let Some(layer) = number(&window, &layer_key)
            && let Some(pid) = number(&window, &pid_key)
            && visit(Pid::new(pid), layer).is_break()
        {
            return;
        }
    }
}

/// Returns whether the login session of this process shows its lock screen.
pub fn screen_now() -> Screen {
    if screen_is_locked() {
        Screen::Locked
    } else {
        Screen::Unlocked
    }
}

/// Whether the login session of this process shows its lock screen.
fn screen_is_locked() -> bool {
    // SAFETY: the function returns a new dictionary that the caller owns, or null when the
    // process doesn't have a login session.
    let session = unsafe { ffi::CGSessionCopyCurrentDictionary() };
    if session.is_null() {
        return false;
    }
    // SAFETY: `session` is a non-null dictionary that the caller owns.
    let session: CFDictionary = unsafe { CFDictionary::wrap_under_create_rule(session) };
    session
        .find(SCREEN_LOCKED_KEY.0.as_CFTypeRef().cast())
        // SAFETY: the dictionary holds live CoreFoundation objects.
        .map(|value| unsafe { CFType::wrap_under_get_rule(*value) })
        .and_then(|value| value.downcast::<CFBoolean>())
        .is_some_and(bool::from)
}

pub fn set_messaging_timeout() {
    // SAFETY: the system-wide element is live. Setting the timeout on it sets the default for
    // every element of this process.
    unsafe {
        ffi::AXUIElementSetMessagingTimeout(
            Element::system_wide().as_ptr(),
            MESSAGING_TIMEOUT_SECS,
        );
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// Terminal comes with every macOS, so the installed terminals always have a name.
    #[rstest]
    fn the_installed_terminals_have_localized_names() {
        let names = localized_terminal_names();
        assert!(!names.is_empty());
        let is_bundle_name = |name: &str| {
            std::path::Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        };
        assert!(names.iter().all(|name| !name.is_empty() && !is_bundle_name(name)), "{names:?}");
    }

    #[rstest]
    fn no_running_application_has_an_empty_name() {
        assert_eq!(running_app_named(""), None);
    }

    #[rstest]
    #[case::apple_terminal("com.apple.Terminal", true)]
    #[case::contour("org.contourterminal.Contour", true)]
    #[case::cool_retro_term("com.yourcompany.cool-retro-term", true)]
    #[case::warp_stable("dev.warp.Warp-Stable", true)]
    #[case::warp_preview("dev.warp.Warp-Preview", true)]
    #[case::warp_dev("dev.warp.Warp-Dev", true)]
    #[case::safari("com.apple.Safari", false)]
    fn terminal_bundle_table_covers_all_known_terminals(
        #[case] bundle: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(is_terminal_bundle(bundle), expected);
    }

    /// A transient `None` bundle lookup for a layer > 8 prompt agent is retried on subsequent
    /// scans rather than hiding the agent permanently.
    #[rstest]
    fn window_owners_retries_transient_missing_bundle_for_prompt_agent() {
        let mut owners = WindowOwners::default();
        let agent = Pid::new(50);

        // Scan 1: transient `None` (even across multiple windows owned by the same process).
        owners.begin_scan();
        owners.classify_window(agent, 1000, |_| None);
        owners.classify_window(agent, 1000, |_| panic!("must not query twice in one scan"));
        assert!(!owners.readable.contains(&agent));
        assert!(owners.owns_a_window(agent));

        // Scan 2: LaunchServices now knows the bundle id.
        owners.begin_scan();
        owners.classify_window(agent, 1000, |_| Some(BundleId("com.apple.SecurityAgent".into())));
        assert_eq!(owners.readable, [agent]);
    }

    /// A process whose bundle lookup returns `None` repeatedly stops being queried after
    /// [`MAX_MISSING_BUNDLE_RETRIES`] scans, and a confirmed non-agent stops after one scan.
    #[rstest]
    fn window_owners_caches_non_agents_and_gives_up_on_bundleless_daemons() {
        let mut owners = WindowOwners::default();
        let daemon = Pid::new(60);
        let menu_bar = Pid::new(70);

        // Scan 1: menu bar confirmed non-agent; daemon missing (attempt 1).
        owners.begin_scan();
        owners.classify_window(menu_bar, 25, |_| Some(BundleId("com.apple.controlcenter".into())));
        owners.classify_window(daemon, 25, |_| None);

        // Scan 2: menu bar skipped without lookup; daemon retried (attempt 2).
        owners.begin_scan();
        owners.classify_window(menu_bar, 25, |_| panic!("confirmed non-agent must be cached"));
        owners.classify_window(daemon, 25, |_| None);

        // Scan 3: daemon reaches MAX_MISSING_BUNDLE_RETRIES and moves into `others`.
        owners.begin_scan();
        owners.classify_window(daemon, 25, |_| None);

        // Scan 4: daemon is now cached and skipped without lookup.
        owners.begin_scan();
        owners.classify_window(daemon, 25, |_| panic!("exhausted daemon must be cached"));
        assert!(owners.owns_a_window(daemon));
        assert!(!owners.readable.contains(&daemon));
    }

    /// When a process disappears from a scan or `clear` runs, its missing-bundle retry count and
    /// cached non-agent status reset so a later appearance gets a full set of retries.
    #[rstest]
    fn window_owners_resets_retries_after_absence_and_clear() {
        let mut owners = WindowOwners::default();
        let pid = Pid::new(80);

        // Two failed lookups put `pid` one scan short of giving up.
        for _ in 0..2 {
            owners.begin_scan();
            owners.classify_window(pid, 1000, |_| None);
        }

        // Absent on the next scan resets its attempt count.
        owners.begin_scan();
        assert!(!owners.owns_a_window(pid));

        // Returning gets the full `MAX_MISSING_BUNDLE_RETRIES` attempts again.
        for _ in 0..MAX_MISSING_BUNDLE_RETRIES {
            owners.begin_scan();
            let mut called = false;
            owners.classify_window(pid, 1000, |_| {
                called = true;
                None
            });
            assert!(called);
        }

        // Now exhausted and cached as a non-agent.
        owners.begin_scan();
        owners.classify_window(pid, 1000, |_| panic!("exhausted pid must be cached"));

        // Calling `clear` drops the cached non-agent entry so the next scan retries.
        owners.clear();
        owners.begin_scan();
        owners.classify_window(pid, 1000, |_| Some(BundleId::new("com.apple.SecurityAgent")));
        assert_eq!(owners.readable, [pid]);
    }
}
