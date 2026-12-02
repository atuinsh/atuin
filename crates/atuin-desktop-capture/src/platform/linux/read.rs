//! Reads a window into a tree of [`Node`]s, element by element and level by level.
//!
//! A document inside the window is read from one listing of its elements when it can be, which
//! [`listing`] does.

mod arena;
mod budget;
mod element;
mod fetch;
mod flat;
mod listing;

use std::collections::HashSet;
use std::pin::pin;

use futures::future::{self, Either};
use futures::stream::{self, StreamExt as _};
use tokio::time::Instant;

use self::arena::{Arena, ChildOrder, WalkTotals, Walked};
use self::budget::ListingBudget;
use self::element::{RoleFailure, UnknownRoles, answered_role, classify_web_element, option_mark};
use self::fetch::{Indexed, optional};
use self::listing::{Listing, ListingOutcome};
use super::apps::{Profile, Profiles, ToolkitLookup, Waiter};
use super::bus::{App, Bus, IN_FLIGHT, Object, StateSet, Toolkit};
use super::normalize::normalize;
use super::private::{PrivateMarking, PrivateWindowChecker, Subject};
use super::quirks::{self, WebElement};
use super::roles::{AtspiRole, Within};
use super::unlisted::Unlisted;
use crate::backend::{
    Completeness, Error, Extent, Limits, Loading, Mark, Node, PrivateWindows, ReadStats, Reading,
    Role, Visibility, WindowKind,
};
use crate::encoding;
use crate::layout::Rect;
use crate::urls::is_visitable;

/// How deep the tree of a read may nest, with the window at depth 0.
///
/// [`normalize`] adds a row element below each table that has none, which deepens the tree,
/// so the read keeps half of the decoder's depth in reserve.
pub const MAX_TREE_DEPTH: usize = encoding::MAX_DEPTH / 2;

/// The document that a window points at.
struct Embedded {
    url: Option<String>,
}

/// Picks the URL that a window reports from the URLs of its documents.
///
/// A browser window can hold the page next to developer tools or a side panel, which have
/// URLs of the browser's own. Chromium points the window at whichever of them had the focus
/// last. Only a URL that a person can visit is returned: first the embedded document's, then
/// the first in the walk.
fn page_url(embedded: Option<String>, walked: Vec<String>) -> Option<String> {
    embedded.into_iter().chain(walked).find(|url| is_visitable(url))
}

/// Whether the application of a window may still be building the tree of a page. See
/// [`quirks::PAGE_BUILD_TIME`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageBuild {
    MayBeBuilding,
    Done,
}

/// Turns what the walk of a window found into the window's reading. `embedded` is the document
/// that the window points at.
fn classify(walked: Walked, embedded: Option<Embedded>, pages: PageBuild) -> Reading {
    let Walked {
        mut reading,
        document_urls,
        documents,
        dialog_covers_page,
    } = walked;
    normalize(&mut reading.root);
    // A window can name a document that the walk did not meet. Such a window is still
    // building the tree of that document. Some applications have not even named the document yet.
    let expects_a_document = embedded.is_some() || pages == PageBuild::MayBeBuilding;
    if expects_a_document && documents == 0 && !dialog_covers_page {
        reading.loading = Loading::InProgress;
    }
    let embedded = embedded.and_then(|embedded| embedded.url);
    // A browser's window can hold a panel of the browser's interface beside its page, so
    // only a window with nothing else is part of the interface.
    let mut urls = embedded.iter().chain(&document_urls).peekable();
    if urls.peek().is_some() && urls.all(|url| quirks::is_browser_ui(url)) {
        reading.kind = WindowKind::BrowserUi;
    }
    reading.url = page_url(embedded, document_urls);
    reading
}

/// The toolkit that `lookup` found, which tells whether a read needs a check of its privacy
/// when private windows are read as `reads`.
///
/// Fails when the lookup failed and the check might be needed. A read that records private
/// windows doesn't need the check, so the read goes on without the toolkit.
fn toolkit_for_check(
    lookup: &ToolkitLookup,
    reads: PrivateWindows,
) -> Result<Option<&Toolkit>, Error> {
    match lookup {
        ToolkitLookup::Named(toolkit) => Ok(Some(toolkit)),
        ToolkitLookup::Unnamed => Ok(None),
        ToolkitLookup::Failed => match reads {
            PrivateWindows::Exclude => Err(Error::NoAnswer),
            PrivateWindows::Capture => Ok(None),
        },
    }
}

/// Which elements count as showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShowingRule {
    /// The elements whose state says that they are showing.
    ByState,
    /// Every element that answers for its state, as inside a document that is read whole.
    /// Inside a document, "not showing" mostly means "scrolled out of view".
    Everything,
}

/// What the state bits of an element say about how the element is read.
struct Seen {
    showing: bool,
    /// Whether the element reports that it is busy, as a document does while it loads.
    busy: bool,
}

impl Seen {
    /// Reads the state bits of an element with the role `atspi`.
    fn of(state: Option<StateSet>, atspi: Option<AtspiRole>, rule: ShowingRule) -> Self {
        let visible_counts = atspi.is_some_and(quirks::shows_without_the_state);
        let showing = state.is_some_and(|state| {
            rule == ShowingRule::Everything
                || state.is_showing()
                || (visible_counts && state.is_visible())
        });
        Self {
            busy: state.is_some_and(StateSet::is_busy),
            showing,
        }
    }
}

/// Whether the options below an element report their checked state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptionState {
    Reported,
    /// The options lie in a GTK 3 popover. See [`quirks::hides_popover_option_state`].
    Unknown,
}

/// Whether the application's popovers hide the checked state of their options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PopoverOptions {
    Reported,
    /// GTK 3 omits `STATE_CHECKED` on popover check boxes and radio buttons.
    HiddenByGtk3,
}

/// Where a queued element hangs in the tree that the reader builds.
#[derive(Clone, Copy)]
struct Origin {
    /// The arena index of the parent element, or `None` for the root of the walk.
    parent: Option<usize>,
    /// How far below the window the element hangs.
    depth: usize,
    within: Within,
    option_state: OptionState,
}

impl Origin {
    /// The origin of the element that a walk starts from.
    const fn root(within: Within) -> Self {
        Self {
            parent: None,
            depth: 0,
            within,
            option_state: OptionState::Reported,
        }
    }

    /// The origin of the children of `fetched`, which sits in the arena at `parent`.
    const fn inside(self, parent: usize, fetched: &Fetched) -> Self {
        Self {
            parent: Some(parent),
            depth: self.depth + 1,
            within: fetched.within,
            option_state: self.option_state,
        }
    }
}

/// An element whose children are still object references.
struct Fetched {
    node: Node,
    /// The role of the element, when the element answered for it.
    atspi: Option<AtspiRole>,
    /// Whether `GetState` answered for this element.
    state_answered: bool,
    /// Whether reading a listed document for this element hit the read deadline.
    out_of_time: bool,
    children: Vec<Object>,
    /// The raw URL of a document for `BrowserUi` classification and `page_url` selection.
    url: Option<String>,
    /// Whether the element is a showing document that is still loading.
    loading: Loading,
    /// Where the element is on screen, when the element is a showing terminal.
    terminal: Option<Rect>,
    /// How many elements below this one are already part of `node`, because the element is a
    /// document that was read from a listing.
    listed: usize,
    /// Where the element is on screen. Only elements outside documents are located.
    rect: Option<Rect>,
    /// Where the children of the element lie.
    within: Within,
    /// The element, and the elements of its listing, that did not tell their role.
    unknown_roles: UnknownRoles,
}

impl Fetched {
    /// Stores the raw document URL for window classification and keeps only visitable URLs on
    /// the serialized node.
    fn set_url(&mut self, url: Option<String>) {
        self.node.url = url.as_ref().filter(|u| is_visitable(u)).cloned();
        self.url = url;
    }
}

/// An element that waits to be fetched, and where it hangs in the tree.
struct Queued {
    origin: Origin,
    object: Object,
    /// The role of the element, when a call before the walk already found it.
    known_role: Option<AtspiRole>,
}

/// A fetched element, and where it hangs in the tree.
struct Placed {
    origin: Origin,
    fetched: Fetched,
}

/// What an element is.
#[derive(Clone, Copy)]
struct Identity {
    atspi: AtspiRole,
    web: WebElement,
}

/// What the application of a window changes about how a walk reads the window's elements.
struct Adjustments {
    /// Whether the options in the window's popovers report their state.
    popovers: PopoverOptions,
    /// The elements that the application leaves out of the tree. See
    /// [`quirks::leaves_roleless_elements_out`].
    unlisted: Unlisted,
    /// Whether an element without height is hidden. See [`Profile::hides_by_height`].
    hides_by_height: bool,
}

impl Adjustments {
    /// The adjustments for the windows of `app`, whose profile is `profile`, bounded by
    /// `deadline`.
    async fn of(bus: &Bus, app: &App, profile: &Profile, deadline: Instant) -> Self {
        let toolkit = profile.toolkit.named();
        let popovers = if toolkit.is_some_and(quirks::hides_popover_option_state) {
            PopoverOptions::HiddenByGtk3
        } else {
            PopoverOptions::Reported
        };
        let unlisted = if toolkit.is_some_and(quirks::leaves_roleless_elements_out) {
            tokio::time::timeout_at(deadline, Unlisted::fetch(bus, app)).await.unwrap_or_default()
        } else {
            Unlisted::default()
        };
        Self {
            popovers,
            unlisted,
            hides_by_height: profile.hides_by_height(),
        }
    }
}

/// Fetches one breadth-first level for [`walk_levels`].
trait LevelFetcher {
    fn fetch_level(
        &mut self,
        level: Vec<Queued>,
        budget: &ListingBudget,
    ) -> impl Future<Output = LevelOutcome> + Send;
}

struct ReaderLevelFetcher<'a> {
    reader: &'a Reader<'a>,
    window: &'a Object,
    adjustments: &'a Adjustments,
}

impl LevelFetcher for ReaderLevelFetcher<'_> {
    async fn fetch_level(&mut self, level: Vec<Queued>, budget: &ListingBudget) -> LevelOutcome {
        self.reader.fetch_level(self.window, level, self.adjustments, budget).await
    }
}

/// Marks `completeness` as [`Completeness::Truncated`] while preserving
/// [`Completeness::OutOfTime`].
fn mark_truncated(completeness: &mut Completeness) {
    if *completeness != Completeness::OutOfTime {
        *completeness = Completeness::Truncated;
    }
}

/// Walks levels breadth-first from `root` via `fetcher` until the frontier empties,
/// `max_nodes` is reached, or `deadline` expires.
async fn walk_levels<F: LevelFetcher>(
    root: Queued,
    max_nodes: usize,
    deadline: Instant,
    fetcher: &mut F,
) -> Result<Walked, Error> {
    let mut arena = Arena::default();
    let mut totals = WalkTotals::default();
    let mut completeness = Completeness::Complete;
    // An application can list an element below itself, and the walk would never end.
    let mut visited = HashSet::from([root.object.clone()]);
    let mut frontier = vec![root];
    while !frontier.is_empty() {
        let remaining = max_nodes.saturating_sub(arena.len() + totals.listed);
        if remaining == 0 {
            mark_truncated(&mut completeness);
            break;
        }
        if Instant::now() >= deadline {
            completeness = Completeness::OutOfTime;
            break;
        }
        if frontier.len() > remaining {
            frontier.truncate(remaining);
            mark_truncated(&mut completeness);
        }
        let budget = ListingBudget::new(remaining - frontier.len());
        let level = std::mem::take(&mut frontier);
        let LevelOutcome {
            placed,
            mut timed_out,
        } = fetcher.fetch_level(level, &budget).await;
        if timed_out {
            completeness = Completeness::OutOfTime;
        }
        for Placed {
            origin,
            mut fetched,
        } in placed
        {
            if origin.depth == 0 && !fetched.state_answered {
                return Err(Error::NoAnswer);
            }
            if fetched.out_of_time {
                timed_out = true;
                completeness = Completeness::OutOfTime;
            }
            totals.record(origin, &mut fetched);
            let inside = origin.inside(arena.len(), &fetched);
            let children = std::mem::take(&mut fetched.children);
            let child_order = if inside.within.in_document() {
                ChildOrder::InTreeOrder
            } else {
                ChildOrder::ByPosition
            };
            arena.push(origin.parent, fetched, child_order);
            if timed_out {
                continue;
            }
            if !children.is_empty() && inside.depth >= MAX_TREE_DEPTH {
                mark_truncated(&mut completeness);
                continue;
            }
            let unvisited = children.into_iter().filter(|child| visited.insert(child.clone()));
            frontier.extend(unvisited.map(|object| Queued {
                origin: inside,
                object,
                known_role: None,
            }));
        }
        if timed_out {
            break;
        }
    }
    if arena.is_empty() {
        return Err(Error::NoAnswer);
    }
    let nodes = arena.len() + totals.listed;
    let kind = totals.window_kind(arena.window_area());
    let unknown_roles = totals.unknown_roles;
    if unknown_roles.count() > 0 {
        tracing::debug!(
            elements = unknown_roles.count(),
            timed_out = unknown_roles.timed_out(),
            "elements of a window did not tell their role"
        );
    }
    Ok(Walked {
        reading: Reading {
            root: arena.into_tree(),
            kind,
            loading: totals.loading,
            url: None,
            stats: ReadStats {
                nodes,
                completeness: unknown_roles.completeness(completeness),
                unknown_roles: unknown_roles.count(),
            },
        },
        document_urls: totals.document_urls,
        documents: totals.documents,
        dialog_covers_page: totals.dialog_covers_page,
    })
}

/// The outcome of fetching one breadth-first level.
struct LevelOutcome {
    placed: Vec<Placed>,
    timed_out: bool,
}

pub struct Reader<'a> {
    bus: &'a Bus,
    deadline: Instant,
    max_nodes: usize,
    extent: Extent,
    private_windows: PrivateWindows,
}

impl<'a> Reader<'a> {
    pub fn new(bus: &'a Bus, limits: Limits, private_windows: PrivateWindows) -> Self {
        Self {
            bus,
            deadline: Instant::now() + limits.budget,
            max_nodes: limits.max_nodes,
            extent: limits.extent,
            private_windows,
        }
    }
}

impl Reader<'_> {
    /// Reads `window`. `profiles` tells what the application of the window is, and `private`
    /// tells whether the window is a private browser window.
    ///
    /// Fails when the root window doesn't answer for its role or state, when the application
    /// doesn't tell its toolkit while privacy checking is active, or when the privacy check
    /// can't finish.
    pub async fn read(
        &self,
        window: &Object,
        profiles: &Profiles,
        private: &PrivateWindowChecker,
    ) -> Result<Reading, Error> {
        let (profile, role) = future::join(
            profiles.profile(self.bus, window.app(), Waiter::Call),
            self.bus.role(window),
        )
        .await;
        let toolkit = toolkit_for_check(&profile.toolkit, self.private_windows)?;
        let role = role?;
        // A hidden document, such as a background tab, is read as a whole.
        let within = match role.role() {
            Role::Document => Within::Document,
            _ => Within::Window,
        };
        // The check runs beside the walk, and a private window ends the walk.
        let check = pin!(self.is_private(window, Subject::of(role), toolkit, private));
        let content = pin!(self.read_content(window, within, role, &profile, profiles));
        let (is_private, reading) = match future::select(check, content).await {
            Either::Left((is_private, content)) => {
                if is_private? {
                    return Ok(Reading::of_private_window());
                }
                (false, content.await?)
            }
            Either::Right((reading, check)) => {
                let reading = reading?;
                (check.await?, reading)
            }
        };
        Ok(if is_private {
            Reading::of_private_window()
        } else {
            reading
        })
    }

    /// Whether `window`, which a read starts from as `subject`, is part of a private window
    /// whose content the read leaves out.
    async fn is_private(
        &self,
        window: &Object,
        subject: Subject,
        toolkit: Option<&Toolkit>,
        private: &PrivateWindowChecker,
    ) -> Result<bool, Error> {
        let marking = toolkit
            .and_then(PrivateMarking::of)
            .filter(|_| self.private_windows == PrivateWindows::Exclude);
        let Some(marking) = marking else {
            return Ok(false);
        };
        private.is_private(self.bus, window, subject, marking).await
    }

    /// Reads the content of `window`, starting inside `within`. `profile` is the profile of
    /// the window's application.
    async fn read_content(
        &self,
        window: &Object,
        within: Within,
        role: AtspiRole,
        profile: &Profile,
        profiles: &Profiles,
    ) -> Result<Reading, Error> {
        // The window points at one of its documents. The walk reports the URL of every
        // document that it reads, and `page_url` picks the one to report.
        let embedded = async {
            profiles.asks_for_relations(window.app());
            tokio::time::timeout_at(self.deadline, async {
                let embedded = self.bus.embedded_document(window).await?;
                Some(Embedded {
                    url: self.bus.document_url(&embedded, quirks::DOCUMENT_URL_ATTRIBUTES).await,
                })
            })
            .await
            .ok()
            .flatten()
        };
        let adjustments = Adjustments::of(self.bus, window.app(), profile, self.deadline).await;
        let root = Queued {
            origin: Origin::root(within),
            object: window.clone(),
            known_role: Some(role),
        };
        let (walked, embedded) =
            future::join(self.walk(window, root, &adjustments), embedded).await;
        let pages = if profiles.may_be_building_pages(window.app()) {
            PageBuild::MayBeBuilding
        } else {
            PageBuild::Done
        };
        Ok(classify(walked?, embedded, pages))
    }

    /// Reads `window` element by element, level by level, starting from `root`.
    async fn walk(
        &self,
        window: &Object,
        root: Queued,
        adjustments: &Adjustments,
    ) -> Result<Walked, Error> {
        let mut fetcher = ReaderLevelFetcher {
            reader: self,
            window,
            adjustments,
        };
        walk_levels(root, self.max_nodes, self.deadline, &mut fetcher).await
    }

    /// Fetches one level of the walk, many elements at a time, stopping when
    /// [`deadline`](Self::deadline) expires.
    ///
    /// Results are written directly into pre-sized slots by index, preserving the order of
    /// `level` without sorting.
    async fn fetch_level(
        &self,
        window: &Object,
        level: Vec<Queued>,
        adjustments: &Adjustments,
        budget: &ListingBudget,
    ) -> LevelOutcome {
        let len = level.len();
        let mut slots: Vec<Option<Placed>> = (0..len).map(|_| None).collect();
        let mut stream = stream::iter(level.into_iter().enumerate())
            .map(|(index, queued)| async move {
                let origin = if queued.origin.parent == Some(0)
                    && adjustments.popovers == PopoverOptions::HiddenByGtk3
                {
                    self.find_popover(window, &queued.object, queued.origin).await
                } else {
                    queued.origin
                };
                Indexed {
                    index,
                    value: Placed {
                        origin,
                        fetched: self.fetch(&queued, origin, adjustments, budget).await,
                    },
                }
            })
            .buffer_unordered(IN_FLIGHT);
        let timed_out = tokio::time::timeout_at(self.deadline, async {
            while let Some(Indexed { index, value }) = stream.next().await {
                slots[index] = Some(value);
            }
        })
        .await
        .is_err();
        let placed = slots.into_iter().flatten().collect();
        LevelOutcome { placed, timed_out }
    }

    /// Marks `origin` as lying in a popover when `object`, a child of `window`, is a GTK 3
    /// popover. See [`quirks::is_popover_child`].
    async fn find_popover(&self, window: &Object, object: &Object, origin: Origin) -> Origin {
        match self.bus.parent(object).await {
            Ok(parent) if quirks::is_popover_child(window, &parent) => Origin {
                option_state: OptionState::Unknown,
                ..origin
            },
            _ => origin,
        }
    }

    /// Fetches one element. An element that fails to answer is treated as hidden, and an
    /// element that does not tell its role is left empty and counted.
    async fn fetch(
        &self,
        queued: &Queued,
        origin: Origin,
        adjustments: &Adjustments,
        budget: &ListingBudget,
    ) -> Fetched {
        let object = &queued.object;
        let Origin { within, .. } = origin;
        let (state, answer) =
            future::join(self.bus.state(object), self.identify(queued, within)).await;
        let mut unknown_roles = UnknownRoles::default();
        let identity = answer.inspect_err(|&failure| unknown_roles.add(failure)).ok();
        let atspi = identity.map(|identity| identity.atspi);
        let role = match identity {
            Some(Identity {
                web: WebElement::Terminal,
                ..
            }) => Role::Terminal,
            Some(Identity {
                web: WebElement::LiveRegion,
                ..
            }) => Role::Controls,
            Some(identity) => within.role(identity.atspi),
            None => Role::Container,
        };
        let is_option = atspi.is_some_and(|atspi| atspi.is_option(within));
        let rule = if self.extent == Extent::Document && within.in_document() {
            ShowingRule::Everything
        } else {
            ShowingRule::ByState
        };
        let state = state.ok();
        let seen = Seen::of(state, atspi, rule);
        let mut fetched = Fetched {
            node: Node {
                role,
                native_role: atspi.map(AtspiRole::native_name).unwrap_or_default(),
                mark: match state {
                    Some(_) if is_option && origin.option_state == OptionState::Unknown => {
                        Mark::None
                    }
                    Some(state) if is_option => option_mark(state),
                    _ => Mark::None,
                },
                visibility: if seen.showing {
                    Visibility::Showing
                } else {
                    Visibility::Hidden
                },
                ..Node::default()
            },
            atspi,
            state_answered: state.is_some(),
            out_of_time: false,
            children: Vec::new(),
            url: None,
            loading: Loading::Finished,
            terminal: None,
            listed: 0,
            rect: None,
            within: atspi.map_or(within, |atspi| within.inner(atspi)),
            unknown_roles,
        };
        if seen.showing && atspi == Some(AtspiRole::TERMINAL) {
            fetched.terminal = self.bus.extents(object).await;
        }
        // An element whose role is unknown could be a password field.
        let Some(atspi) = atspi.filter(|_| seen.showing && role.is_readable()) else {
            return fetched;
        };
        if fetched.within == Within::Button {
            // Only the children of a button can be read, because one of them can be a menu.
            fetched.children = self.bus.children(object).await.unwrap_or_default();
            return fetched;
        }
        if role == Role::Document && seen.busy {
            fetched.loading = Loading::InProgress;
        }
        if role == Role::Document && self.extent == Extent::Document {
            match self.listing(origin, budget).read_document(object, atspi).await {
                ListingOutcome::Listed(listed) => {
                    let rect = self.locate(object, within).await;
                    fetched.node = listed.document;
                    fetched.listed = listed.nodes - 1;
                    fetched.unknown_roles.merge(listed.unknown_roles);
                    fetched.rect = rect;
                    fetched.url = listed.url;
                    return fetched;
                }
                ListingOutcome::OutOfTime => {
                    fetched.out_of_time = true;
                    return fetched;
                }
                ListingOutcome::Fallback => {}
            }
        }
        self.fetch_details(object, origin, adjustments, &mut fetched).await;
        fetched
    }

    /// Finds what the element of `queued`, which lies in `within`, is.
    async fn identify(&self, queued: &Queued, within: Within) -> Result<Identity, RoleFailure> {
        let atspi = match queued.known_role {
            Some(role) => role,
            None => answered_role(self.bus.role(&queued.object).await)?,
        };
        let web = if within.in_document() && quirks::may_be_web_terminal(atspi) {
            classify_web_element(self.bus, &queued.object).await?
        } else {
            WebElement::Normal
        };
        Ok(Identity { atspi, web })
    }

    /// The listing of a document that hangs at `origin`, within `budget`.
    fn listing<'a>(&'a self, origin: Origin, budget: &'a ListingBudget) -> Listing<'a> {
        Listing::new(self.bus, self.deadline, budget, MAX_TREE_DEPTH.saturating_sub(origin.depth))
    }

    /// Fetches the name, the text, and the children of a readable element that isn't a listed
    /// document.
    async fn fetch_details(
        &self,
        object: &Object,
        origin: Origin,
        adjustments: &Adjustments,
        fetched: &mut Fetched,
    ) {
        let role = fetched.node.role;
        let is_option = fetched.atspi.is_some_and(|atspi| atspi.is_option(origin.within));
        let ((name, children, text, heading_level, url), rect) = future::join(
            future::join5(
                self.bus.name(object),
                self.bus.children(object),
                optional((role != Role::Row).then_some(async { self.bus.text(object).await.ok() })),
                optional((role == Role::Heading).then(|| self.bus.heading_level(object))),
                optional(
                    (role == Role::Document)
                        .then(|| self.bus.document_url(object, quirks::DOCUMENT_URL_ATTRIBUTES)),
                ),
            ),
            self.locate(object, origin.within),
        )
        .await;
        fetched.rect = rect;
        if adjustments.hides_by_height && rect.is_some_and(|rect| rect.height == 0) {
            fetched.node.visibility = Visibility::Hidden;
            return;
        }
        fetched.node.name = name.unwrap_or_default();
        fetched.node.text = text;
        if is_option && quirks::names_option_by_label(&fetched.node) {
            fetched.node.name = self.bus.label(object).await.unwrap_or_default();
        }
        if role == Role::ListItem
            && let Some(text) = &mut fetched.node.text
        {
            quirks::strip_list_bullet(text);
        }
        fetched.node.heading_level = heading_level;
        // An option is read as its mark and its name. The children of a named option only
        // repeat the name, such as the title and the switch inside a libadwaita switch row.
        if !is_option || fetched.node.name.trim().is_empty() {
            let mut children = children.unwrap_or_default();
            adjustments.unlisted.insert_into(object, &mut children);
            fetched.children = children;
        }
        fetched.set_url(url);
    }

    /// Where `object` is on screen. Only elements outside documents are located.
    async fn locate(&self, object: &Object, within: Within) -> Option<Rect> {
        optional((!within.in_document()).then(|| self.bus.extents(object))).await
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::super::bus::ToolkitFamily;
    use super::*;

    #[rstest]
    #[case::the_embedded_page(
        Some("https://a.example/"),
        &["devtools://x", "https://a.example/"],
        Some("https://a.example/")
    )]
    #[case::a_side_panel_had_the_focus(
        Some("chrome://side-panel/"),
        &["file:///page.html", "chrome://side-panel/"],
        Some("file:///page.html")
    )]
    #[case::only_a_browser_page(Some("chrome://bookmarks/"), &["chrome://bookmarks/"], None)]
    #[case::vscode_internal(Some("vscode-file://vscode-app/index.html"), &[], None)]
    #[case::no_embedded_document(None, &["about:blank", "http://b.example/"], Some("http://b.example/"))]
    #[case::no_documents(None, &[], None)]
    fn the_reported_url_is_only_a_visitable_page(
        #[case] embedded: Option<&str>,
        #[case] walked: &[&str],
        #[case] expected: Option<&str>,
    ) {
        let walked = walked.iter().map(|&url| url.to_owned()).collect();
        assert_eq!(page_url(embedded.map(str::to_owned), walked).as_deref(), expected);
    }

    fn walked_with(document_urls: &[&str], documents: usize, dialog_covers_page: bool) -> Walked {
        Walked {
            reading: Reading {
                root: Node::default(),
                kind: WindowKind::Other,
                loading: Loading::Finished,
                url: None,
                stats: ReadStats {
                    nodes: 1,
                    completeness: Completeness::Complete,
                    unknown_roles: 0,
                },
            },
            document_urls: document_urls.iter().map(|&u| u.to_owned()).collect(),
            documents,
            dialog_covers_page,
        }
    }

    #[rstest]
    #[case::chrome_omnibox(
        Some("chrome://omnibox-popup.top-chrome/"),
        &["chrome://omnibox-popup.top-chrome/"],
        WindowKind::BrowserUi,
        None
    )]
    #[case::edge_top_chrome(
        None,
        &["edge://omnibox-popup.top-chrome/"],
        WindowKind::BrowserUi,
        None
    )]
    #[case::brave_top_chrome(
        None,
        &["brave://tab-search.top-chrome/"],
        WindowKind::BrowserUi,
        None
    )]
    #[case::chrome_untrusted_top_chrome(
        None,
        &["chrome-untrusted://read-anything-side-panel.top-chrome/"],
        WindowKind::BrowserUi,
        None
    )]
    #[case::browser_ui_beside_real_page(
        Some("chrome://omnibox-popup.top-chrome/"),
        &["https://atuin.sh/"],
        WindowKind::Other,
        Some("https://atuin.sh/")
    )]
    #[case::browser_settings_not_visitable(
        Some("chrome://settings/"),
        &["chrome://settings/"],
        WindowKind::Other,
        None
    )]
    fn classify_detects_browser_ui_before_dropping_non_visitable_urls(
        #[case] embedded_url: Option<&str>,
        #[case] walked_urls: &[&str],
        #[case] expected_kind: WindowKind,
        #[case] expected_url: Option<&str>,
    ) {
        let embedded = embedded_url.map(|u| Embedded {
            url: Some(u.to_owned()),
        });
        let reading =
            classify(walked_with(walked_urls, walked_urls.len(), false), embedded, PageBuild::Done);
        assert_eq!(reading.kind, expected_kind);
        assert_eq!(reading.url.as_deref(), expected_url);
    }

    #[rstest]
    #[case::building_without_documents(
        None,
        0,
        false,
        PageBuild::MayBeBuilding,
        Loading::InProgress
    )]
    #[case::embedded_without_documents(
        Some("https://a.example/"),
        0,
        false,
        PageBuild::Done,
        Loading::InProgress
    )]
    #[case::dialog_covers_missing_document(
        Some("https://a.example/"),
        0,
        true,
        PageBuild::Done,
        Loading::Finished
    )]
    #[case::document_present(
        Some("https://a.example/"),
        1,
        false,
        PageBuild::MayBeBuilding,
        Loading::Finished
    )]
    fn classify_marks_loading_when_expected_document_is_missing(
        #[case] embedded_url: Option<&str>,
        #[case] documents: usize,
        #[case] dialog_covers_page: bool,
        #[case] pages: PageBuild,
        #[case] expected_loading: Loading,
    ) {
        let embedded = embedded_url.map(|u| Embedded {
            url: Some(u.to_owned()),
        });
        let reading = classify(walked_with(&[], documents, dialog_covers_page), embedded, pages);
        assert_eq!(reading.loading, expected_loading);
    }

    #[rstest]
    #[case::named_excluded(PrivateWindows::Exclude, Some("Gecko"), Ok(Some("Gecko")))]
    #[case::unnamed(PrivateWindows::Exclude, None, Ok(None))]
    #[case::failed_excluded(PrivateWindows::Exclude, Some("failed"), Err(()))]
    #[case::failed_captured(PrivateWindows::Capture, Some("failed"), Ok(None))]
    fn a_failed_toolkit_lookup_fails_only_a_read_that_checks_privacy(
        #[case] reads: PrivateWindows,
        #[case] toolkit: Option<&str>,
        #[case] expected: Result<Option<&str>, ()>,
    ) {
        let lookup = match toolkit {
            Some("failed") => ToolkitLookup::Failed,
            Some(name) => ToolkitLookup::Named(std::sync::Arc::new(Toolkit {
                name: name.to_owned(),
                family: ToolkitFamily::of(name, ""),
            })),
            None => ToolkitLookup::Unnamed,
        };
        let found = toolkit_for_check(&lookup, reads);
        assert_eq!(
            found.map(|toolkit| toolkit.map(|toolkit| toolkit.name.as_str())).map_err(|_| ()),
            expected
        );
    }

    struct FnFetcher<F>(F);

    impl<F> LevelFetcher for FnFetcher<F>
    where
        F: FnMut(Vec<Queued>, &ListingBudget) -> LevelOutcome + Send,
    {
        fn fetch_level(
            &mut self,
            level: Vec<Queued>,
            budget: &ListingBudget,
        ) -> impl Future<Output = LevelOutcome> + Send {
            std::future::ready((self.0)(level, budget))
        }
    }

    fn test_obj(path: &str) -> Object {
        Object::new(App::new(":1.5"), zbus::ObjectPath::try_from(path).expect("valid path"))
    }

    fn test_fetched(children: Vec<Object>, out_of_time: bool, listed: usize) -> Fetched {
        Fetched {
            node: Node::default(),
            atspi: Some(AtspiRole::FRAME),
            state_answered: true,
            out_of_time,
            children,
            url: None,
            loading: Loading::Finished,
            terminal: None,
            listed,
            rect: None,
            within: Within::Window,
            unknown_roles: UnknownRoles::default(),
        }
    }

    #[rstest]
    #[case::out_of_time_before_deep_node(true)]
    #[case::deep_node_before_out_of_time(false)]
    #[tokio::test]
    async fn walk_preserves_out_of_time_when_max_tree_depth_is_hit_in_same_level(
        #[case] out_of_time_first: bool,
    ) {
        let root = Queued {
            origin: Origin {
                depth: MAX_TREE_DEPTH - 2,
                ..Origin::root(Within::Window)
            },
            object: test_obj("/root"),
            known_role: Some(AtspiRole::FRAME),
        };
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        let mut rounds = 0_usize;
        let mut fetcher = FnFetcher(|level: Vec<Queued>, _: &ListingBudget| {
            rounds += 1;
            let placed = level
                .into_iter()
                .map(|queued| match queued.object.path() {
                    "/root" => Placed {
                        origin: queued.origin,
                        fetched: test_fetched(vec![test_obj("/a"), test_obj("/b")], false, 0),
                    },
                    "/a" => Placed {
                        origin: queued.origin,
                        fetched: if out_of_time_first {
                            test_fetched(Vec::new(), true, 0)
                        } else {
                            test_fetched(vec![test_obj("/too_deep")], false, 0)
                        },
                    },
                    "/b" => Placed {
                        origin: queued.origin,
                        fetched: if out_of_time_first {
                            test_fetched(vec![test_obj("/too_deep")], false, 0)
                        } else {
                            test_fetched(Vec::new(), true, 0)
                        },
                    },
                    other => panic!("unexpected object {other}"),
                })
                .collect();
            LevelOutcome {
                placed,
                timed_out: false,
            }
        });

        let walked = walk_levels(root, 100, deadline, &mut fetcher).await.expect("walk completes");

        assert_eq!(rounds, 2, "out_of_time must stop the walk after the current level");
        assert_eq!(walked.reading.stats.completeness, Completeness::OutOfTime);
    }

    #[rstest]
    #[case::frontier_truncated_to_max_nodes(3, 0)]
    #[case::listed_nodes_exhaust_max_nodes(4, 2)]
    #[tokio::test]
    async fn walk_preserves_out_of_time_when_max_nodes_is_hit_in_same_level(
        #[case] max_nodes: usize,
        #[case] listed_on_sibling: usize,
    ) {
        let root = Queued {
            origin: Origin::root(Within::Window),
            object: test_obj("/root"),
            known_role: Some(AtspiRole::FRAME),
        };
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        let mut rounds = 0_usize;
        let mut fetcher = FnFetcher(|level: Vec<Queued>, _: &ListingBudget| {
            rounds += 1;
            let placed = level
                .into_iter()
                .map(|queued| match queued.object.path() {
                    "/root" => Placed {
                        origin: queued.origin,
                        fetched: test_fetched(
                            vec![test_obj("/c1"), test_obj("/c2"), test_obj("/c3")],
                            false,
                            0,
                        ),
                    },
                    "/c1" => Placed {
                        origin: queued.origin,
                        fetched: test_fetched(vec![test_obj("/grandchild")], true, 0),
                    },
                    "/c2" | "/c3" => Placed {
                        origin: queued.origin,
                        fetched: test_fetched(
                            vec![test_obj("/other_grandchild")],
                            false,
                            listed_on_sibling,
                        ),
                    },
                    other => panic!("unexpected object {other}"),
                })
                .collect();
            LevelOutcome {
                placed,
                timed_out: false,
            }
        });

        let walked =
            walk_levels(root, max_nodes, deadline, &mut fetcher).await.expect("walk completes");

        assert_eq!(rounds, 2, "out_of_time must stop before another level runs");
        assert_eq!(walked.reading.stats.completeness, Completeness::OutOfTime);
    }

    #[rstest]
    #[tokio::test]
    async fn walk_reports_truncated_when_max_nodes_hit_without_timeout() {
        let root = Queued {
            origin: Origin::root(Within::Window),
            object: test_obj("/root"),
            known_role: Some(AtspiRole::FRAME),
        };
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        let mut fetcher = FnFetcher(|level: Vec<Queued>, _: &ListingBudget| {
            let placed = level
                .into_iter()
                .map(|queued| match queued.object.path() {
                    "/root" => Placed {
                        origin: queued.origin,
                        fetched: test_fetched(vec![test_obj("/c1"), test_obj("/c2")], false, 0),
                    },
                    _ => Placed {
                        origin: queued.origin,
                        fetched: test_fetched(Vec::new(), false, 0),
                    },
                })
                .collect();
            LevelOutcome {
                placed,
                timed_out: false,
            }
        });

        let walked = walk_levels(root, 2, deadline, &mut fetcher).await.expect("walk completes");

        assert_eq!(walked.reading.stats.completeness, Completeness::Truncated);
        assert_eq!(walked.reading.stats.nodes, 2);
    }
}
