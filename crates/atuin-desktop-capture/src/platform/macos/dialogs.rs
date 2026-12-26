//! Which windows, and which groups inside a window, are dialogs.

use std::hash::Hash;
use std::sync::LazyLock;

use atuin_common::collections::ForgetfulMap;
use core_foundation::string::CFString;

use super::desktop::BundleIds;
use super::element::{AttributeNames, Element, Pid, is_text, str_of};
use super::quirks;
use crate::backend::{Error, WindowClass};

/// How many elements above the focus [`DialogProbe::enclosing_dialog`] looks for a dialog.
/// Firefox puts the focus of a page's alert six levels below the dialog.
const MAX_DIALOG_DEPTH: usize = 10;

/// The subroles of a group that is a dialog inside a window.
const DIALOG_GROUPS: [&str; 3] = ["AXDialog", "AXApplicationDialog", "AXApplicationAlertDialog"];

static WINDOW_CLASS_ATTRIBUTES: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(["AXRole", "AXSubrole"]));

static ENCLOSING_ATTRIBUTES: LazyLock<AttributeNames> =
    LazyLock::new(|| AttributeNames::new(["AXRole", "AXSubrole", "AXParent"]));

/// Tells which windows and groups are dialogs.
pub struct DialogProbe;

impl DialogProbe {
    /// Classifies `window`, a window of the application `pid`, as a dialog or regular window.
    ///
    /// Every window of a system agent that shows only prompts is a dialog, as are sheets,
    /// windows with dialog subroles, and Chrome's standalone page-alert windows.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NoAnswer`] when an AX call needed for classification fails so callers
    /// can retry.
    pub fn window_class(
        window: &Element,
        pid: Pid,
        bundles: &BundleIds,
    ) -> Result<WindowClass, Error> {
        if bundles.matches(pid, quirks::shows_only_prompts) {
            return Ok(WindowClass::Dialog);
        }
        let values =
            window.try_attributes(&WINDOW_CLASS_ATTRIBUTES).map_err(|_| Error::NoAnswer)?;
        let role = values.try_get(0).map_err(|_| Error::NoAnswer)?;
        if role.as_ref().is_some_and(|value| is_text(value, "AXSheet")) {
            return Ok(WindowClass::Dialog);
        }
        let subrole = values
            .try_get(1)
            .map_err(|_| Error::NoAnswer)?
            .and_then(|value| value.downcast::<CFString>());
        let subrole_str = subrole.as_ref().map(str_of);
        if subrole_str.as_deref().is_some_and(is_dialog_subrole) {
            return Ok(WindowClass::Dialog);
        }
        if quirks::page_alert_in(window, subrole_str.as_deref())
            .map_err(|_| Error::NoAnswer)?
            .is_some()
        {
            return Ok(WindowClass::Dialog);
        }
        Ok(WindowClass::Regular)
    }

    /// Returns the dialog group inside a window that holds `element`, or `element` itself when
    /// it is one, recording visited ancestors in `cache`.
    ///
    /// Safari and Firefox show a page's alert as a dialog group inside the window.
    pub fn enclosing_dialog(
        element: Element,
        cache: &mut ForgetfulMap<Element, Option<Element>>,
    ) -> Option<Element> {
        walk_enclosing_dialog(element, cache, |current| {
            let Ok(values) = current.try_attributes(&ENCLOSING_ATTRIBUTES) else {
                return InspectStep::Failed;
            };
            let Ok(role) = values.try_get(0) else {
                return InspectStep::Failed;
            };
            if role.as_ref().is_some_and(|value| is_text(value, "AXWindow")) {
                return InspectStep::Window;
            }
            let Ok(subrole) = values.try_get(1) else {
                return InspectStep::Failed;
            };
            if subrole
                .and_then(|value| value.downcast::<CFString>())
                .is_some_and(|subrole| is_dialog_group(&str_of(&subrole)))
            {
                return InspectStep::Dialog;
            }
            let Ok(parent) = values.try_get(2) else {
                return InspectStep::Failed;
            };
            InspectStep::Parent(parent.and_then(Element::from_value))
        })
    }
}

/// The outcome of inspecting one element while walking up toward an enclosing dialog.
enum InspectStep<K> {
    /// Reached a top-level window without encountering a dialog group.
    Window,
    /// Reached a dialog group.
    Dialog,
    /// Continue walking to the parent element, or stop if there is none.
    Parent(Option<K>),
    /// The AX lookup failed transiently, so the result must not be cached.
    Failed,
}

/// Walks ancestors of `start` up to [`MAX_DIALOG_DEPTH`] hops, memoizing conclusive results for
/// every visited ancestor in `cache`.
fn walk_enclosing_dialog<K: Eq + Hash + Clone>(
    start: K,
    cache: &mut ForgetfulMap<K, Option<K>>,
    mut inspect: impl FnMut(&K) -> InspectStep<K>,
) -> Option<K> {
    if let Some(cached) = cache.get(&start) {
        return cached.clone();
    }
    let mut visited = Vec::new();
    let mut current = start;
    for _ in 0..MAX_DIALOG_DEPTH {
        if !visited.is_empty()
            && let Some(cached) = cache.get(&current)
        {
            let found = cached.clone();
            for ancestor in visited {
                cache.insert(ancestor, found.clone());
            }
            return found;
        }
        match inspect(&current) {
            InspectStep::Window => {
                for ancestor in visited {
                    cache.insert(ancestor, None);
                }
                cache.insert(current, None);
                return None;
            }
            InspectStep::Dialog => {
                let found = Some(current.clone());
                for ancestor in visited {
                    cache.insert(ancestor, found.clone());
                }
                cache.insert(current, found.clone());
                return found;
            }
            InspectStep::Parent(Some(parent)) => {
                visited.push(current);
                current = parent;
            }
            InspectStep::Parent(None) => {
                visited.push(current);
                for ancestor in visited {
                    cache.insert(ancestor, None);
                }
                return None;
            }
            InspectStep::Failed => return None,
        }
    }
    // Only the starting node is guaranteed to lie outside any dialog within `MAX_DIALOG_DEPTH`
    // hops; deeper ancestors in `visited` sit closer to a potential dialog above the cutoff.
    if let Some(first) = visited.into_iter().next() {
        cache.insert(first, None);
    }
    None
}

/// Whether an element with `subrole` is a group that is a dialog inside a window. For example,
/// a page's alert in Safari and Firefox is such a group.
fn is_dialog_group(subrole: &str) -> bool {
    DIALOG_GROUPS.contains(&subrole)
}

/// Whether a window with `subrole` is a dialog.
fn is_dialog_subrole(subrole: &str) -> bool {
    subrole == "AXSystemDialog" || is_dialog_group(subrole)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::system_dialog("AXSystemDialog", true)]
    #[case::dialog_group("AXDialog", true)]
    #[case::page_alert("AXApplicationAlertDialog", true)]
    #[case::standard_window("AXStandardWindow", false)]
    #[case::floating_window("AXFloatingWindow", false)]
    fn dialog_subroles(#[case] subrole: &str, #[case] dialog: bool) {
        assert_eq!(is_dialog_subrole(subrole), dialog);
    }

    /// Walking up to a window caches every visited ancestor so sibling focus changes hit the
    /// cache on their first hop.
    #[rstest]
    fn enclosing_dialog_caches_visited_ancestors_to_window() {
        let mut cache = ForgetfulMap::new(NonZeroUsize::new(64).unwrap());
        let mut calls = 0_usize;
        // 3 -> 2 -> 1 (Window), sibling 4 -> 2.
        let found = walk_enclosing_dialog(3_u32, &mut cache, |&node| {
            calls += 1;
            match node {
                3 | 4 => InspectStep::Parent(Some(2)),
                2 => InspectStep::Parent(Some(1)),
                _ => InspectStep::Window,
            }
        });
        assert_eq!(found, None);
        assert_eq!(calls, 3);

        // Revisiting node 3 hits the cache with zero lookups.
        let again = walk_enclosing_dialog(3, &mut cache, |_| panic!("should hit cache"));
        assert_eq!(again, None);

        // Sibling node 4 inspects only itself before hitting cached parent 2.
        let mut sibling_calls = 0_usize;
        let sibling = walk_enclosing_dialog(4, &mut cache, |&node| {
            sibling_calls += 1;
            assert_eq!(node, 4);
            InspectStep::Parent(Some(2))
        });
        assert_eq!(sibling, None);
        assert_eq!(sibling_calls, 1);
    }

    /// A transient failure on the start node or an intermediate ancestor returns `None` without
    /// caching any visited node.
    #[rstest]
    fn enclosing_dialog_does_not_cache_transient_failures() {
        let mut cache = ForgetfulMap::new(NonZeroUsize::new(64).unwrap());
        let failed = walk_enclosing_dialog(10_u32, &mut cache, |_| InspectStep::Failed);
        assert_eq!(failed, None);
        assert_eq!(cache.get(&10), None);

        // Fail transiently one hop above the start node: neither node 10 nor node 15 is cached.
        let mid_failed = walk_enclosing_dialog(10, &mut cache, |&node| match node {
            10 => InspectStep::Parent(Some(15)),
            _ => InspectStep::Failed,
        });
        assert_eq!(mid_failed, None);
        assert_eq!(cache.get(&10), None);
        assert_eq!(cache.get(&15), None);

        let recovered = walk_enclosing_dialog(10, &mut cache, |&node| match node {
            10 => InspectStep::Parent(Some(15)),
            15 => InspectStep::Parent(Some(20)),
            _ => InspectStep::Dialog,
        });
        assert_eq!(recovered, Some(20));
    }

    /// Hitting `MAX_DIALOG_DEPTH` caches `None` only for the starting node so ancestors closer
    /// to a dialog above the cutoff can still discover it.
    #[rstest]
    fn enclosing_dialog_cutoff_does_not_poison_ancestors() {
        let mut cache = ForgetfulMap::new(NonZeroUsize::new(64).unwrap());
        // Chain: 12 -> 11 -> ... -> 1 -> 0 (Dialog).
        let inspect = |&node: &u32| {
            if node == 0 {
                InspectStep::Dialog
            } else {
                InspectStep::Parent(Some(node - 1))
            }
        };

        assert_eq!(walk_enclosing_dialog(12, &mut cache, inspect), None);
        assert_eq!(cache.get(&12), Some(&None));
        assert_eq!(cache.get(&3), None);
        assert_eq!(walk_enclosing_dialog(3, &mut cache, inspect), Some(0));
    }
}
