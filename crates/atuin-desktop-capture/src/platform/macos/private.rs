//! Finds out whether a window belongs to a browser's private browsing mode.
//!
//! A window counts as private only when it carries a mark of a private window, or when it is an
//! unattributed non-standard browser dialog and that browser has an open private window. A check
//! that cannot finish fails with an error so capture does not store any of the window.

use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use atuin_common::collections::ForgetfulMap;
use atuin_common::path::PathBufExt as _;
use core_foundation::base::{CFType, TCFType};
use core_foundation::data::CFData;
use core_foundation::dictionary::CFDictionary;
use core_foundation::propertylist::{CFPropertyList, create_with_data, kCFPropertyListImmutable};
use core_foundation::string::CFString;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::{NSBundle, NSString};
use parking_lot::Mutex;
use tracing::debug;

use super::desktop::BundleId;
use super::element::{AttributeNames, Element, Pid, elements_of, is_text, str_of, string_of};
use super::quirks;
use crate::backend::Error;
use crate::private_windows::{
    self, FIREFOX_MARKER_ID, Marker, PrivateTitles, Translations, chromium_titles,
};

/// How many applications and windows the caches hold. A full cache is emptied and fills again
/// as windows are read.
const MAX_ENTRIES: NonZeroUsize = NonZeroUsize::new(1_000).unwrap();

/// How many levels below a window Firefox's "end private session" button sits: a group, the
/// toolbar, and the button.
const MARKER_DEPTH: usize = 3;

/// How far above an element its window may be. The check of a deeper element fails.
const MAX_WINDOW_DEPTH: usize = 64;

/// How long a browser whose translations can't be read keeps its English titles before a read
/// tries the translations again.
const RETRY_TRANSLATIONS: Duration = Duration::from_secs(60);

/// The frameworks of an application bundle, below its root.
const FRAMEWORKS: &str = "Contents/Frameworks";
/// The suffix of a language's directory in a framework's resources. For example, `en.lproj`.
const PACK_SUFFIX: &str = ".lproj";
const ENGLISH_PACK_DIR: &str = "en.lproj";
const PACK_FILE: &str = "locale.pak";
/// The language of the pack that holds the known English formats.
const ENGLISH: &str = "en";

static ELEMENT_WINDOW_ATTRIBUTES: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(["AXRole", "AXSubrole", "AXTitle", "AXWindow"]));

static WINDOW_META_ATTRIBUTES: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(["AXSubrole", "AXTitle"]));

static ANCESTOR_ATTRIBUTES: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(["AXRole", "AXParent"]));

static MARKER_WITH_CHILDREN: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(["AXRole", "AXDOMIdentifier", "AXChildren"]));

static MARKER_LEAF: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(["AXRole", "AXDOMIdentifier"]));

/// How a browser marks its private windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrivateMarking {
    /// Firefox marks a private window with a toolbar button and with its English title.
    Gecko,
    /// The browser marks a private window only in its title.
    Title,
}

/// What a browser's private windows look like.
#[derive(Debug, Clone)]
struct Marks {
    marking: PrivateMarking,
    titles: Arc<PrivateTitles>,
}

/// What capture knows about the private windows of one process, keyed by a resolved bundle id.
struct CachedKnown {
    /// The bundle id, which tells a process apart from a later one that reuses the same pid.
    bundle_id: BundleId,
    /// The marks of the process's private windows, or `None` for an application that isn't a
    /// known browser.
    marks: Option<Marks>,
    /// When the next read looks for the marks again, for marks that stand in for translations
    /// that couldn't be read.
    retry_at: Option<Instant>,
}

/// Uncached result of inspecting one process's browser marks.
struct FoundMarks {
    bundle_id: Option<BundleId>,
    marks: Option<Marks>,
    retry_at: Option<Instant>,
}

/// A resolved browser window with its subrole and title.
struct WindowMeta {
    window: Element,
    subrole: Option<CFString>,
    title: Option<CFString>,
}

/// Remembers what each browser's private windows look like, and which windows carry a marker.
pub struct PrivateWindowChecker {
    known: Mutex<ForgetfulMap<Pid, CachedKnown>>,
    /// The windows of Firefox that carry the marker.
    ///
    /// A window stays private for as long as it is open. A window without the marker is searched
    /// again on each read, because Firefox can expose the window before its toolbar.
    marked: Mutex<ForgetfulMap<Element, ()>>,
}

impl Default for PrivateWindowChecker {
    fn default() -> Self {
        Self {
            known: Mutex::new(ForgetfulMap::new(MAX_ENTRIES)),
            marked: Mutex::new(ForgetfulMap::new(MAX_ENTRIES)),
        }
    }
}

impl PrivateWindowChecker {
    /// Whether `element`, which belongs to the process `pid` with the bundle id `bundle_id`,
    /// is part of a private window. A sheet or a dialog takes the privacy of its window.
    ///
    /// # Errors
    ///
    /// Fails when the check can't tell, such as when the browser doesn't answer an AX call of
    /// the check in time, or when the application of `pid` can't be looked up.
    pub fn is_private(
        &self,
        element: &Element,
        pid: Pid,
        bundle_id: Option<BundleId>,
    ) -> Result<bool, Error> {
        let Some(marks) = self.marks(pid, bundle_id)? else {
            return Ok(false);
        };
        let meta = resolve_window_meta(element)?;
        let subrole_str = meta.subrole.as_ref().map(str_of);
        if subrole_str.as_deref() == Some("AXStandardWindow") {
            return self.check_standard_window(&meta.window, meta.title.as_ref(), &marks);
        }
        if marks.marking == PrivateMarking::Title
            && let Some(alert) =
                quirks::page_alert_in(&meta.window, subrole_str.as_deref()).map_err(ax_failure)?
            && let Some(owner) =
                quirks::window_showing(&alert, &meta.window, pid).map_err(ax_failure)?
        {
            let owner_title = title_of(&owner);
            return private_windows::is_private(
                Marker::Unused,
                owner_title.as_deref(),
                &marks.titles,
            );
        }
        if let Some(title) = &meta.title
            && marks.titles.matches(&str_of(title))
        {
            return Ok(true);
        }
        // A non-standard browser dialog window without an identified owner window is treated as
        // private whenever the browser currently has an open private standard window.
        self.has_any_private_standard_window(pid, &marks)
    }

    /// Checks whether a standard browser window is private.
    fn check_standard_window(
        &self,
        window: &Element,
        title: Option<&CFString>,
        marks: &Marks,
    ) -> Result<bool, Error> {
        let marker = match marks.marking {
            PrivateMarking::Gecko => self.marker(window),
            PrivateMarking::Title => Marker::Unused,
        };
        if marker == Marker::Present {
            return Ok(true);
        }
        if marker == Marker::Unknown {
            return Err(Error::NoAnswer);
        }
        if marks.titles.is_empty() {
            return Ok(false);
        }
        let title_str = title.map(str_of);
        let title_ref = title_str.as_deref().unwrap_or("");
        private_windows::is_private(marker, Some(title_ref), &marks.titles)
    }

    /// Whether the browser process `pid` currently has any open private `AXStandardWindow`.
    ///
    /// Fails closed with [`Error::NoAnswer`] when the window list can't be read, or when no
    /// window is known to be private and the check of some window can't finish. For example, the
    /// check of a Firefox window that doesn't have its toolbar yet can't finish.
    fn has_any_private_standard_window(&self, pid: Pid, marks: &Marks) -> Result<bool, Error> {
        let windows = Element::application(pid).try_attribute("AXWindows").map_err(ax_failure)?;
        let windows = || windows.as_ref().map(elements_of).unwrap_or_default();
        // Only standard windows carry a known marker, so a known marker answers without any
        // further AX call.
        if windows().any(|window| self.marked.lock().contains_key(&window)) {
            return Ok(true);
        }
        any_private(windows().map(|window| self.is_private_standard_candidate(&window, marks)))
    }

    /// Whether `candidate` is a private standard window, which is `false` for any other window.
    fn is_private_standard_candidate(
        &self,
        candidate: &Element,
        marks: &Marks,
    ) -> Result<bool, Error> {
        let values = candidate.try_attributes(&WINDOW_META_ATTRIBUTES).map_err(ax_failure)?;
        let subrole =
            values.try_get(0).map_err(ax_failure)?.and_then(|value| value.downcast::<CFString>());
        if subrole.as_ref().is_none_or(|s| *str_of(s) != *"AXStandardWindow") {
            return Ok(false);
        }
        let title =
            values.try_get(1).map_err(ax_failure)?.and_then(|value| value.downcast::<CFString>());
        self.check_standard_window(candidate, title.as_ref(), marks)
    }

    /// Whether `window` carries Firefox's marker.
    fn marker(&self, window: &Element) -> Marker {
        if self.marked.lock().contains_key(window) {
            return Marker::Present;
        }
        match has_marker(window) {
            Ok(true) => {
                self.marked.lock().insert(window.clone(), ());
                Marker::Present
            }
            Ok(false) => Marker::Absent,
            Err(error) => {
                debug!(%error, "the search for the private window's button failed");
                Marker::Unknown
            }
        }
    }

    /// The marks of the private windows of the process `pid`.
    ///
    /// Cached entries are trusted only when `bundle_id` is `Some`, so PID reuse by a process
    /// without a bundle id cannot inherit stale marks.
    fn marks(&self, pid: Pid, bundle_id: Option<BundleId>) -> Result<Option<Marks>, Error> {
        self.marks_with(pid, bundle_id, Instant::now(), find_marks)
    }

    fn marks_with(
        &self,
        pid: Pid,
        bundle_id: Option<BundleId>,
        now: Instant,
        lookup: impl FnOnce(Pid, Option<BundleId>, Instant) -> Result<FoundMarks, Error>,
    ) -> Result<Option<Marks>, Error> {
        if let Some(bid) = &bundle_id
            && let Some(cached) = self.known.lock().get(&pid)
            && cached.bundle_id == *bid
            && cached.retry_at.is_none_or(|retry_at| now < retry_at)
        {
            return Ok(cached.marks.clone());
        }
        let found = lookup(pid, bundle_id, now)?;
        if let Some(bundle_id) = found.bundle_id {
            self.known.lock().insert(pid, CachedKnown {
                bundle_id,
                marks: found.marks.clone(),
                retry_at: found.retry_at,
            });
        }
        Ok(found.marks)
    }
}

impl FoundMarks {
    const fn unmarked(bundle_id: Option<BundleId>) -> Self {
        Self {
            bundle_id,
            marks: None,
            retry_at: None,
        }
    }

    fn gecko(bundle_id: Option<BundleId>) -> Self {
        Self {
            bundle_id,
            marks: Some(Marks {
                marking: PrivateMarking::Gecko,
                titles: Arc::new(quirks::gecko_private_titles()),
            }),
            retry_at: None,
        }
    }

    /// Builds marks for a browser that marks private windows in their titles.
    ///
    /// `english` supplies fallback titles when translations cannot be read. Translations that
    /// were not read in full are retried after [`RETRY_TRANSLATIONS`] from `now`.
    fn titled(
        bundle_id: Option<BundleId>,
        translations: Option<Translations>,
        english: fn() -> PrivateTitles,
        now: Instant,
    ) -> Self {
        let retry_at = match &translations {
            Some(Translations::Complete(_)) => None,
            Some(Translations::Partial(_)) => {
                debug!("some of the browser's translations can't be read");
                Some(now + RETRY_TRANSLATIONS)
            }
            None => {
                debug!("the browser's translations can't be read, so the English titles apply");
                Some(now + RETRY_TRANSLATIONS)
            }
        };
        let titles = match translations {
            Some(Translations::Complete(titles) | Translations::Partial(titles)) => titles,
            None => english(),
        };
        Self {
            bundle_id,
            marks: Some(Marks {
                marking: PrivateMarking::Title,
                titles: Arc::new(titles),
            }),
            retry_at,
        }
    }
}

/// Finds the marks of the private windows of the process `pid`, whose bundle id is `bundle_id`,
/// at `now`.
///
/// Fails when the process isn't known as a running application.
fn find_marks(pid: Pid, bundle_id: Option<BundleId>, now: Instant) -> Result<FoundMarks, Error> {
    let bundle = bundle_path(pid)?;
    // Safari is also known by its bundle, so that its check doesn't depend on the lookup of
    // its bundle id alone.
    let safari = bundle_id.as_ref().is_some_and(|bundle_id| quirks::is_safari(bundle_id.as_str()))
        || bundle.as_deref().is_some_and(quirks::is_safari_bundle);
    Ok(match bundle {
        _ if safari => FoundMarks::titled(
            bundle_id,
            safari_private_titles(),
            quirks::safari_english_titles,
            now,
        ),
        None => FoundMarks::unmarked(bundle_id),
        Some(bundle) if quirks::holds_gecko(&bundle) => FoundMarks::gecko(bundle_id),
        Some(bundle) => match titles_in_packs(bundle) {
            Packs::Absent => FoundMarks::unmarked(bundle_id),
            Packs::Read(Translations::Complete(titles)) if titles.is_empty() => {
                FoundMarks::unmarked(bundle_id)
            }
            Packs::Read(translations) => FoundMarks::titled(
                bundle_id,
                Some(translations),
                PrivateTitles::chromium_in_english,
                now,
            ),
            Packs::Unreadable => {
                FoundMarks::titled(bundle_id, None, PrivateTitles::chromium_in_english, now)
            }
        },
    })
}

/// Resolves the `AXWindow` holding `element` together with its `AXSubrole` and `AXTitle`,
/// batching `[AXRole, AXSubrole, AXTitle, AXWindow]` into one AX call on `element`.
fn resolve_window_meta(element: &Element) -> Result<WindowMeta, Error> {
    let values = element.try_attributes(&ELEMENT_WINDOW_ATTRIBUTES).map_err(ax_failure)?;
    let role = values.try_get(0).map_err(ax_failure)?;
    if role.as_ref().is_some_and(|value| is_text(value, "AXWindow")) {
        let subrole =
            values.try_get(1).map_err(ax_failure)?.and_then(|value| value.downcast::<CFString>());
        let title =
            values.try_get(2).map_err(ax_failure)?.and_then(|value| value.downcast::<CFString>());
        return Ok(WindowMeta {
            window: element.clone(),
            subrole,
            title,
        });
    }
    let named = values.try_get(3).map_err(ax_failure)?.and_then(Element::from_value);
    let window = window_of(element, named)?;
    let meta = window.try_attributes(&WINDOW_META_ATTRIBUTES).map_err(ax_failure)?;
    let subrole =
        meta.try_get(0).map_err(ax_failure)?.and_then(|value| value.downcast::<CFString>());
    let title = meta.try_get(1).map_err(ax_failure)?.and_then(|value| value.downcast::<CFString>());
    Ok(WindowMeta {
        window,
        subrole,
        title,
    })
}

/// Finds the enclosing `AXWindow` of a non-window `element`.
///
/// Checks `named`, the element's `AXWindow` attribute, first and then walks `AXParent` with
/// batched `[AXRole, AXParent]` calls.
fn window_of(element: &Element, named: Option<Element>) -> Result<Element, Error> {
    if let Some(named) = named {
        let role = named.try_attribute("AXRole").map_err(ax_failure)?;
        if role.as_ref().is_some_and(|value| is_text(value, "AXWindow")) {
            return Ok(named);
        }
    }
    let mut current = element
        .try_attribute("AXParent")
        .map_err(ax_failure)?
        .and_then(Element::from_value)
        .ok_or(Error::NoAnswer)?;
    for _ in 0..MAX_WINDOW_DEPTH {
        let values = current.try_attributes(&ANCESTOR_ATTRIBUTES).map_err(ax_failure)?;
        let role = values.try_get(0).map_err(ax_failure)?;
        if role.as_ref().is_some_and(|value| is_text(value, "AXWindow")) {
            return Ok(current);
        }
        current = values
            .try_get(1)
            .map_err(ax_failure)?
            .and_then(Element::from_value)
            .ok_or(Error::NoAnswer)?;
    }
    debug!("the window of an element of a browser can't be found");
    Err(Error::NoAnswer)
}

/// The title of `window`, which is empty for a window without a title. Returns `None` when the
/// title can't be read.
fn title_of(window: &Element) -> Option<String> {
    match window.try_attribute("AXTitle") {
        Ok(title) => Some(title.as_ref().and_then(string_of).unwrap_or_default()),
        Err(error) => {
            debug!(error, "the title of a browser window can't be read");
            None
        }
    }
}

/// Whether an element near the top of the standard `window` is Firefox's button that clears the
/// private session. Web areas are skipped because the button is part of the browser's interface.
///
/// Fails when an AX call fails before the button is found, or when the standard window has not
/// exposed any toolbar yet.
fn has_marker(window: &Element) -> Result<bool, Error> {
    let mut level = window
        .try_attribute("AXChildren")
        .map_err(ax_failure)?
        .map_or_else(Vec::new, |children| elements_of(&children).collect());
    let mut next = Vec::new();
    let mut toolbars = 0_usize;
    for depth in 1..=MARKER_DEPTH {
        let attributes = if depth < MARKER_DEPTH {
            &*MARKER_WITH_CHILDREN
        } else {
            &*MARKER_LEAF
        };
        // The search order doesn't matter, and popping keeps the buffer.
        while let Some(element) = level.pop() {
            let values = element.try_attributes(attributes).map_err(ax_failure)?;
            let role = values
                .try_get(0)
                .map_err(ax_failure)?
                .and_then(|value| value.downcast::<CFString>());
            match role.as_ref().map(str_of).as_deref() {
                Some("AXButton") => {
                    let id = values.try_get(1).map_err(ax_failure)?;
                    if id.as_ref().is_some_and(|value| is_text(value, FIREFOX_MARKER_ID)) {
                        return Ok(true);
                    }
                }
                Some("AXToolbar") => toolbars += 1,
                Some("AXWebArea") => continue,
                _ => {}
            }
            if depth < MARKER_DEPTH
                && let Some(children) = values.try_get(2).map_err(ax_failure)?
            {
                next.extend(elements_of(&children));
            }
        }
        std::mem::swap(&mut level, &mut next);
    }
    if toolbars == 0 {
        debug!("a main window of Firefox doesn't have a toolbar yet");
        return Err(Error::NoAnswer);
    }
    Ok(false)
}

/// Whether any of the `checks` of windows found a private window.
///
/// One private window answers `true` even when other checks failed. Without a private window, a
/// failed check fails the whole answer, because the window of that check may be private.
fn any_private(checks: impl IntoIterator<Item = Result<bool, Error>>) -> Result<bool, Error> {
    let mut unanswered = false;
    for check in checks {
        match check {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(_) => unanswered = true,
        }
    }
    if unanswered {
        Err(Error::NoAnswer)
    } else {
        Ok(false)
    }
}

fn ax_failure(error: i32) -> Error {
    debug!(error, "an AX call of the private-window check failed");
    Error::NoAnswer
}

/// The root of the bundle of the process `pid`, or `None` for an application without a bundle.
///
/// Fails when the process isn't known as a running application, or when an application with a
/// bundle id doesn't tell where its bundle is.
fn bundle_path(pid: Pid) -> Result<Option<PathBuf>, Error> {
    autoreleasepool(|_| {
        let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid.raw())
        else {
            debug!("the application of a window can't be looked up");
            return Err(Error::NoAnswer);
        };
        match app.bundleURL().and_then(|url| url.path()) {
            Some(path) => Ok(Some(PathBuf::from(path.to_string()))),
            None if app.bundleIdentifier().is_some() => {
                debug!("an application with a bundle id doesn't tell where its bundle is");
                Err(Error::NoAnswer)
            }
            None => Ok(None),
        }
    })
}

/// Safari: loads private-window titles in every language from Safari's framework.
fn safari_private_titles() -> Option<Translations> {
    let resources = PathBuf::from(quirks::SAFARI_FRAMEWORK).joined("Resources");
    safari_private_titles_in(&resources)
}

/// Reads Safari's localized private-window titles from `resources`, checking both
/// `Localizable.loctable` and `*.lproj` bundles.
///
/// Returns `None` when `resources` cannot be listed or when zero non-English translations are
/// found.
fn safari_private_titles_in(resources: &Path) -> Option<Translations> {
    autoreleasepool(|pool| {
        let mut titles = quirks::safari_english_titles();
        let mut complete = true;
        let mut found_non_english = false;

        let mut path = resources.to_path_buf();
        path.push("Localizable.loctable");
        match std::fs::read(&path) {
            Ok(bytes) => match read_loctable(&bytes, &mut titles) {
                Ok(LoctableLocales::HasNonEnglish) => found_non_english = true,
                Ok(LoctableLocales::EnglishOnly) => {}
                Err(()) => {
                    debug!(path = %path.display(), "Safari's Localizable.loctable can't be parsed");
                    complete = false;
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                debug!(%error, path = %path.display(), "Safari's Localizable.loctable can't be read");
                complete = false;
            }
        }
        path.pop();

        let entries = std::fs::read_dir(&path).ok()?;
        let table = NSString::from_str("Localizable");
        let ns_keys = quirks::SAFARI_TITLE_KEYS.map(NSString::from_str);
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    debug!(%error, "a language entry of Safari can't be read");
                    complete = false;
                    continue;
                }
            };
            let file_name = entry.file_name();
            let Some(lang) = file_name.to_str().and_then(|name| name.strip_suffix(PACK_SUFFIX))
            else {
                continue;
            };
            let is_english = is_english_locale(lang);
            path.push(&file_name);
            let bundle =
                path.to_str().and_then(|dir| NSBundle::bundleWithPath(&NSString::from_str(dir)));
            let Some(bundle) = bundle else {
                debug!(language = %path.display(), "a language of Safari can't be opened");
                path.pop();
                complete = false;
                continue;
            };
            for (raw_key, ns_key) in quirks::SAFARI_TITLE_KEYS.iter().zip(&ns_keys) {
                let text = bundle.localizedStringForKey_value_table(ns_key, None, Some(&table));
                // SAFETY: `pool` is the innermost autorelease pool, and the slice does not escape.
                let text_str = unsafe { text.to_str(pool) };
                if text_str != *raw_key {
                    if !is_english {
                        found_non_english = true;
                    }
                    titles.extend([text_str], quirks::COCOA_PLACEHOLDERS);
                }
            }
            path.pop();
        }

        if !found_non_english {
            debug!("Safari's framework yielded zero non-English private-window translations");
            return None;
        }
        Some(if complete {
            Translations::Complete(titles)
        } else {
            Translations::Partial(titles)
        })
    })
}

/// Whether a parsed `.loctable` property list yielded any non-English translations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoctableLocales {
    HasNonEnglish,
    EnglishOnly,
}

/// Parses a macOS `.loctable` property list and extracts Safari's localized private-window
/// titles for every language table inside it.
fn read_loctable(bytes: &[u8], titles: &mut PrivateTitles) -> Result<LoctableLocales, ()> {
    let data = CFData::from_buffer(bytes);
    let Ok((plist_ref, _format)) = create_with_data(data, kCFPropertyListImmutable) else {
        return Err(());
    };
    // SAFETY: `create_with_data` returned a newly created property list that the caller owns.
    let plist = unsafe { CFPropertyList::wrap_under_create_rule(plist_ref) };
    let Some(root) = plist.downcast::<CFDictionary>() else {
        return Err(());
    };
    let mut locales = LoctableLocales::EnglishOnly;
    let cf_keys = quirks::SAFARI_TITLE_KEYS.map(CFString::from_static_string);
    let (lang_keys, lang_values) = root.get_keys_and_values();
    for (&lang_key_ptr, &lang_val_ptr) in lang_keys.iter().zip(lang_values.iter()) {
        // SAFETY: the dictionary holds live CoreFoundation objects.
        let lang_val = unsafe { CFType::wrap_under_get_rule(lang_val_ptr) };
        let Some(table) = lang_val.downcast::<CFDictionary>() else {
            continue;
        };
        // SAFETY: the dictionary holds live CoreFoundation objects.
        let lang_key = unsafe { CFType::wrap_under_get_rule(lang_key_ptr) }.downcast::<CFString>();
        let is_english = lang_key.as_ref().is_some_and(|lang| is_english_locale(&str_of(lang)));
        for (raw_key, cf_key) in quirks::SAFARI_TITLE_KEYS.iter().zip(&cf_keys) {
            let Some(entry_ptr) = table.find(cf_key.as_CFTypeRef().cast()) else {
                continue;
            };
            // SAFETY: the dictionary holds live CoreFoundation objects.
            let entry = unsafe { CFType::wrap_under_get_rule(*entry_ptr) };
            let Some(text) = entry.downcast::<CFString>() else {
                continue;
            };
            let text = str_of(&text);
            if &*text != *raw_key {
                if !is_english {
                    locales = LoctableLocales::HasNonEnglish;
                }
                titles.extend([&*text], quirks::COCOA_PLACEHOLDERS);
            }
        }
    }
    Ok(locales)
}

fn is_english_locale(lang: &str) -> bool {
    lang == ENGLISH || lang == "Base" || lang.starts_with("en_") || lang.starts_with("en-")
}

/// What the frameworks of a bundle hold of a browser's translations.
#[derive(Debug, PartialEq, Eq)]
enum Packs {
    /// The bundle doesn't have a framework with an English pack, so the application isn't a
    /// browser that is built on Chromium.
    Absent,
    /// The titles of private windows that the packs translate. The titles are empty for an
    /// application that doesn't have private windows, such as an Electron application.
    Read(Translations),
    /// The frameworks, the list of languages, or the English pack can't be read.
    Unreadable,
}

/// Inspects every framework in `bundle/Contents/Frameworks` for Chromium translation packs.
fn titles_in_packs(mut bundle: PathBuf) -> Packs {
    bundle.push(FRAMEWORKS);
    let frameworks = match std::fs::read_dir(&bundle) {
        Ok(frameworks) => frameworks,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Packs::Absent,
        Err(error) => {
            debug!(%error, "the frameworks of a bundle can't be listed");
            return Packs::Unreadable;
        }
    };
    let mut saw_empty = false;
    let mut unreadable = false;

    for entry in frameworks {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                debug!(%error, "a framework entry of a bundle can't be read");
                unreadable = true;
                continue;
            }
        };
        let mut path = entry.path();
        path.push("Resources");
        path.push(ENGLISH_PACK_DIR);
        path.push(PACK_FILE);
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(error) => {
                debug!(%error, path = %path.display(), "an English pack can't be inspected");
                unreadable = true;
                continue;
            }
        }
        path.pop();
        path.pop();
        let languages = match std::fs::read_dir(&path) {
            Ok(languages) => languages,
            Err(error) => {
                debug!(%error, "the languages of a browser's framework can't be listed");
                unreadable = true;
                continue;
            }
        };
        path.push(ENGLISH_PACK_DIR);
        path.push(PACK_FILE);
        let mut dir_error = false;
        let packs = languages.filter_map(|lang_entry| match lang_entry {
            Ok(lang_entry) => {
                let name = lang_entry.file_name();
                let language = name.to_str()?.strip_suffix(PACK_SUFFIX)?;
                (language != ENGLISH).then(|| lang_entry.path().joined(PACK_FILE))
            }
            Err(error) => {
                debug!(%error, "a language entry of a browser's framework can't be read");
                dir_error = true;
                None
            }
        });
        match chromium_titles(&path, packs) {
            Some(Translations::Complete(titles)) if !titles.is_empty() => {
                let translations = if dir_error || unreadable {
                    Translations::Partial(titles)
                } else {
                    Translations::Complete(titles)
                };
                return Packs::Read(translations);
            }
            Some(Translations::Partial(titles)) if !titles.is_empty() => {
                return Packs::Read(Translations::Partial(titles));
            }
            Some(Translations::Complete(_) | Translations::Partial(_)) => {
                saw_empty = true;
            }
            None => {
                unreadable = true;
            }
        }
    }

    if unreadable {
        Packs::Unreadable
    } else if saw_empty {
        Packs::Read(Translations::Complete(PrivateTitles::default()))
    } else {
        Packs::Absent
    }
}

#[cfg(test)]
mod tests {
    use core_foundation::propertylist::{create_data, kCFPropertyListBinaryFormat_v1_0};
    use rstest::rstest;
    use tempfile::TempDir;

    use super::*;
    use crate::private_windows::pak_tests::{Built, Resource, build, dir};

    /// The outcome of the private-window check of one window.
    #[derive(Debug, Clone, Copy)]
    enum Check {
        Private,
        NotPrivate,
        Failed,
    }

    /// A window whose check fails, such as a Firefox window without its toolbar yet, leaves the
    /// answer to a private window elsewhere, and fails the answer without one.
    #[rstest]
    #[case::none(&[], Some(false))]
    #[case::not_private(&[Check::NotPrivate, Check::NotPrivate], Some(false))]
    #[case::private_after_failure(&[Check::Failed, Check::Private], Some(true))]
    #[case::private_before_failure(&[Check::Private, Check::Failed], Some(true))]
    #[case::failure_without_private(&[Check::NotPrivate, Check::Failed], None)]
    fn any_private_fails_closed_only_without_a_private_window(
        #[case] checks: &[Check],
        #[case] expected: Option<bool>,
    ) {
        let checks = checks.iter().map(|check| match check {
            Check::Private => Ok(true),
            Check::NotPrivate => Ok(false),
            Check::Failed => Err(Error::NoAnswer),
        });

        assert_eq!(any_private(checks).ok(), expected);
    }

    /// Writes `pack` as the pack of `language` in the framework `framework` of the bundle in
    /// `dir`.
    fn add_pack(dir: &TempDir, framework: &str, language: &str, pack: &[u8]) {
        let mut path = dir.path().join(FRAMEWORKS);
        path.push(framework);
        path.push("Resources");
        path.push(format!("{language}{PACK_SUFFIX}"));
        std::fs::create_dir_all(&path).unwrap();
        path.push(PACK_FILE);
        std::fs::write(path, pack).unwrap();
    }

    fn pack(text: &str) -> Vec<u8> {
        build(Built::Version5, &[Resource { id: 9, text }], &[])
    }

    #[rstest]
    fn the_packs_of_a_framework_give_every_language(dir: TempDir) {
        add_pack(&dir, "Helpers.framework", "de", &pack("x"));
        add_pack(&dir, "Chromium Framework.framework", ENGLISH, &pack("$1 (Incognito)"));
        add_pack(&dir, "Chromium Framework.framework", "de", &pack("$1 (Inkognito)"));
        let Packs::Read(Translations::Complete(titles)) = titles_in_packs(dir.path().to_owned())
        else {
            panic!("the packs read");
        };
        assert!(titles.matches("Seite - Chromium (Inkognito)"));
        assert!(titles.matches("Page - Chromium (Incognito)"));
    }

    /// A bundle with an unrelated framework that also carries an English pack does not hide the
    /// Chromium framework that follows it.
    #[rstest]
    fn multi_framework_bundle_checks_all_frameworks(dir: TempDir) {
        add_pack(&dir, "AAA Helper.framework", ENGLISH, &pack("Copy"));
        add_pack(&dir, "ZZZ Chromium Framework.framework", ENGLISH, &pack("$1 (Incognito)"));
        add_pack(&dir, "ZZZ Chromium Framework.framework", "de", &pack("$1 (Inkognito)"));
        let Packs::Read(Translations::Complete(titles)) = titles_in_packs(dir.path().to_owned())
        else {
            panic!("the Chromium framework packs should be read");
        };
        assert!(titles.matches("Seite - Chromium (Inkognito)"));
    }

    #[rstest]
    fn a_bundle_without_frameworks_has_no_packs(dir: TempDir) {
        assert_eq!(titles_in_packs(dir.path().to_owned()), Packs::Absent);
        std::fs::create_dir_all(dir.path().join(FRAMEWORKS)).unwrap();
        assert_eq!(titles_in_packs(dir.path().to_owned()), Packs::Absent);
    }

    #[rstest]
    fn an_unreadable_english_pack_makes_the_packs_unreadable(dir: TempDir) {
        add_pack(&dir, "Chromium Framework.framework", ENGLISH, b"not a pack");
        assert_eq!(titles_in_packs(dir.path().to_owned()), Packs::Unreadable);
    }

    #[rstest]
    fn an_electron_application_has_empty_titles(dir: TempDir) {
        add_pack(&dir, "Electron Framework.framework", ENGLISH, &pack("Copy"));
        assert_eq!(
            titles_in_packs(dir.path().to_owned()),
            Packs::Read(Translations::Complete(PrivateTitles::default()))
        );
    }

    #[rstest]
    fn a_bundle_without_gecko_is_not_gecko(dir: TempDir) {
        assert!(!quirks::holds_gecko(dir.path()));
        let library = dir.path().join("Contents/MacOS");
        std::fs::create_dir_all(&library).unwrap();
        std::fs::write(library.join("XUL"), b"").unwrap();
        assert!(quirks::holds_gecko(dir.path()));
    }

    /// Safari's translations come from the framework that every macOS install ships.
    #[rstest]
    #[case::english("Notes, Private Browsing")]
    #[case::german("Notizen, „Privates Surfen“")]
    #[case::without_a_page("Private Browsing")]
    fn safari_titles_cover_every_language(#[case] title: &str) {
        let Some(Translations::Complete(titles)) = safari_private_titles() else {
            panic!("every language of the framework reads");
        };
        assert!(titles.matches(title));
    }

    /// Safari's `Localizable.loctable` binary plist provides non-English translations even when
    /// no `.lproj` directories are present, and zero non-English translations return `None`.
    #[rstest]
    fn safari_loctable_is_read_and_empty_resources_returns_none(dir: TempDir) {
        assert_eq!(safari_private_titles_in(dir.path()), None);

        let german = CFDictionary::from_CFType_pairs(&[
            (
                CFString::from_static_string("%@, Private Browsing").as_CFType(),
                CFString::new("%@, „Privates Surfen“").as_CFType(),
            ),
            (
                CFString::from_static_string("Private Browsing (window title)").as_CFType(),
                CFString::new("Privates Surfen").as_CFType(),
            ),
        ]);
        let root = CFDictionary::from_CFType_pairs(&[
            (CFString::from_static_string("de").as_CFType(), german.as_CFType()),
            (
                CFString::from_static_string("LocProvenance").as_CFType(),
                CFString::from_static_string("test").as_CFType(),
            ),
        ]);
        let plist_data = create_data(root.as_CFTypeRef(), kCFPropertyListBinaryFormat_v1_0)
            .expect("encode loctable");
        std::fs::write(dir.path().join("Localizable.loctable"), plist_data.bytes()).unwrap();

        let Some(Translations::Complete(titles)) = safari_private_titles_in(dir.path()) else {
            panic!("loctable should load complete translations");
        };
        assert!(titles.matches("Notizen, „Privates Surfen“"));
        assert!(titles.matches("Privates Surfen"));
    }

    /// A corrupted `Localizable.loctable` marks translations as `Partial` when a `.lproj` bundle
    /// still supplies non-English titles, and returns `None` when no non-English titles exist.
    #[rstest]
    fn corrupted_loctable_yields_partial_when_lproj_succeeds(dir: TempDir) {
        let corrupted = b"not a valid plist";
        assert_eq!(read_loctable(corrupted, &mut quirks::safari_english_titles()), Err(()));
        std::fs::write(dir.path().join("Localizable.loctable"), corrupted).unwrap();
        assert_eq!(safari_private_titles_in(dir.path()), None);

        let german = CFDictionary::from_CFType_pairs(&[
            (
                CFString::from_static_string("%@, Private Browsing").as_CFType(),
                CFString::new("%@, „Privates Surfen“").as_CFType(),
            ),
            (
                CFString::from_static_string("Private Browsing (window title)").as_CFType(),
                CFString::new("Privates Surfen").as_CFType(),
            ),
        ]);
        let strings_data = create_data(german.as_CFTypeRef(), kCFPropertyListBinaryFormat_v1_0)
            .expect("encode strings plist");
        let lproj = dir.path().join("de.lproj");
        std::fs::create_dir(&lproj).unwrap();
        std::fs::write(lproj.join("Localizable.strings"), strings_data.bytes()).unwrap();

        let Some(Translations::Partial(titles)) = safari_private_titles_in(dir.path()) else {
            panic!("corrupted loctable with valid lproj should yield partial translations");
        };
        assert!(titles.matches("Notizen, „Privates Surfen“"));
        assert!(titles.matches("Privates Surfen"));
    }

    /// A `Localizable.loctable` holding only English tables yields `None` so callers retry rather
    /// than treating English-only tables as complete localized coverage.
    #[rstest]
    fn english_only_loctable_returns_none(dir: TempDir) {
        let english = CFDictionary::from_CFType_pairs(&[(
            CFString::from_static_string("Private Browsing (window title)").as_CFType(),
            CFString::from_static_string("Private Browsing").as_CFType(),
        )]);
        let root = CFDictionary::from_CFType_pairs(&[
            (CFString::from_static_string("en").as_CFType(), english.as_CFType()),
            (CFString::from_static_string("en_GB").as_CFType(), english.as_CFType()),
            (CFString::from_static_string("en-AU").as_CFType(), english.as_CFType()),
            (CFString::from_static_string("Base").as_CFType(), english.as_CFType()),
        ]);
        let plist_data = create_data(root.as_CFTypeRef(), kCFPropertyListBinaryFormat_v1_0)
            .expect("encode english-only loctable");

        assert_eq!(
            read_loctable(plist_data.bytes(), &mut quirks::safari_english_titles()),
            Ok(LoctableLocales::EnglishOnly)
        );
        std::fs::write(dir.path().join("Localizable.loctable"), plist_data.bytes()).unwrap();
        assert_eq!(safari_private_titles_in(dir.path()), None);
    }

    /// `PrivateWindowChecker::marks` caches by `(pid, bundle_id)`, handles PID reuse across
    /// distinct or missing bundle ids, and retries partial translations after
    /// `RETRY_TRANSLATIONS`.
    #[rstest]
    fn marks_caches_by_bundle_id_handles_pid_reuse_and_retries_partial() {
        let checker = PrivateWindowChecker::default();
        let pid = Pid::new(10);
        let start = Instant::now();
        let safari = BundleId::new("com.apple.Safari");
        let firefox = BundleId::new("org.mozilla.firefox");

        // Round 1: Safari lookup populates the cache.
        let marks = checker
            .marks_with(pid, Some(safari.clone()), start, |_, bid, now| {
                Ok(FoundMarks::titled(
                    bid,
                    Some(Translations::Complete(quirks::safari_english_titles())),
                    quirks::safari_english_titles,
                    now,
                ))
            })
            .expect("safari lookup")
            .expect("safari marks");
        assert_eq!(marks.marking, PrivateMarking::Title);

        // Round 2: Same PID and bundle id hits the cache without running `lookup`.
        let cached = checker
            .marks_with(pid, Some(safari), start + Duration::from_secs(1), |_, _, _| {
                panic!("same pid and bundle id should hit cache")
            })
            .expect("cached lookup")
            .expect("cached marks");
        assert_eq!(cached.marking, PrivateMarking::Title);

        // Round 3: PID reuse with a different bundle id misses and replaces the cached entry.
        let reused = checker
            .marks_with(pid, Some(firefox.clone()), start + Duration::from_secs(2), |_, bid, _| {
                Ok(FoundMarks::gecko(bid))
            })
            .expect("firefox lookup")
            .expect("firefox marks");
        assert_eq!(reused.marking, PrivateMarking::Gecko);

        // Round 4: A process without a bundle id bypasses the cache without overwriting it.
        let bundleless = checker
            .marks_with(pid, None, start + Duration::from_secs(3), |_, bid, _| {
                assert!(bid.is_none());
                Ok(FoundMarks::unmarked(None))
            })
            .expect("bundleless lookup");
        assert!(bundleless.is_none());
        let still_firefox = checker
            .marks_with(pid, Some(firefox), start + Duration::from_secs(4), |_, _, _| {
                panic!("bundleless lookup must not evict cached entry")
            })
            .expect("still cached")
            .expect("firefox marks");
        assert_eq!(still_firefox.marking, PrivateMarking::Gecko);

        // Round 5: Partial translations stay cached until `RETRY_TRANSLATIONS`, then retry.
        let chrome_pid = Pid::new(20);
        let chrome = BundleId::new("com.google.Chrome");
        let _ = checker
            .marks_with(chrome_pid, Some(chrome.clone()), start, |_, bid, now| {
                Ok(FoundMarks::titled(
                    bid,
                    Some(Translations::Partial(PrivateTitles::chromium_in_english())),
                    PrivateTitles::chromium_in_english,
                    now,
                ))
            })
            .expect("partial lookup");
        let _ = checker
            .marks_with(
                chrome_pid,
                Some(chrome.clone()),
                start + RETRY_TRANSLATIONS / 2,
                |_, _, _| panic!("partial entry should remain cached before retry deadline"),
            )
            .expect("cached partial");
        let mut retried = false;
        let _ = checker
            .marks_with(
                chrome_pid,
                Some(chrome.clone()),
                start + RETRY_TRANSLATIONS,
                |_, bid, now| {
                    retried = true;
                    Ok(FoundMarks::titled(
                        bid,
                        Some(Translations::Complete(PrivateTitles::chromium_in_english())),
                        PrivateTitles::chromium_in_english,
                        now,
                    ))
                },
            )
            .expect("retried lookup");
        assert!(retried);
        let _ = checker
            .marks_with(chrome_pid, Some(chrome), start + RETRY_TRANSLATIONS * 2, |_, _, _| {
                panic!("completed entry should remain cached indefinitely")
            })
            .expect("cached complete");
    }
}
