//! Finds the window and the document that an element belongs to.
//!
//! A content event names only the element that changed. Capture needs the element's window so
//! that capture can tell which window of the application changed. The document matters because
//! browsers keep hidden documents in the tree of a window. Firefox keeps every loaded background
//! tab there, and capture reads the changes of a background tab like those of a background
//! window. Firefox also keeps a preloaded New Tab page in every window. The rotating stories of
//! that page sent 96% of Firefox's content events in a test session, and those events don't
//! describe any page.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::time::Duration;

use atuin_common::collections::{ForgetfulMap, PausePolicy, Pauses};
use futures::future;
use tokio::time::Instant;
use zbus::OwnedObjectPath;

use super::ancestors::Climb;
use super::bus::{App, Bus, Object};
use super::quirks;
use super::roles::AtspiRole;
use crate::backend::{Error, Role, Visibility};
use crate::urls::is_visitable;

/// The number of elements that the placement cache holds before it starts over.
///
/// Elements that disappear are never reported as gone, so the cache forgets all of them now and
/// then. An application can also reuse the path of an element that it removed.
const MAX_PLACEMENTS: usize = 50_000;

/// The number of document visibility or kind entries that each cache holds before starting over.
const MAX_DOCUMENT_CHECKS: NonZeroUsize = NonZeroUsize::new(4_096).unwrap();

/// How long the result of a check on a document stays trusted, when the document's application
/// doesn't show or hide anything in the meantime.
const CHECK_LIFETIME: Duration = Duration::from_millis(500);

/// How long the placement of an element is trusted.
///
/// An element can move to another window without an event that the cache notices. For
/// example, a tab that the user drags into an existing window keeps its elements.
const PLACEMENT_LIFETIME: Duration = Duration::from_secs(10);

/// How long placing one element may take. Every event waits while it is placed, and an
/// application that just started can take a fifth of a second to answer while it draws its
/// first window.
const BUDGET: Duration = Duration::from_millis(50);

/// How long the elements of an application stay unplaced, without calls, after the application
/// answered too slowly or not at all.
const PAUSES: PausePolicy = PausePolicy {
    slow: Duration::from_secs(1),
    silent: Duration::from_secs(5),
    max_slow: 1,
};

/// What to do with an element inside a hidden document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HiddenDocuments {
    /// Report [`Located::HiddenPage`] or [`Located::Hidden`].
    Report,
    /// Report the window without checking the state of the document.
    Ignore,
}

/// Where an element is.
pub enum Located {
    Window(Object),
    /// The element is inside a hidden page that a person can visit, such as a background tab.
    /// The object is the outermost document of the page.
    HiddenPage(Object),
    /// The element is inside another hidden document, such as a preloaded New Tab page.
    Hidden,
    /// A call failed, the application did not answer recently, the parent chain exceeded
    /// [`MAX_DEPTH`](super::ancestors::MAX_DEPTH) or formed a cycle, or the element is the root
    /// of an application.
    Unknown,
}

#[derive(Clone)]
struct Placement {
    window: Object,
    /// The nearest document at or above the element.
    document: Option<Object>,
    /// The outermost document at or above the element, which holds the nearest one.
    page: Option<Object>,
    /// When a walk found the window. An element below a cached element takes the time of the
    /// cached element.
    at: Instant,
}

/// One step upward from an element: its read role and its parent object.
struct ParentStep {
    role: Role,
    parent: Object,
}

/// Source of parent links for [`Locations::walk_placement`], which tests replace.
///
/// An async closure would be a simpler seam, but the future of [`Locations::locate`] must be
/// `Send`, and rustc can't prove that for a higher-ranked async closure.
trait ParentLookup {
    fn step(&mut self, element: &Object) -> impl Future<Output = Result<ParentStep, Error>> + Send;
}

impl ParentLookup for &Bus {
    async fn step(&mut self, element: &Object) -> Result<ParentStep, Error> {
        let (role, parent) = future::join(self.role(element), self.parent(element)).await;
        Ok(ParentStep {
            role: AtspiRole::role(role?),
            parent: parent?,
        })
    }
}

/// What a check found out about a document, and when.
struct Checked<T> {
    value: T,
    at: Instant,
}

impl<T: Copy> Checked<T> {
    fn current(&self, now: Instant) -> Option<T> {
        (now < self.at + CHECK_LIFETIME).then_some(self.value)
    }
}

/// Whether a document is a page that a person can visit, as opposed to one that the browser
/// draws itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Page,
    BrowserPage,
}

/// Whether inserting into [`Placements`] cleared previous entries to stay within capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InsertOutcome {
    Kept,
    Cleared,
}

/// The placement of every element that a walk passed, grouped by application.
#[derive(Default)]
struct Placements {
    by_app: HashMap<App, HashMap<OwnedObjectPath, Placement>>,
    /// How many elements the cache holds across all applications.
    len: usize,
}

impl Placements {
    /// The placement of `element`, unless it is older than [`PLACEMENT_LIFETIME`].
    fn get(&self, element: &Object, now: Instant) -> Option<&Placement> {
        let placement = self.by_app.get(element.app())?.get(element.owned_path())?;
        (now < placement.at + PLACEMENT_LIFETIME).then_some(placement)
    }

    fn insert(&mut self, element: Object, placement: Placement) -> InsertOutcome {
        let outcome = if self.len >= MAX_PLACEMENTS {
            self.by_app.clear();
            self.len = 0;
            InsertOutcome::Cleared
        } else {
            InsertOutcome::Kept
        };
        let app_map = if let Some(app_map) = self.by_app.get_mut(element.app()) {
            app_map
        } else {
            self.by_app.entry(element.app().clone()).or_default()
        };
        if app_map.insert(element.into_path(), placement).is_none() {
            self.len += 1;
        }
        outcome
    }

    fn forget_app(&mut self, app: &str) {
        if let Some(placements) = self.by_app.remove(app) {
            self.len -= placements.len();
        }
    }

    fn clear(&mut self) {
        self.by_app.clear();
        self.len = 0;
    }

    /// Whether the cache holds `element` as a window.
    fn is_window(&self, element: &Object, now: Instant) -> bool {
        self.get(element, now).is_some_and(|placement| placement.window == *element)
    }
}

pub struct Locations {
    placements: Placements,
    visibilities: ForgetfulMap<Object, Checked<Visibility>>,
    kinds: ForgetfulMap<Object, Checked<Kind>>,
    pauses: Pauses<App>,
}

impl Default for Locations {
    fn default() -> Self {
        Self {
            placements: Placements::default(),
            visibilities: ForgetfulMap::new(MAX_DOCUMENT_CHECKS),
            kinds: ForgetfulMap::new(MAX_DOCUMENT_CHECKS),
            pauses: Pauses::new(PAUSES),
        }
    }
}

impl Locations {
    /// Finds the top-level window of `element`, and checks its document when `hidden` asks.
    pub async fn locate(
        &mut self,
        bus: &Bus,
        element: &Object,
        hidden: HiddenDocuments,
    ) -> Located {
        let now = Instant::now();
        if element.is_root() || self.pauses.is_paused(element.app().as_str(), now) {
            return Located::Unknown;
        }
        let located =
            tokio::time::timeout(BUDGET, self.try_locate(bus, element, hidden, now)).await;
        let now = Instant::now();
        match located {
            Ok(Ok(located)) => {
                self.pauses.answered(element.app().as_str());
                return located;
            }
            Ok(Err(Error::NoAnswer)) => self.pauses.not_answered(element.app(), now),
            Ok(Err(_)) => {}
            Err(_) => {
                tracing::debug!(app = ?element.app(), "placing an element took too long");
                self.pauses.answered_slowly(element.app(), now);
            }
        }
        Located::Unknown
    }

    /// Forgets what checks found out about documents, after something was shown or hidden.
    ///
    /// Switching a tab shows one document and hides another.
    pub fn forget_visibilities(&mut self) {
        self.visibilities.clear();
        self.kinds.clear();
    }

    /// Clears cached placements, document visibilities, and document kinds.
    pub fn clear_caches(&mut self) {
        self.placements.clear();
        self.visibilities.clear();
        self.kinds.clear();
    }

    /// Forgets the placements of the elements of `app`, whose elements may have moved to
    /// another window.
    pub fn forget_app(&mut self, app: &str) {
        self.placements.forget_app(app);
    }

    /// Forgets the placements of the elements of the application of `element` when `element`
    /// is a window.
    pub fn forget_app_at_window(&mut self, element: &Object) {
        if self.placements.is_window(element, Instant::now()) {
            self.placements.forget_app(element.app().as_str());
        }
    }

    async fn try_locate(
        &mut self,
        bus: &Bus,
        element: &Object,
        hidden: HiddenDocuments,
        now: Instant,
    ) -> Result<Located, Error> {
        let placement = match self.placements.get(element, now) {
            Some(placement) => placement.clone(),
            None => {
                let mut lookup = bus;
                self.walk_placement(element, now, &mut lookup).await?
            }
        };
        let (Some(document), Some(page)) = (placement.document, placement.page) else {
            return Ok(Located::Window(placement.window));
        };
        let window = placement.window;
        if hidden == HiddenDocuments::Ignore {
            return Ok(Located::Window(window));
        }
        let visibility = match self.visibilities.get(&document).and_then(|c| c.current(now)) {
            Some(visibility) => visibility,
            None => self.fetch_visibility(bus, document, now).await?,
        };
        if visibility == Visibility::Showing {
            return Ok(Located::Window(window));
        }
        let kind = match self.kinds.get(&page).and_then(|c| c.current(now)) {
            Some(kind) => kind,
            None => self.fetch_kind(bus, page.clone(), now).await,
        };
        Ok(match kind {
            Kind::Page => Located::HiddenPage(page),
            Kind::BrowserPage => Located::Hidden,
        })
    }

    async fn fetch_visibility(
        &mut self,
        bus: &Bus,
        document: Object,
        now: Instant,
    ) -> Result<Visibility, Error> {
        let visibility = if bus.state(&document).await?.is_showing() {
            Visibility::Showing
        } else {
            Visibility::Hidden
        };
        self.visibilities.insert(document, Checked {
            value: visibility,
            at: now,
        });
        Ok(visibility)
    }

    async fn fetch_kind(&mut self, bus: &Bus, document: Object, now: Instant) -> Kind {
        let kind = if bus
            .document_url(&document, quirks::DOCUMENT_URL_ATTRIBUTES)
            .await
            .is_some_and(|url| is_visitable(&url))
        {
            Kind::Page
        } else {
            Kind::BrowserPage
        };
        self.kinds.insert(document, Checked {
            value: kind,
            at: now,
        });
        kind
    }

    /// Walks from `element` up to the first cached element or to the top-level window with
    /// `lookup`, caches the placement of every element that the walk passed, and returns the
    /// placement of `element`.
    ///
    /// Fails like a [`Climb`], so that an inner element is never cached as a window.
    async fn walk_placement(
        &mut self,
        element: &Object,
        now: Instant,
        lookup: &mut impl ParentLookup,
    ) -> Result<Placement, Error> {
        let mut climb = Climb::new(element.clone());
        let mut roles = Vec::new();
        let mut placement = loop {
            if let Some(cached) = self.placements.get(climb.current(), now) {
                break cached.clone();
            }
            let ParentStep { role, parent } = lookup.step(climb.current()).await?;
            roles.push(role);
            if parent.is_above_windows() {
                break Placement {
                    window: climb.current().clone(),
                    document: None,
                    page: None,
                    at: now,
                };
            }
            climb.up(parent)?;
        };
        // Each element takes the window and the documents from the elements above it. A cached
        // element ends the path without a role, so the zip leaves it out.
        for (passed, role) in climb.into_path().into_iter().zip(roles).rev() {
            if role == Role::Document {
                placement.document = Some(passed.clone());
                placement.page.get_or_insert_with(|| passed.clone());
            }
            if self.placements.insert(passed, placement.clone()) == InsertOutcome::Cleared {
                self.forget_visibilities();
            }
        }
        Ok(placement)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use zbus::ObjectPath;

    use super::super::bus::ROOT_PATH;
    use super::*;

    fn object(app: &str, path: &'static str) -> Object {
        Object::new(App::new(app), ObjectPath::from_static_str_unchecked(path))
    }

    fn dyn_object(app: &str, path: &str) -> Object {
        Object::new(App::new(app), ObjectPath::try_from(path).expect("valid path"))
    }

    fn placed_in(window: &Object) -> Placement {
        Placement {
            window: window.clone(),
            document: None,
            page: None,
            at: Instant::now(),
        }
    }

    #[rstest]
    fn forgetting_an_application_keeps_the_others() {
        let mut placements = Placements::default();
        let window = object(":1.1", "/w");
        let other = object(":1.2", "/w");
        placements.insert(object(":1.1", "/e"), placed_in(&window));
        placements.insert(object(":1.2", "/e"), placed_in(&other));
        placements.forget_app(":1.1");
        let now = Instant::now();
        assert!(placements.get(&object(":1.1", "/e"), now).is_none());
        assert!(placements.get(&object(":1.2", "/e"), now).is_some());
        assert_eq!(placements.len, 1);
    }

    #[rstest]
    #[case::the_window("/w", true)]
    #[case::an_element_inside("/e", false)]
    #[case::an_unknown_element("/x", false)]
    fn only_a_cached_window_is_a_window(#[case] path: &'static str, #[case] expected: bool) {
        let mut placements = Placements::default();
        let window = object(":1.1", "/w");
        placements.insert(window.clone(), placed_in(&window));
        placements.insert(object(":1.1", "/e"), placed_in(&window));
        assert_eq!(placements.is_window(&object(":1.1", path), Instant::now()), expected);
    }

    /// A tab that the user drags into another window keeps its elements, so only the age of a
    /// placement tells that the window may have changed.
    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn a_placement_expires() {
        let mut placements = Placements::default();
        let window = object(":1.1", "/w");
        let element = object(":1.1", "/e");
        placements.insert(element.clone(), placed_in(&window));
        tokio::time::advance(PLACEMENT_LIFETIME - Duration::from_millis(1)).await;
        assert!(placements.get(&element, Instant::now()).is_some());
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(placements.get(&element, Instant::now()).is_none());
    }

    /// A parent lookup for [`Locations::walk_placement`] that answers at once.
    struct FnLookup<F>(F);

    impl<F> ParentLookup for FnLookup<F>
    where
        F: FnMut(&Object) -> Result<ParentStep, Error> + Send,
    {
        fn step(
            &mut self,
            element: &Object,
        ) -> impl Future<Output = Result<ParentStep, Error>> + Send {
            std::future::ready((self.0)(element))
        }
    }

    fn seed_caches(
        locations: &mut Locations,
        element: Object,
        window: Object,
        document: Object,
        now: Instant,
    ) {
        locations.placements.insert(element, Placement {
            window,
            document: Some(document.clone()),
            page: Some(document.clone()),
            at: now,
        });
        locations.visibilities.insert(document.clone(), Checked {
            value: Visibility::Showing,
            at: now,
        });
        locations.kinds.insert(document, Checked {
            value: Kind::Page,
            at: now,
        });
    }

    fn caches_are_empty(locations: &Locations) -> bool {
        locations.placements.len == 0
            && locations.placements.by_app.is_empty()
            && locations.visibilities.is_empty()
            && locations.kinds.is_empty()
    }

    #[rstest]
    #[tokio::test]
    async fn walk_exceeding_max_depth_fails_without_caching_inner_element_as_window() {
        let mut locations = Locations::default();
        let start = dyn_object(":1.1", "/n/0");
        let now = Instant::now();
        let mut lookup = FnLookup(|current: &Object| {
            let index: usize = current
                .path()
                .strip_prefix("/n/")
                .expect("test path")
                .parse()
                .expect("numeric suffix");
            let parent = dyn_object(":1.1", &format!("/n/{}", index + 1));
            Ok(ParentStep {
                role: Role::Container,
                parent,
            })
        });
        let result = locations.walk_placement(&start, now, &mut lookup).await;
        assert!(result.is_err());
        assert!(locations.placements.get(&start, now).is_none());
    }

    #[rstest]
    #[case::self_loop(&[("/a", "/a")])]
    #[case::two_node_cycle(&[("/a", "/b"), ("/b", "/a")])]
    #[case::three_node_cycle(&[("/a", "/b"), ("/b", "/c"), ("/c", "/b")])]
    #[tokio::test]
    async fn walk_detects_parent_cycles(#[case] edges: &[(&'static str, &'static str)]) {
        let mut locations = Locations::default();
        let start = object(":1.1", "/a");
        let now = Instant::now();
        let mut lookup = FnLookup(|current: &Object| {
            let next = edges
                .iter()
                .find(|&&(from, _)| from == current.path())
                .map(|&(_, to)| object(":1.1", to))
                .expect("edge defined");
            Ok(ParentStep {
                role: Role::Container,
                parent: next,
            })
        });
        let result = locations.walk_placement(&start, now, &mut lookup).await;
        assert!(result.is_err());
        assert!(locations.placements.get(&start, now).is_none());
    }

    #[rstest]
    #[tokio::test]
    async fn walk_caches_window_and_nested_documents() {
        let mut locations = Locations::default();
        let leaf = object(":1.1", "/leaf");
        let iframe = object(":1.1", "/iframe");
        let page = object(":1.1", "/page");
        let window = object(":1.1", "/win");
        let root = object(":1.1", ROOT_PATH);
        let now = Instant::now();

        let mut lookup = FnLookup(|current: &Object| {
            let step = match current.path() {
                "/leaf" => ParentStep {
                    role: Role::Paragraph,
                    parent: iframe.clone(),
                },
                "/iframe" => ParentStep {
                    role: Role::Document,
                    parent: page.clone(),
                },
                "/page" => ParentStep {
                    role: Role::Document,
                    parent: window.clone(),
                },
                "/win" => ParentStep {
                    role: Role::Window,
                    parent: root.clone(),
                },
                other => panic!("unexpected path {other}"),
            };
            Ok(step)
        });
        locations.walk_placement(&leaf, now, &mut lookup).await.expect("valid chain resolves");

        let placement = locations.placements.get(&leaf, now).expect("leaf is cached");
        assert_eq!(placement.window, window);
        assert_eq!(placement.document.as_ref(), Some(&iframe));
        assert_eq!(placement.page.as_ref(), Some(&page));
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn walk_reuses_cached_ancestors_and_rewalks_after_ttl_expiry() {
        let mut locations = Locations::default();
        let leaf1 = object(":1.1", "/leaf1");
        let leaf2 = object(":1.1", "/leaf2");
        let doc = object(":1.1", "/doc");
        let win1 = object(":1.1", "/win1");
        let win2 = object(":1.1", "/win2");
        let root = object(":1.1", ROOT_PATH);

        // Round 1: cold walk from `leaf1` caches `leaf1`, `doc`, and `win1`.
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let mut lookup_win1 = FnLookup(|current: &Object| {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let step = match current.path() {
                "/leaf1" | "/leaf2" => ParentStep {
                    role: Role::Paragraph,
                    parent: doc.clone(),
                },
                "/doc" => ParentStep {
                    role: Role::Document,
                    parent: win1.clone(),
                },
                "/win1" => ParentStep {
                    role: Role::Window,
                    parent: root.clone(),
                },
                other => panic!("unexpected path {other}"),
            };
            Ok(step)
        });
        locations
            .walk_placement(&leaf1, Instant::now(), &mut lookup_win1)
            .await
            .expect("round 1 succeeds");
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 3);

        // Round 2: before TTL expiry, re-walking `leaf1` makes zero lookups and walking sibling
        // `leaf2` stops at cached `doc`, inheriting `doc`'s original timestamp.
        tokio::time::advance(PLACEMENT_LIFETIME / 2).await;
        let mid = Instant::now();
        calls.store(0, std::sync::atomic::Ordering::Relaxed);
        locations
            .walk_placement(&leaf1, mid, &mut lookup_win1)
            .await
            .expect("cached leaf1 succeeds");
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);

        locations
            .walk_placement(&leaf2, mid, &mut lookup_win1)
            .await
            .expect("sibling reuses cached doc");
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        let p2 = locations.placements.get(&leaf2, mid).expect("leaf2 cached");
        assert_eq!(p2.window, win1);
        assert_eq!(p2.document.as_ref(), Some(&doc));

        // Round 3: once `PLACEMENT_LIFETIME` elapses from round 1, both `leaf1` and `leaf2`
        // expire and a new walk observes the tab moved into `win2`.
        tokio::time::advance(PLACEMENT_LIFETIME - PLACEMENT_LIFETIME / 2).await;
        let expired = Instant::now();
        assert!(locations.placements.get(&leaf1, expired).is_none());
        assert!(locations.placements.get(&leaf2, expired).is_none());

        let mut moved_calls = 0_usize;
        let mut lookup_win2 = FnLookup(|current: &Object| {
            moved_calls += 1;
            let step = match current.path() {
                "/leaf2" => ParentStep {
                    role: Role::Paragraph,
                    parent: doc.clone(),
                },
                "/doc" => ParentStep {
                    role: Role::Document,
                    parent: win2.clone(),
                },
                "/win2" => ParentStep {
                    role: Role::Window,
                    parent: root.clone(),
                },
                other => panic!("unexpected path {other}"),
            };
            Ok(step)
        });
        locations
            .walk_placement(&leaf2, expired, &mut lookup_win2)
            .await
            .expect("round 3 succeeds after expiry");
        assert_eq!(moved_calls, 3);
        let p2_moved = locations.placements.get(&leaf2, expired).expect("leaf2 refreshed");
        assert_eq!(p2_moved.window, win2);
        assert_eq!(p2_moved.document.as_ref(), Some(&doc));
    }

    #[rstest]
    fn clear_caches_empties_placements_visibilities_and_kinds() {
        let mut locations = Locations::default();
        let now = Instant::now();
        seed_caches(
            &mut locations,
            object(":1.1", "/el"),
            object(":1.1", "/win"),
            object(":1.1", "/doc"),
            now,
        );
        assert!(!caches_are_empty(&locations));
        locations.clear_caches();
        assert!(caches_are_empty(&locations));
        assert!(locations.placements.get(&object(":1.1", "/el"), now).is_none());
    }
}
