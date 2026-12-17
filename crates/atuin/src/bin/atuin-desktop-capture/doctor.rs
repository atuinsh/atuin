//! The `doctor` command: shows what each running application exposes.

use std::fmt;
use std::time::{Duration, Instant};

use atuin_common::string::StrExt as _;
use atuin_desktop_capture::{AppInfo, Error, Inspect, Limits, PrivateWindows, Purpose, render};
use tracing::warn;

use crate::access::connect;
use crate::session::{self, Woken};

/// How many elements an outline lists before it stops.
const OUTLINE_LINES: usize = 4000;

/// Which helper command is printing the exposure report, which controls the trailing hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportCaller {
    Doctor,
    Apps,
}

/// Prints the role tree of the windows of the application named `outline`, or else a table
/// of what each running application exposes.
///
/// The hints show commands that start with `command`. For example, `atuin desktop-capture
/// apps`.
///
/// # Errors
///
/// Fails without the permission to use the accessibility API, and when listing the
/// applications fails.
pub async fn run(outline: Option<&str>, command: &str) -> eyre::Result<()> {
    let backend = connect(Purpose::Inspect).await?;
    let woken =
        session::wake_apps(&backend, "Waiting for applications to expose their content…").await;
    if let Some(app) = outline {
        return print_outline(&backend, app, &mut std::io::stdout()).await;
    }
    report(&backend, woken, command, ReportCaller::Doctor).await?;
    session::print_hiding_variables("");
    Ok(())
}

/// Prints the role tree of the windows of the application named `wanted`, without any text.
async fn print_outline<B: Inspect>(
    backend: &B,
    wanted: &str,
    out: &mut impl std::io::Write,
) -> eyre::Result<()> {
    let mut matched = false;
    for app in &backend.apps().await? {
        if !backend.app_name(app).await.is_ok_and(|name| name.eq_ignoring_case(wanted)) {
            continue;
        }
        matched = true;
        for window in backend.windows(app).await.unwrap_or_default() {
            match backend.outline(&window, OUTLINE_LINES).await {
                Ok(outline) => write!(out, "{outline}")?,
                Err(error) => {
                    warn!(%error, app = wanted, "could not read a window's outline");
                }
            }
        }
    }
    if !matched {
        writeln!(out, "No running application matches {wanted:?}.")?;
    }
    Ok(())
}

/// An application whose windows hold readable content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadableApp {
    pub name: String,
    /// Whether the application shows nothing but the system's prompts.
    pub shows_only_prompts: bool,
}

/// Prints a table of what each running application of `backend` exposes, and returns the
/// applications whose windows hold readable content.
///
/// `woken` tells whether the applications were just asked to expose their content. The result
/// leaves out the applications that desktop capture never follows, such as terminals. The hints
/// show commands that start with `command` and depend on `caller`.
///
/// # Errors
///
/// Fails when listing the applications fails.
pub async fn report<B: Inspect>(
    backend: &B,
    woken: Woken,
    command: &str,
    caller: ReportCaller,
) -> eyre::Result<Vec<ReadableApp>> {
    report_to(backend, woken, command, caller, &mut std::io::stdout()).await
}

/// Writes the exposure table and trailing hints for `backend` to `out`, returning the readable
/// applications in scan order without duplicates.
async fn report_to<B: Inspect>(
    backend: &B,
    woken: Woken,
    command: &str,
    caller: ReportCaller,
    out: &mut impl std::io::Write,
) -> eyre::Result<Vec<ReadableApp>> {
    let limits = Limits {
        budget: Duration::from_secs(3),
        ..Limits::default()
    };
    writeln!(
        out,
        "{:<16} {:<10} {:>7} {:>7} {:>8} {:>8}",
        "app", "toolkit", "windows", "nodes", "bytes", "ms"
    )?;
    let mut readable: Vec<ReadableApp> = Vec::new();
    for app in &backend.apps().await? {
        let exposure = Exposure::measure(backend, app, limits).await;
        writeln!(out, "{exposure}")?;
        if let Some(name) = exposure.into_readable_name()
            && !backend.is_terminal(app, &name)
            && !backend.is_left_out(app)
            && !readable.iter().any(|known| known.name.eq_ignoring_case(&name))
        {
            readable.push(ReadableApp {
                shows_only_prompts: backend.shows_only_prompts(app, &name),
                name,
            });
        }
    }
    write_hints::<B>(woken, command, caller, out)?;
    Ok(readable)
}

/// What one application exposes in its windows, which prints as a row of the table.
struct Exposure {
    identity: Identity,
    windows: usize,
    nodes: usize,
    bytes: usize,
    elapsed: Duration,
}

/// The name of an application, or the handle that stands in for an unknown name.
enum Identity {
    Known(AppInfo),
    Unknown {
        handle: String,
        error: Error,
    },
}

impl Exposure {
    /// Reads every window of `app` within `limits`.
    async fn measure<B: Inspect>(backend: &B, app: &B::App, limits: Limits) -> Self {
        let identity = match backend.app_info(app).await {
            Ok(info) => Identity::Known(info),
            Err(error) => Identity::Unknown {
                handle: format!("{app:?}"),
                error,
            },
        };
        let windows = backend.windows(app).await.unwrap_or_default();
        let started = Instant::now();
        let mut nodes = 0;
        let mut bytes = 0;
        for window in &windows {
            if let Ok(reading) = backend.read(window, limits, PrivateWindows::Exclude).await {
                nodes += reading.stats.nodes;
                bytes += render(&reading.root, usize::MAX).text.len();
            }
        }
        Self {
            identity,
            windows: windows.len(),
            nodes,
            bytes,
            elapsed: started.elapsed(),
        }
    }

    /// The name of the application, when the name is known and the windows hold readable
    /// content.
    fn into_readable_name(self) -> Option<String> {
        match self.identity {
            Identity::Known(info) if self.bytes > 0 => Some(info.name),
            _ => None,
        }
    }
}

impl fmt::Display for Exposure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            windows,
            nodes,
            bytes,
            ..
        } = self;
        let (name, toolkit) = match &self.identity {
            Identity::Known(info) => (info.name.as_str(), info.toolkit.as_deref()),
            Identity::Unknown { handle, .. } => (handle.as_str(), None),
        };
        let toolkit = toolkit.unwrap_or("-");
        let ms = self.elapsed.as_secs_f64() * 1e3;
        write!(f, "{name:<16.16} {toolkit:<10.10} {windows:>7} {nodes:>7} {bytes:>8} {ms:>8.1}")?;
        // The error of an unknown name follows on its own line.
        if let Identity::Unknown { error, .. } = &self.identity {
            write!(f, "\n  ↳ the name is unknown: {error}")?;
        }
        Ok(())
    }
}

/// Writes how to read the table, and what to do about the applications that are missing.
fn write_hints<B: Inspect>(
    woken: Woken,
    command: &str,
    caller: ReportCaller,
    out: &mut impl std::io::Write,
) -> std::io::Result<()> {
    writeln!(
        out,
        "\nAn application that has windows and 0 bytes doesn't expose readable content."
    )?;
    writeln!(
        out,
        "`{command} doctor --outline <app>` shows the structure that an application exposes."
    )?;
    let notes = B::missing_app_notes();
    if let Some(note) = notes.started_early {
        session::write_paragraph(out, "", note)?;
        if caller == ReportCaller::Doctor {
            writeln!(out, "`{command} apps` names the ones that need a restart.")?;
        }
    }
    if let Some(note) = notes.just_woken
        && woken == Woken::Asked
    {
        writeln!(out)?;
        session::write_paragraph(out, "", note)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use atuin_desktop_capture::{
        Backend, Completeness, Event, Loading, MissingAppNotes, Node, Outline, OutlineEntry,
        Platform, ReadStats, Reading, Role, UnreadyApp, WindowClass, WindowKind,
    };
    use rstest::rstest;

    use super::*;

    /// A window of a [`FakeDesktop`].
    struct FakeWindow {
        app: &'static str,
        name: &'static str,
        /// The window's text. A window without text can't be read.
        text: Option<&'static str>,
    }

    const fn window(
        app: &'static str,
        name: &'static str,
        text: Option<&'static str>,
    ) -> FakeWindow {
        FakeWindow { app, name, text }
    }

    /// A desktop that shows `windows`, in which the application `Terminal` is a terminal,
    /// `HiddenApp` is left out, `PromptApp` shows only prompts, and a window named `broken`
    /// can't be outlined.
    struct FakeDesktop {
        windows: Vec<FakeWindow>,
    }

    impl FakeDesktop {
        fn window(&self, name: &str) -> Option<&FakeWindow> {
            self.windows.iter().find(|window| window.name == name)
        }
    }

    impl Platform for FakeDesktop {
        fn missing_app_notes() -> MissingAppNotes {
            MissingAppNotes {
                started_early: Some("Apps that started early may need a restart."),
                just_woken: Some("Apps were just woken."),
            }
        }
    }

    #[expect(clippy::unused_async_trait_impl, reason = "the fake desktop answers at once")]
    impl Backend for FakeDesktop {
        type App = &'static str;
        type Window = &'static str;

        async fn connect(_purpose: Purpose) -> Result<Self, Error> {
            Err(Error::Unsupported)
        }

        async fn next(&mut self) -> Option<Event<Self>> {
            None
        }

        async fn wake_apps(&self) -> Option<Duration> {
            None
        }

        async fn apps(&self) -> Result<Vec<Self::App>, Error> {
            let mut apps: Vec<_> = self.windows.iter().map(|window| window.app).collect();
            apps.dedup();
            Ok(apps)
        }

        async fn windows(&self, app: &Self::App) -> Result<Vec<Self::Window>, Error> {
            Ok(self.windows.iter().filter(|window| window.app == *app).map(|w| w.name).collect())
        }

        fn app_of(&self, window: &Self::Window) -> Self::App {
            self.window(window).map_or("", |window| window.app)
        }

        fn is_terminal_name(name: &str) -> bool {
            name == "Terminal"
        }

        fn is_left_out(&self, app: &Self::App) -> bool {
            *app == "HiddenApp"
        }

        async fn active_window(&self) -> Option<Self::Window> {
            None
        }

        async fn active_window_of(&self, _app: &Self::App) -> Option<Self::Window> {
            None
        }

        async fn top_level(&self, window: Self::Window) -> Self::Window {
            window
        }

        async fn app_name(&self, app: &Self::App) -> Result<String, Error> {
            Ok((*app).to_owned())
        }

        async fn window_class(&self, _window: &Self::Window) -> Result<WindowClass, Error> {
            Err(Error::NoAnswer)
        }

        async fn window_title(&self, _window: &Self::Window) -> Result<String, Error> {
            Err(Error::NoAnswer)
        }

        async fn read(
            &self,
            window: &Self::Window,
            _limits: Limits,
            _private: PrivateWindows,
        ) -> Result<Reading, Error> {
            let text = self.window(window).and_then(|window| window.text).ok_or(Error::NoAnswer)?;
            let mut root = Node::default();
            root.role = Role::Paragraph;
            root.text = Some(text.to_owned());
            Ok(Reading {
                root,
                kind: WindowKind::Other,
                loading: Loading::Finished,
                url: None,
                stats: ReadStats {
                    nodes: 1,
                    completeness: Completeness::Complete,
                    unknown_roles: 0,
                },
            })
        }
    }

    #[expect(clippy::unused_async_trait_impl, reason = "the fake desktop answers at once")]
    impl Inspect for FakeDesktop {
        async fn unready_apps(&self) -> Result<Vec<UnreadyApp>, Error> {
            Ok(Vec::new())
        }

        fn shows_only_prompts(&self, _app: &Self::App, name: &str) -> bool {
            name == "PromptApp"
        }

        async fn app_info(&self, app: &Self::App) -> Result<AppInfo, Error> {
            Ok(AppInfo {
                name: (*app).to_owned(),
                toolkit: None,
                pid: None,
            })
        }

        async fn outline(
            &self,
            window: &Self::Window,
            _max_entries: usize,
        ) -> Result<Outline, Error> {
            if *window == "broken" {
                return Err(Error::NoAnswer);
            }
            Ok(Outline {
                entries: vec![OutlineEntry {
                    depth: 0,
                    native_role: (*window).to_owned(),
                    role: Role::Window,
                    characters: None,
                    frame: None,
                    children: 0,
                    skipped: None,
                }],
                completeness: Completeness::Complete,
            })
        }
    }

    #[rstest]
    #[tokio::test]
    async fn print_outline_continues_past_unreadable_windows_and_matches_unicode_case() {
        let backend = FakeDesktop {
            windows: vec![window("Übersicht", "broken", None), window("Übersicht", "good", None)],
        };
        let mut out = Vec::new();

        print_outline(&backend, "übersicht", &mut out).await.unwrap();

        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("good"), "{text}");
        assert!(!text.contains("broken"), "{text}");
    }

    #[rstest]
    #[tokio::test]
    async fn print_outline_reports_when_no_app_matches() {
        let backend = FakeDesktop {
            windows: vec![window("Firefox", "w1", None)],
        };
        let mut out = Vec::new();

        print_outline(&backend, "Kate", &mut out).await.unwrap();

        assert_eq!(String::from_utf8(out).unwrap(), "No running application matches \"Kate\".\n");
    }

    #[rstest]
    #[case::doctor_shows_apps_hint_and_just_woken(ReportCaller::Doctor, Woken::Asked, true, true)]
    #[case::apps_omits_apps_hint_and_just_woken(ReportCaller::Apps, Woken::NoneAsked, false, false)]
    #[tokio::test]
    async fn report_deduplicates_unicode_case_and_formats_caller_hints(
        #[case] caller: ReportCaller,
        #[case] woken: Woken,
        #[case] shows_apps_hint: bool,
        #[case] shows_woken_note: bool,
    ) {
        let backend = FakeDesktop {
            windows: vec![
                window("Übersicht", "w-upper", Some("hello")),
                window("übersicht", "w-lower", Some("world")),
                window("Terminal", "w-term", Some("shell")),
                window("HiddenApp", "w-hidden", Some("secret")),
                window("EmptyApp", "w-empty", None),
                window("PromptApp", "w-prompt", Some("dialog")),
            ],
        };

        let mut out = Vec::new();
        let readable =
            report_to(&backend, woken, "atuin desktop-capture", caller, &mut out).await.unwrap();

        assert_eq!(readable, vec![
            ReadableApp {
                name: "Übersicht".to_owned(),
                shows_only_prompts: false,
            },
            ReadableApp {
                name: "PromptApp".to_owned(),
                shows_only_prompts: true,
            },
        ]);

        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Apps that started early may need a restart."), "{text}");
        assert_eq!(
            text.contains("`atuin desktop-capture apps` names the ones that need a restart."),
            shows_apps_hint,
            "{text}"
        );
        assert_eq!(text.contains("Apps were just woken."), shows_woken_note, "{text}");
    }
}
