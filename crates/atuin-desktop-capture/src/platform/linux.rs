//! The Linux backend: AT-SPI over D-Bus.

mod ancestors;
mod apps;
mod bus;
mod desktop_entries;
mod events;
mod location;
mod normalize;
mod notices;
mod outline;
mod private;
mod procs;
mod quirks;
mod read;
mod roles;
#[cfg(test)]
mod test_bus;
mod unlisted;

use std::collections::HashSet;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use futures::{Stream, StreamExt as _, future, stream};
use tokio::time::Instant;
use zbus::{Connection, Variant};

use self::ancestors::Climb;
use self::apps::{AppKind, Profiles, Waiter};
pub use self::bus::{App, Object};
use self::bus::{Bus, IN_FLIGHT, REGISTRY};
use self::desktop_entries::DesktopNames;
use self::events::{EventQueue, PauseState};
use self::private::PrivateWindowChecker;
use self::procs::{AppIdMatcher, Process, Sandbox, find_browsers, own_processes};
use self::read::Reader;
use self::roles::AtspiRole;
use crate::backend::{
    AppIdentity, AppInfo, Backend, Error, Event, Inspect, Limits, Platform, PrivateWindows,
    ProcessApp, Purpose, Reading, Role, WindowClass,
};
use crate::outline::Outline;
use crate::readiness::{MissingAppNotes, Remedy, SessionVariable, UnreadyApp};
use crate::urls::is_visitable;

/// How long a running application needs to join the accessibility bus.
const WAKE_TIME: Duration = Duration::from_secs(3);

/// How many elements outside documents a search for the documents of a window visits.
const MAX_FRAME_ELEMENTS: usize = 2_000;

/// How long searching one window for its outermost documents may take.
const OUTERMOST_DOCUMENTS_BUDGET: Duration = Duration::from_millis(500);

/// The names that terminal emulators go by on the accessibility bus.
///
/// Some terminals name themselves by their application id: GNOME Terminal 3.56 appears on the
/// bus as `org.gnome.Terminal`.
const TERMINAL_APPS: &[&str] = &[
    "Alacritty",
    "Black Box",
    "blackbox-terminal",
    "com.mitchellh.ghostty",
    "com.raggesilver.BlackBox",
    "Console",
    "contour",
    "cool-retro-term",
    "deepin-terminal",
    "foot",
    "Ghostty",
    "gnome-terminal",
    "gnome-terminal-server",
    "guake",
    "Hyper",
    "kgx",
    "kitty",
    "konsole",
    "lxterminal",
    "mate-terminal",
    "org.gnome.Console",
    "org.gnome.Ptyxis",
    "org.gnome.Terminal",
    "org.kde.konsole",
    "org.kde.yakuake",
    "org.wezfurlong.wezterm",
    "ptyxis",
    "qterminal",
    "rio",
    "st",
    "Tabby",
    "Terminal",
    "terminator",
    "terminology",
    "tilda",
    "tilix",
    "Warp",
    "WezTerm",
    "wezterm-gui",
    "xfce4-terminal",
    "xterm",
    "yakuake",
];

/// The session-wide `org.a11y.Status.IsEnabled` flag, as it was before this process connected.
///
/// Qt applications and Firefox join the accessibility bus only when the flag is on. The
/// registry turns the flag on when a client starts listening for events, and off when the last
/// listening client leaves. An application that was already running needs a moment to join.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolkitSwitch {
    On,
    Off,
    Unknown,
}

/// A connection to the accessibility bus of the session.
pub struct AtSpi {
    bus: Bus,
    toolkit_switch: ToolkitSwitch,
    pause: PauseState,
    events: EventQueue,
    profiles: Arc<Profiles>,
    private_windows: PrivateWindowChecker,
    desktop_names: DesktopNames,
}

impl AtSpi {
    async fn open(purpose: Purpose) -> Result<Self, zbus::Error> {
        let session = Connection::session().await?;
        let address: String = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .await?
            .body()
            .deserialize()?;
        let conn = zbus::connection::Builder::address(address.as_str()).build().await?;
        let status = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.a11y.Status", "IsEnabled"),
            )
            .await
            .and_then(|reply| {
                let body = reply.body();
                let value: Variant<'_> = body.deserialize()?;
                bool::try_from(&value)
            });
        let toolkit_switch = match status {
            Ok(true) => ToolkitSwitch::On,
            Ok(false) => ToolkitSwitch::Off,
            Err(_) => ToolkitSwitch::Unknown,
        };

        let bus = Bus::new(conn);
        let events = EventQueue::open(&address, &bus, session, purpose).await?;
        Ok(Self {
            bus,
            toolkit_switch,
            pause: PauseState::for_purpose(purpose),
            events,
            profiles: Arc::default(),
            private_windows: PrivateWindowChecker::default(),
            desktop_names: DesktopNames::default(),
        })
    }

    /// Lists the root object of every application on the accessibility bus, except the
    /// applications that only draw the frames of other windows and the desktop shell.
    async fn roots(&self) -> Result<Vec<Object>, Error> {
        let roots = self.bus.children(&Object::root(App::new(REGISTRY))).await?;
        Ok(stream::iter(roots)
            .map(|root| async move {
                let kind = self.profiles.profile(&self.bus, root.app(), Waiter::Call).await.kind;
                (kind == AppKind::Application).then_some(root)
            })
            .buffered(IN_FLIGHT)
            .filter_map(future::ready)
            .collect()
            .await)
    }

    /// Finds the window that the user is working in.
    ///
    /// A window can keep its active state while it is minimized or hidden, so the window must
    /// also be showing. Returns as soon as the first non-popup active window answers so a hung
    /// background application can't stall the lookup. A window that looks like a popup counts
    /// only when no other window is active: xfwm4 keeps an unnamed window of the `window` role
    /// active and showing at all times.
    async fn active_among(&self, windows: impl Stream<Item = Object>) -> Option<Object> {
        let mut active = pin!(
            windows
                .map(|window| async move {
                    let state = self.bus.state(&window).await.ok()?;
                    state.is_active_window().then_some(window)
                })
                .buffer_unordered(IN_FLIGHT)
                .filter_map(future::ready)
        );
        let mut popup = None;
        while let Some(window) = active.next().await {
            if !matches!(self.window_class(&window).await, Ok(WindowClass::Popup)) {
                return Some(window);
            }
            popup.get_or_insert(window);
        }
        popup
    }

    /// Finds the documents of `window` that lie outside other documents, by walking the
    /// elements around them within [`MAX_FRAME_ELEMENTS`] and [`OUTERMOST_DOCUMENTS_BUDGET`].
    /// Controls such as toolbars are left out.
    ///
    /// A Collection query for documents would be one call, but Firefox answered it for a window
    /// with a 3,000-line page in more than a second, the timeout of a call.
    async fn outermost_documents(&self, window: &Object) -> Vec<Object> {
        let deadline = Instant::now() + OUTERMOST_DOCUMENTS_BUDGET;
        let mut documents = Vec::new();
        let mut visited = HashSet::from([window.clone()]);
        let mut frontier = vec![window.clone()];
        let mut out_of_time = false;
        while !frontier.is_empty() && visited.len() < MAX_FRAME_ELEMENTS {
            let remaining = MAX_FRAME_ELEMENTS.saturating_sub(visited.len());
            let mut roles = pin!(
                stream::iter(std::mem::take(&mut frontier))
                    .map(
                        |object| async move { self.bus.children(&object).await.unwrap_or_default() }
                    )
                    .buffer_unordered(IN_FLIGHT)
                    .flat_map(stream::iter)
                    // An application can list an element below itself, and the search would
                    // never end without tracking visited objects.
                    .filter(|child| future::ready(visited.insert(child.clone())))
                    .take(remaining)
                    .map(|object| async move {
                        Child {
                            role: self.bus.role(&object).await.ok().map(AtspiRole::role),
                            object,
                        }
                    })
                    .buffer_unordered(IN_FLIGHT)
            );
            out_of_time = tokio::time::timeout_at(deadline, async {
                while let Some(child) = roles.next().await {
                    match child.role {
                        Some(Role::Document) => documents.push(child.object),
                        Some(role) if role.is_readable() => frontier.push(child.object),
                        // An element whose role is unknown could be a password field.
                        Some(_) | None => {}
                    }
                }
            })
            .await
            .is_err();
            if out_of_time {
                break;
            }
        }
        // The sweep runs once each time that capture starts, so the message doesn't repeat
        // often.
        if out_of_time || !frontier.is_empty() {
            tracing::debug!(
                ?window,
                found = documents.len(),
                out_of_time,
                "the search for the documents of a window stopped early, so some of the window's \
                 background tabs may go unread"
            );
        }
        documents
    }
}

/// Source of parent objects for [`walk_to_top_level`], which tests replace.
///
/// An async closure would be a simpler seam, but the future of [`AtSpi::top_level`] must be
/// `Send`, and rustc can't prove that for a higher-ranked async closure.
trait TopLevelParent {
    fn parent(&mut self, object: &Object) -> impl Future<Output = Result<Object, Error>> + Send;
}

impl TopLevelParent for &Bus {
    async fn parent(&mut self, object: &Object) -> Result<Object, Error> {
        Bus::parent(self, object).await
    }
}

/// Walks parent links upward from `start` with `parents` until reaching a member of `windows`.
///
/// Returns `None` when the chain reaches the application's root or null parent without meeting a
/// listed window, fails like a [`Climb`], or fails to answer.
async fn walk_to_top_level(
    start: &Object,
    windows: &[Object],
    mut parents: impl TopLevelParent,
) -> Option<Object> {
    if start.is_above_windows() {
        return None;
    }
    let mut climb = Climb::new(start.clone());
    loop {
        let parent = parents.parent(climb.current()).await.ok()?;
        if parent.is_above_windows() {
            return None;
        }
        if windows.contains(&parent) {
            return Some(parent);
        }
        climb.up(parent).ok()?;
    }
}

/// An element that a search for documents reached.
struct Child {
    object: Object,
    /// The read role, when the element answered for its role.
    role: Option<Role>,
}

/// An application, and the process that owns the application's connection when the bus
/// reported that process.
struct Owner {
    app: App,
    pid: Option<u32>,
}

impl Backend for AtSpi {
    type App = App;
    type Window = Object;

    /// Connects and registers for events, regardless of `purpose`.
    ///
    /// The registration is what makes the registry turn toolkit accessibility on, and Qt
    /// applications and Firefox expose nothing without it.
    async fn connect(purpose: Purpose) -> Result<Self, Error> {
        Self::open(purpose).await.map_err(|error| Error::Unavailable(error.into()))
    }

    /// Reports the time that applications need before a read finds their content.
    ///
    /// Connecting turned toolkit accessibility on when it was off, and applications then join
    /// the bus. Asking every window for the document that it shows makes the applications
    /// that build their pages on request start doing so.
    async fn wake_apps(&self) -> Option<Duration> {
        let joining = (self.toolkit_switch != ToolkitSwitch::On).then_some(WAKE_TIME);
        let roots = self.roots().await.unwrap_or_default();
        let documents: usize = stream::iter(roots)
            .map(|root| async move {
                self.profiles.asks_for_relations(root.app());
                let mut documents = 0;
                for window in self.bus.children(&root).await.unwrap_or_default() {
                    documents += usize::from(self.bus.embedded_document(&window).await.is_some());
                }
                documents
            })
            .buffer_unordered(IN_FLIGHT)
            .fold(0, |total, documents| async move { total + documents })
            .await;
        joining.max((documents > 0).then_some(quirks::PAGE_BUILD_TIME))
    }

    async fn apps(&self) -> Result<Vec<App>, Error> {
        Ok(self.roots().await?.into_iter().map(Object::into_app).collect())
    }

    async fn windows(&self, app: &App) -> Result<Vec<Object>, Error> {
        self.bus.children(&Object::root(app.clone())).await
    }

    fn app_of(&self, window: &Object) -> App {
        window.app().clone()
    }

    /// Finds the application whose connection to the accessibility bus belongs to `pid`.
    ///
    /// Returns [`ProcessApp::Unknown`] when the applications can't be listed, or when an
    /// application didn't report its process and no other application runs as `pid`.
    async fn app_of_process(&self, pid: u32) -> ProcessApp<App> {
        let Ok(apps) = self.apps().await else {
            return ProcessApp::Unknown;
        };
        let mut owners = stream::iter(apps)
            .map(|app| async move {
                let owner = self.bus.connection_pid(&app).await;
                Owner { app, pid: owner }
            })
            .buffer_unordered(IN_FLIGHT);
        let mut found = ProcessApp::NoApp;
        while let Some(owner) = owners.next().await {
            match owner.pid {
                Some(owner_pid) if owner_pid == pid => return ProcessApp::App(owner.app),
                Some(_) => {}
                None => found = ProcessApp::Unknown,
            }
        }
        found
    }

    /// Finds the desktop entry of `id` in the data directories, and the running applications
    /// whose processes run in the Flatpak sandbox or the systemd unit of `id`.
    ///
    /// A Flatpak application's connection to the accessibility bus is owned by its D-Bus proxy,
    /// which runs in the application's sandbox. Blocking filesystem and `/proc` reads run on
    /// the blocking pool, and parsed desktop entry names are cached.
    async fn identify_app_id(&self, id: &str) -> AppIdentity<App> {
        let names_fut = self.desktop_names.of(id);
        let apps_fut = async {
            let apps = self.apps().await.unwrap_or_default();
            let owners: Vec<Owner> = stream::iter(apps)
                .map(|app| async move {
                    let pid = self.bus.connection_pid(&app).await;
                    Owner { app, pid }
                })
                .buffer_unordered(IN_FLIGHT)
                .collect()
                .await;
            let owned_id = id.to_owned();
            tokio::task::spawn_blocking(move || {
                let mut matcher = AppIdMatcher::default();
                owners
                    .into_iter()
                    .filter(|owner| {
                        owner.pid.is_some_and(|pid| matcher.runs_app_id(pid, &owned_id))
                    })
                    .map(|owner| owner.app)
                    .collect()
            })
            .await
            .unwrap_or_default()
        };
        let (names, apps) = future::join(names_fut, apps_fut).await;
        AppIdentity { names, apps }
    }

    fn is_terminal_name(name: &str) -> bool {
        TERMINAL_APPS.iter().any(|terminal| terminal.eq_ignore_ascii_case(name))
    }

    /// Drops content changes from hidden documents that aren't pages, such as Firefox's
    /// preloaded New Tab page.
    async fn next(&mut self) -> Option<Event<Self>> {
        self.events.next(&self.bus, &self.profiles, &self.pause).await
    }

    fn pause(&self) {
        self.pause.pause();
    }

    fn resume(&self) {
        self.pause.resume();
    }

    async fn active_window(&self) -> Option<Object> {
        let roots = self.roots().await.ok()?;
        let windows = stream::iter(roots)
            .map(|root| async move { self.bus.children(&root).await.unwrap_or_default() })
            .buffer_unordered(IN_FLIGHT)
            .flat_map(stream::iter);
        self.active_among(windows).await
    }

    async fn active_window_of(&self, app: &App) -> Option<Object> {
        self.active_among(stream::iter(self.windows(app).await.ok()?)).await
    }

    async fn top_level(&self, window: Object) -> Object {
        let Ok(windows) = self.windows(window.app()).await else {
            return window;
        };
        if windows.contains(&window) {
            return window;
        }
        if let Some(ancestor) = walk_to_top_level(&window, &windows, &self.bus).await {
            return ancestor;
        }
        self.active_among(stream::iter(windows)).await.unwrap_or(window)
    }

    /// Menus, popup menus, tooltips, and unnamed frameless windows are [`WindowClass::Popup`].
    ///
    /// A window with the `notification` role is a [`WindowClass::NoticeWindow`] when the
    /// session bus is monitored, because the bus names the application that sent a
    /// notification, and the window belongs to the notification service.
    async fn window_class(&self, window: &Object) -> Result<WindowClass, Error> {
        Ok(match self.bus.role(window).await? {
            AtspiRole::MENU | AtspiRole::POPUP_MENU | AtspiRole::TOOL_TIP => WindowClass::Popup,
            AtspiRole::WINDOW => {
                if self.bus.name(window).await?.is_empty() {
                    WindowClass::Popup
                } else {
                    WindowClass::Regular
                }
            }
            AtspiRole::DIALOG | AtspiRole::ALERT => WindowClass::Dialog,
            AtspiRole::NOTIFICATION if self.events.watches_notices() => WindowClass::NoticeWindow,
            AtspiRole::NOTIFICATION => WindowClass::Notification,
            _ => WindowClass::Regular,
        })
    }

    async fn window_title(&self, window: &Object) -> Result<String, Error> {
        self.bus.name(window).await
    }

    async fn app_name(&self, app: &App) -> Result<String, Error> {
        // A toolkit can announce a window before the application's root object answers.
        let root = Object::root(app.clone());
        let mut attempts_left = quirks::APP_NAME_ATTEMPTS;
        loop {
            match self.bus.name(&root).await {
                Err(Error::Platform(_)) if attempts_left > 1 => {
                    attempts_left -= 1;
                    tokio::time::sleep(quirks::APP_NAME_RETRY_DELAY).await;
                }
                result => return result,
            }
        }
    }

    async fn read(
        &self,
        window: &Object,
        limits: Limits,
        private_windows: PrivateWindows,
    ) -> Result<Reading, Error> {
        Reader::new(&self.bus, limits, private_windows)
            .read(window, &self.profiles, &self.private_windows)
            .await
    }

    /// Lists the hidden documents of `window` that are pages a person can visit, outside other
    /// documents. In Firefox, these are the background tabs that have loaded.
    async fn hidden_documents(&self, window: &Object) -> Vec<Object> {
        stream::iter(self.outermost_documents(window).await)
            .map(|document| async move {
                let (state, url) = future::join(
                    self.bus.state(&document),
                    self.bus.document_url(&document, quirks::DOCUMENT_URL_ATTRIBUTES),
                )
                .await;
                let hidden = state.is_ok_and(|state| !state.is_showing());
                let page = url.is_some_and(|url| is_visitable(&url));
                (hidden && page).then_some(document)
            })
            .buffered(IN_FLIGHT)
            .filter_map(future::ready)
            .collect()
            .await
    }
}

impl Platform for AtSpi {
    /// The accessibility bus comes with at-spi2-core, and a session starts it at login.
    fn service_instructions() -> Option<&'static str> {
        Some("Install at-spi2-core, and log in again.")
    }

    fn missing_app_notes() -> MissingAppNotes {
        quirks::MISSING_APP_NOTES
    }

    fn session_variables() -> &'static [SessionVariable] {
        &quirks::SESSION_VARIABLES
    }
}

impl Inspect for AtSpi {
    /// Finds the browsers and Electron applications that stayed off the accessibility bus.
    ///
    /// Chromium decides at its start whether to join, and Firefox sometimes misses the moment
    /// at which toolkit accessibility turns on.
    async fn unready_apps(&self) -> Result<Vec<UnreadyApp>, Error> {
        let on_bus: Vec<u32> = stream::iter(self.roots().await?)
            .map(|root| async move { self.bus.connection_pid(root.app()).await })
            .buffer_unordered(IN_FLIGHT)
            .filter_map(future::ready)
            .collect()
            .await;
        let unready = tokio::task::spawn_blocking(move || {
            let processes: Vec<Process> = own_processes().collect();
            // A sandboxed application is on the bus through its D-Bus proxy, a process of its
            // own in the same Flatpak instance.
            let instances_on_bus: Vec<u64> =
                on_bus.iter().filter_map(|&pid| procs::flatpak_instance_of(pid)).collect();
            find_browsers(&processes)
                .into_iter()
                .filter(|browser| !on_bus.contains(&browser.pid))
                .filter_map(|browser| {
                    let sandbox = procs::sandbox_of(browser.pid);
                    let on_bus_via_proxy = matches!(
                        sandbox,
                        Sandbox::Flatpak { instance: Some(instance) }
                            if instances_on_bus.contains(&instance)
                    );
                    if on_bus_via_proxy {
                        return None;
                    }
                    Some(UnreadyApp {
                        name: browser.name,
                        pid: browser.pid,
                        remedy: match sandbox {
                            Sandbox::None => Remedy::Restart,
                            Sandbox::Flatpak { .. } => Remedy::RestartWithVariable,
                        },
                    })
                })
                .collect()
        })
        .await
        .unwrap_or_default();
        Ok(unready)
    }

    fn shows_only_prompts(&self, _: &App, name: &str) -> bool {
        quirks::shows_only_prompts(name)
    }

    async fn app_info(&self, app: &App) -> Result<AppInfo, Error> {
        let (name, profile, pid) = future::join3(
            self.app_name(app),
            self.profiles.profile(&self.bus, app, Waiter::Call),
            self.bus.connection_pid(app),
        )
        .await;
        Ok(AppInfo {
            name: name?,
            toolkit: profile.toolkit.named().map(|toolkit| toolkit.name.clone()),
            pid,
        })
    }

    async fn outline(&self, window: &Object, max_entries: usize) -> Result<Outline, Error> {
        outline::outline(&self.bus, window, max_entries).await
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use zbus::ObjectPath;

    use super::bus::{NULL_PATH, ROOT_PATH};
    use super::*;

    /// A parent lookup for [`walk_to_top_level`] that answers at once.
    struct FnParent<F>(F);

    impl<F> TopLevelParent for FnParent<F>
    where
        F: FnMut(&Object) -> Result<Object, Error> + Send,
    {
        fn parent(
            &mut self,
            object: &Object,
        ) -> impl Future<Output = Result<Object, Error>> + Send {
            std::future::ready((self.0)(object))
        }
    }

    fn obj(path: &str) -> Object {
        Object::new(App::new(":1.42"), ObjectPath::try_from(path).expect("valid path"))
    }

    #[rstest]
    #[tokio::test]
    async fn walk_to_top_level_finds_enclosing_listed_window() {
        let win = obj("/w/1");
        let panel = obj("/w/1/panel");
        let button = obj("/w/1/panel/btn");
        let windows = [obj("/w/other"), win.clone()];
        let parents = FnParent(|current: &Object| match current.path() {
            "/w/1/panel/btn" => Ok(panel.clone()),
            "/w/1/panel" => Ok(win.clone()),
            other => panic!("unexpected lookup for {other}"),
        });

        let found = walk_to_top_level(&button, &windows, parents).await;
        assert_eq!(found, Some(win));
    }

    #[rstest]
    #[case::direct_null_parent(NULL_PATH)]
    #[case::direct_root_parent(ROOT_PATH)]
    #[tokio::test]
    async fn walk_to_top_level_returns_none_for_detached_or_unlisted_objects(
        #[case] top_parent: &str,
    ) {
        let detached = obj("/atk/empty");
        let windows = [obj("/w/1")];
        let parent = obj(top_parent);
        let parents = FnParent(|_: &Object| Ok(parent.clone()));

        let found = walk_to_top_level(&detached, &windows, parents).await;
        assert_eq!(found, None);
    }

    #[rstest]
    #[tokio::test]
    async fn walk_to_top_level_returns_none_for_unlisted_ancestor_chain() {
        let child = obj("/unlisted/child");
        let unlisted_frame = obj("/unlisted/frame");
        let root = obj(ROOT_PATH);
        let windows = [obj("/w/1")];
        let parents = FnParent(|current: &Object| match current.path() {
            "/unlisted/child" => Ok(unlisted_frame.clone()),
            "/unlisted/frame" => Ok(root.clone()),
            other => panic!("unexpected lookup for {other}"),
        });

        let found = walk_to_top_level(&child, &windows, parents).await;
        assert_eq!(found, None);
    }

    #[rstest]
    #[case::root(ROOT_PATH)]
    #[case::null(NULL_PATH)]
    #[tokio::test]
    async fn walk_to_top_level_rejects_above_window_start(#[case] start_path: &str) {
        let start = obj(start_path);
        let windows = [obj("/w/1")];
        let parents = FnParent(|_: &Object| panic!("must not query parent"));
        let found = walk_to_top_level(&start, &windows, parents).await;
        assert_eq!(found, None);
    }

    #[rstest]
    #[case::self_cycle(&[("/a", "/a")])]
    #[case::two_node_cycle(&[("/a", "/b"), ("/b", "/a")])]
    #[tokio::test]
    async fn walk_to_top_level_stops_on_cycles(#[case] edges: &[(&str, &str)]) {
        let start = obj("/a");
        let windows = [obj("/w/1")];
        let parents = FnParent(|current: &Object| {
            let next = edges
                .iter()
                .find(|&&(from, _)| from == current.path())
                .map(|&(_, to)| obj(to))
                .expect("edge defined");
            Ok(next)
        });
        let found = walk_to_top_level(&start, &windows, parents).await;
        assert_eq!(found, None);
    }

    #[rstest]
    #[tokio::test]
    async fn walk_to_top_level_returns_none_on_parent_error() {
        let start = obj("/a");
        let windows = [obj("/w/1")];
        let parents = FnParent(|_: &Object| Err(Error::NoAnswer));
        let found = walk_to_top_level(&start, &windows, parents).await;
        assert_eq!(found, None);
    }

    #[rstest]
    #[case::at_limit(ancestors::MAX_DEPTH, true)]
    #[case::past_limit(ancestors::MAX_DEPTH + 1, false)]
    #[tokio::test]
    async fn walk_to_top_level_enforces_max_steps(
        #[case] hops_to_window: usize,
        #[case] should_find: bool,
    ) {
        let start = obj("/n/0");
        let win = obj(&format!("/n/{hops_to_window}"));
        let windows = [win.clone()];
        let parents = FnParent(|current: &Object| {
            let index: usize = current
                .path()
                .strip_prefix("/n/")
                .expect("test path")
                .parse()
                .expect("numeric index");
            Ok(obj(&format!("/n/{}", index + 1)))
        });

        let found = walk_to_top_level(&start, &windows, parents).await;
        assert_eq!(found, should_find.then_some(win));
    }
}
