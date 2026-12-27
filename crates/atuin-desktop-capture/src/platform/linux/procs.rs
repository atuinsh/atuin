//! Finds running browsers and Electron applications through `/proc`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

pub struct Process {
    pid: u32,
    parent: u32,
    exe: PathBuf,
    is_helper: bool,
}

/// The sandbox that a process runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandbox {
    None,
    /// Flatpak puts `/.flatpak-info` into the root of every sandbox. Its D-Bus proxy keeps the
    /// application from reading whether an accessibility client is connected.
    Flatpak {
        /// The instance that the sandbox belongs to. The application and the D-Bus proxy that
        /// speaks for it on the bus run in two sandboxes of the same instance.
        instance: Option<u64>,
    },
}

/// Lists the processes of the current user.
///
/// Reusable scratch buffers keep `/proc` scanning from retaining command lines or reallocating
/// intermediate strings. Flatpak sandbox metadata is queried lazily via [`sandbox_of`].
pub fn own_processes() -> impl Iterator<Item = Process> {
    let own_uid = std::fs::metadata("/proc/self").map(|m| m.uid()).ok();
    let mut path = PathBuf::with_capacity(64);
    let mut cmdline = Vec::with_capacity(256);
    let mut stat = String::with_capacity(256);
    std::fs::read_dir("/proc").into_iter().flatten().filter_map(move |entry| {
        let entry = entry.ok()?;
        let file_name = entry.file_name();
        let pid: u32 = file_name.to_str()?.parse().ok()?;
        path.as_mut_os_string().clear();
        path.as_mut_os_string().push("/proc");
        path.push(&file_name);
        if Some(std::fs::metadata(&path).ok()?.uid()) != own_uid {
            return None;
        }
        path.push("exe");
        let exe = std::fs::read_link(&path).ok()?;
        path.set_file_name("cmdline");
        read_bytes_into(&path, &mut cmdline).ok()?;
        let is_helper = is_helper_cmdline(&cmdline);
        path.set_file_name("stat");
        read_string_into(&path, &mut stat).ok()?;
        let parent = parent_of(&stat)?;
        Some(Process {
            pid,
            parent,
            exe,
            is_helper,
        })
    })
}

/// Reads the sandbox that `pid` runs in by inspecting `/proc/<pid>/root/.flatpak-info`.
pub fn sandbox_of(pid: u32) -> Sandbox {
    let mut path = String::with_capacity(48);
    write_proc_path(&mut path, pid, "root/.flatpak-info");
    match std::fs::read_to_string(&path) {
        Ok(info) => Sandbox::Flatpak {
            instance: flatpak_instance(&info),
        },
        Err(_) => Sandbox::None,
    }
}

/// The Flatpak instance id that `pid` runs in, when `pid` runs in a Flatpak sandbox that names
/// an instance.
pub fn flatpak_instance_of(pid: u32) -> Option<u64> {
    match sandbox_of(pid) {
        Sandbox::Flatpak { instance } => instance,
        Sandbox::None => None,
    }
}

/// The two paths of a file beside the executable of a process.
pub struct BesideExe {
    /// The path through `/proc/<pid>/root`, which is the process's own view of the file system.
    pub own_view: PathBuf,
    /// The path in the helper's view of the file system.
    pub host_view: PathBuf,
}

/// The paths of the file `name` beside the executable of the process `pid`.
///
/// Returns `None` when the executable link can't be read.
pub fn beside_exe(pid: u32, name: &str) -> Option<BesideExe> {
    let mut path = String::with_capacity(32);
    write_proc_path(&mut path, pid, "exe");
    let mut host_view = std::fs::read_link(&path).ok()?;
    host_view.set_file_name(name);
    let relative = host_view.strip_prefix("/").ok()?;
    path.truncate(path.len() - "exe".len());
    path.push_str("root");
    let mut own_view = PathBuf::from(path);
    own_view.push(relative);
    Some(BesideExe {
        own_view,
        host_view,
    })
}

/// Reusable scratch buffers for checking whether processes run a given application id.
#[derive(Default)]
pub struct AppIdMatcher {
    path: String,
    contents: String,
}

impl AppIdMatcher {
    /// Whether the process `pid` runs the application whose app id is `id`.
    ///
    /// A Flatpak sandbox names its application in `/.flatpak-info`. Desktops start other
    /// applications in a systemd unit that they name after the application's desktop entry,
    /// such as `app-gnome-org.gnome.Nautilus-1234.scope`.
    pub fn runs_app_id(&mut self, pid: u32, id: &str) -> bool {
        write_proc_path(&mut self.path, pid, "root/.flatpak-info");
        if read_string_into(Path::new(&self.path), &mut self.contents).is_ok() {
            return flatpak_app(&self.contents) == Some(id);
        }
        write_proc_path(&mut self.path, pid, "cgroup");
        read_string_into(Path::new(&self.path), &mut self.contents).is_ok()
            && cgroup_runs_app_id(&self.contents, id)
    }
}

/// Reads the bytes of `path` into `buf`, reusing its allocation.
fn read_bytes_into(path: &Path, buf: &mut Vec<u8>) -> std::io::Result<()> {
    buf.clear();
    std::fs::File::open(path)?.read_to_end(buf)?;
    Ok(())
}

/// Reads the UTF-8 contents of `path` into `buf`, reusing its allocation.
fn read_string_into(path: &Path, buf: &mut String) -> std::io::Result<()> {
    buf.clear();
    std::fs::File::open(path)?.read_to_string(buf)?;
    Ok(())
}

/// Formats `/proc/<pid>/<suffix>` into `buf`, reusing its allocation.
fn write_proc_path(buf: &mut String, pid: u32, suffix: &str) {
    buf.clear();
    let _ = write!(buf, "/proc/{pid}/{suffix}");
}

/// Reads the instance id from the contents of `/.flatpak-info`.
fn flatpak_instance(info: &str) -> Option<u64> {
    info.lines().find_map(|line| line.strip_prefix("instance-id=")?.trim().parse().ok())
}

/// Reads the app id of the application from the contents of `/.flatpak-info`.
fn flatpak_app(info: &str) -> Option<&str> {
    let mut in_application = false;
    for line in info.lines() {
        if line.starts_with('[') {
            in_application = line == "[Application]";
        } else if in_application && let Some(name) = line.strip_prefix("name=") {
            return Some(name.trim());
        }
    }
    None
}

/// Whether any cgroup path component in `cgroups` belongs to a systemd unit for `id`.
///
/// Each `/proc/<pid>/cgroup` line has the form `id:controllers:path`. Checking every
/// `/`-separated component of `path` handles processes that live in a sub-cgroup inside their
/// application's scope, such as Flatpak's `/app` sub-cgroup, and preserves colons inside unit
/// names such as `app-dbus-:1.2-org.gnome.Nautilus@0.service`.
fn cgroup_runs_app_id(cgroups: &str, id: &str) -> bool {
    cgroups.lines().any(|line| {
        let Some(path) = line.splitn(3, ':').nth(2) else {
            return false;
        };
        path.split('/').any(|component| unit_runs_app_id(component, id))
    })
}

/// Whether the systemd unit `unit` runs the application whose app id is `id`.
///
/// systemd's convention names an application's unit `app-[<launcher>-]<id>-<random>.scope`
/// or `app-[<launcher>-]<id>[@<random>].service`, with each `-` of the id escaped as `\x2d`.
fn unit_runs_app_id(unit: &str, id: &str) -> bool {
    if id.is_empty() {
        return false;
    }
    let Some(rest) = unit.strip_prefix("app-") else {
        return false;
    };
    let body = if let Some(scope) = rest.strip_suffix(".scope") {
        let Some((before_random, _)) = scope.rsplit_once('-') else {
            return false;
        };
        before_random
    } else if let Some(service) = rest.strip_suffix(".service") {
        service.split_once('@').map_or(service, |(before_at, _)| before_at)
    } else {
        return false;
    };
    // Every `-` inside the application id is escaped as `\x2d`, so the last `-`-separated
    // segment of `body` is the application id itself, after any `<launcher>-` prefix.
    let unit_id = body.rsplit_once('-').map_or(body, |(_, app_id)| app_id);
    unit_id_matches(unit_id, id)
}

/// Whether the escaped application id segment `unit_id` from a systemd unit name matches `id`,
/// where each `-` in `id` is escaped as `\x2d`.
fn unit_id_matches(unit_id: &str, id: &str) -> bool {
    let mut rest = unit_id;
    for (i, part) in id.split('-').enumerate() {
        if i > 0 {
            let Some(after_escape) = rest.strip_prefix("\\x2d") else {
                return false;
            };
            rest = after_escape;
        }
        let Some(after_part) = rest.strip_prefix(part) else {
            return false;
        };
        rest = after_part;
    }
    rest.is_empty()
}

/// Reads the parent's pid from the contents of `/proc/<pid>/stat`.
///
/// The command name in parentheses can hold spaces and parentheses, so the fields count from
/// the last `)`.
fn parent_of(stat: &str) -> Option<u32> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// Whether a NUL-separated `/proc/<pid>/cmdline` buffer carries a browser helper argument.
///
/// Chromium and Electron pass a helper a `--type=` argument, and Gecko passes a helper
/// `-contentproc`. Matching NUL-delimited `argv[1..]` avoids false matches on the executable
/// name or arbitrary substrings inside another argument.
fn is_helper_cmdline(cmdline: &[u8]) -> bool {
    cmdline
        .split(|&byte| byte == 0)
        .skip(1)
        .any(|arg| arg.starts_with(b"--type=") || arg == b"-contentproc")
}

/// The main process of a browser or an Electron application.
#[derive(Debug, PartialEq, Eq)]
pub struct Browser {
    pub pid: u32,
    pub name: String,
}

/// How many parents a walk up the process tree passes at most.
const MAX_ANCESTORS: usize = 64;

/// Finds the main process of every browser and Electron application.
///
/// A main process is recognized by its helper processes, which run the same executable below
/// the main process. A launcher that wraps an application can also look like a main process
/// because some copies of the launcher run the helpers and so carry the helpers' arguments.
/// For example, Flatpak's `bwrap` does this. When one candidate process runs inside another,
/// only the inner one is returned.
pub fn find_browsers(processes: &[Process]) -> Vec<Browser> {
    let by_pid: HashMap<u32, &Process> =
        processes.iter().map(|process| (process.pid, process)).collect();

    let mut candidates: HashSet<u32> = HashSet::new();
    for process in processes {
        if !process.is_helper {
            continue;
        }
        let mut current = process.parent;
        for _ in 0..MAX_ANCESTORS {
            let Some(&ancestor) = by_pid.get(&current) else {
                break;
            };
            if !ancestor.is_helper && ancestor.exe == process.exe {
                candidates.insert(ancestor.pid);
            }
            if ancestor.parent == ancestor.pid {
                break;
            }
            current = ancestor.parent;
        }
    }

    let mut outer_launchers: HashSet<u32> = HashSet::new();
    for &pid in &candidates {
        let mut current = by_pid[&pid].parent;
        for _ in 0..MAX_ANCESTORS {
            let Some(&ancestor) = by_pid.get(&current) else {
                break;
            };
            if ancestor.pid == pid {
                break;
            }
            if candidates.contains(&ancestor.pid) {
                outer_launchers.insert(ancestor.pid);
            }
            if ancestor.parent == ancestor.pid {
                break;
            }
            current = ancestor.parent;
        }
    }

    processes
        .iter()
        .filter(|process| {
            candidates.contains(&process.pid) && !outer_launchers.contains(&process.pid)
        })
        .filter_map(|process| {
            Some(Browser {
                pid: process.pid,
                name: process.exe.file_name()?.to_str()?.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::flatpak(
        "app-flatpak-md.obsidian.Obsidian-4165938694.scope",
        "md.obsidian.Obsidian",
        true
    )]
    #[case::gnome("app-gnome-org.gnome.Nautilus-1234.scope", "org.gnome.Nautilus", true)]
    #[case::kde_service("app-org.kde.dolphin@0a1b2c.service", "org.kde.dolphin", true)]
    #[case::plain_service("app-org.kde.dolphin.service", "org.kde.dolphin", true)]
    #[case::escaped_hyphen("app-gnome-org.example.my\\x2dapp-77.scope", "org.example.my-app", true)]
    #[case::longer_id("app-gnome-org.gnome.Nautilus.Preview-1.scope", "org.gnome.Nautilus", false)]
    #[case::id_inside_another("app-gnome-xorg.gnome.Nautilus-1.scope", "org.gnome.Nautilus", false)]
    #[case::not_an_app("session-2.scope", "org.gnome.Nautilus", false)]
    #[case::other_app("app-gnome-org.gnome.Calculator-9.scope", "org.gnome.Nautilus", false)]
    #[case::launcher_gnome("app-gnome-org.gnome.Terminal-1234.scope", "gnome", false)]
    #[case::launcher_flatpak("app-flatpak-com.slack.Slack-4165938694.scope", "flatpak", false)]
    #[case::random_suffix("app-gnome-org.gnome.Terminal-1234.scope", "1234", false)]
    #[case::non_dotted_app("app-gnome-kitty-1234.scope", "kitty", true)]
    #[case::non_dotted_escaped_hyphen(
        "app-gnome-signal\\x2ddesktop-1234.scope",
        "signal-desktop",
        true
    )]
    #[case::launcher_service("app-gnome-org.gnome.Terminal@autostart.service", "gnome", false)]
    #[case::app_in_launcher_service(
        "app-gnome-org.gnome.Terminal@autostart.service",
        "org.gnome.Terminal",
        true
    )]
    #[case::scope_without_launcher("app-org.gnome.Terminal-1234.scope", "org.gnome.Terminal", true)]
    #[case::service_instance_suffix(
        "app-gnome-org.gnome.Terminal@autostart.service",
        "autostart",
        false
    )]
    #[case::empty_id("app-gnome-org.gnome.Terminal-1234.scope", "", false)]
    fn units_run_the_app_ids_that_they_name(
        #[case] unit: &str,
        #[case] id: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(unit_runs_app_id(unit, id), expected);
    }

    #[rstest]
    #[case::top_level_scope(
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-org.gnome.\
         Nautilus-1234.scope\n",
        "org.gnome.Nautilus",
        true
    )]
    #[case::flatpak_sub_cgroup(
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-org.mozilla.\
         firefox-1234.scope/app\n",
        "org.mozilla.firefox",
        true
    )]
    #[case::vte_sub_cgroup(
        "0::/user.slice/app-gnome-org.gnome.Terminal-99.scope/vte-spawn-abc.scope\n",
        "org.gnome.Terminal",
        true
    )]
    #[case::cgroup_v1_named_controller(
        "12:pids:/user.slice/app-org.kde.dolphin@1.service/sub\n",
        "org.kde.dolphin",
        true
    )]
    #[case::dbus_activated_unit_with_colon(
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-dbus-:1.2-org.gnome.\
         Nautilus@0.service\n",
        "org.gnome.Nautilus",
        true
    )]
    #[case::malformed_single_colon(
        "0:app-gnome-org.gnome.Nautilus-1234.scope\n",
        "org.gnome.Nautilus",
        false
    )]
    #[case::other_app(
        "0::/user.slice/app-gnome-org.gnome.Calculator-1.scope/app\n",
        "org.gnome.Nautilus",
        false
    )]
    fn cgroup_matches_any_path_component(
        #[case] cgroups: &str,
        #[case] id: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(cgroup_runs_app_id(cgroups, id), expected);
    }

    #[rstest]
    #[case::chromium_renderer(&["chromium", "--type=renderer"], true)]
    #[case::gecko_contentproc(&["firefox-esr", "-contentproc", "tab"], true)]
    #[case::empty(&[], false)]
    #[case::only_argv0_with_flag(&["--type=renderer"], false)]
    #[case::only_argv0_contentproc(&["-contentproc"], false)]
    #[case::substring_in_url(&["chromium", "https://example.com/?x=--type=renderer"], false)]
    #[case::prefixed_contentproc(&["tool", "--foo-contentproc"], false)]
    #[case::suffixed_contentproc(&["tool", "-contentproc-extra"], false)]
    fn helper_cmdline_matches_only_exact_argv_flags(#[case] args: &[&str], #[case] expected: bool) {
        let mut cmdline = args.join("\0").into_bytes();
        if !cmdline.is_empty() {
            cmdline.push(0);
        }
        assert_eq!(is_helper_cmdline(&cmdline), expected);
    }

    #[rstest]
    fn flatpak_info_names_its_application() {
        let info = "[Application]\nname=md.obsidian.Obsidian\nruntime=runtime/x\n\n[Instance]\\
                    nname=other\ninstance-id=4165938694\n";
        assert_eq!(flatpak_app(info), Some("md.obsidian.Obsidian"));
        assert_eq!(flatpak_app("[Instance]\nname=other\n"), None);
    }

    fn process(pid: u32, parent: u32, exe: &str, args: &[&str]) -> Process {
        let cmdline = args.join("\0").into_bytes();
        Process {
            pid,
            parent,
            exe: exe.into(),
            is_helper: is_helper_cmdline(&cmdline),
        }
    }

    fn found(pid: u32, name: &str) -> Browser {
        Browser {
            pid,
            name: name.to_owned(),
        }
    }

    #[rstest]
    fn main_processes_are_found_and_helpers_are_skipped() {
        let processes = [
            process(1, 0, "/usr/lib/firefox-esr/firefox-esr", &["firefox-esr"]),
            process(2, 1, "/usr/lib/firefox-esr/firefox-esr", &[
                "firefox-esr",
                "-contentproc",
                "tab",
            ]),
            process(3, 0, "/usr/lib/chromium/chromium", &["chromium", "--no-first-run"]),
            process(4, 3, "/usr/lib/chromium/chromium", &["chromium", "--type=renderer"]),
            process(5, 0, "/opt/code/code", &["code", "--no-sandbox"]),
            process(6, 5, "/opt/code/code", &["code", "--type=zygote"]),
            process(7, 0, "/usr/bin/gedit", &["gedit", "notes.txt"]),
            process(8, 0, "/usr/lib/librewolf/librewolf", &["librewolf"]),
            process(9, 8, "/usr/lib/librewolf/librewolf", &["librewolf", "-contentproc", "tab"]),
            // A program that is named like Firefox but doesn't run helpers.
            process(10, 0, "/usr/bin/firefox-sync-tool", &["firefox-sync-tool"]),
        ];
        assert_eq!(find_browsers(&processes), [
            found(1, "firefox-esr"),
            found(3, "chromium"),
            found(5, "code"),
            found(8, "librewolf"),
        ]);
    }

    /// The process tree of Obsidian 1.15 from Flathub, as `flatpak run` started it.
    #[rstest]
    fn the_application_in_a_sandbox_is_found_without_its_launchers() {
        let processes = [
            process(111, 55, "/usr/bin/bwrap", &["bwrap", "--args", "73", "--", "obsidian.sh"]),
            process(145, 1, "/usr/bin/bwrap", &["bwrap", "--args", "76", "--", "xdg-dbus-proxy"]),
            process(151, 111, "/usr/bin/bwrap", &["bwrap", "--args", "73", "--", "obsidian.sh"]),
            process(156, 151, "/app/obsidian", &["/app/obsidian", "--ozone-platform-hint=auto"]),
            process(179, 156, "/app/obsidian", &["/app/obsidian", "--type=zygote"]),
            process(185, 172, "/usr/bin/bwrap", &["bwrap", "--", "zypak-helper", "--type=zygote"]),
            process(195, 151, "/usr/bin/bwrap", &["bwrap", "--", "zypak-helper", "--type=zygote"]),
            process(196, 195, "/app/obsidian", &["/app/obsidian", "--type=zygote"]),
            process(282, 156, "/app/obsidian", &["/app/obsidian", "--type=renderer"]),
        ];
        assert_eq!(find_browsers(&processes), [found(156, "obsidian")]);
    }

    #[rstest]
    fn cycles_in_parent_pids_terminate_cleanly() {
        let processes = [
            process(10, 20, "/usr/lib/chromium/chromium", &["chromium"]),
            process(20, 10, "/usr/lib/chromium/chromium", &["chromium", "--type=renderer"]),
            process(30, 30, "/usr/lib/firefox/firefox", &["firefox", "-contentproc"]),
        ];
        assert_eq!(find_browsers(&processes), [found(10, "chromium")]);
    }

    #[rstest]
    #[case::present(
        "[Application]\nname=md.obsidian.Obsidian\n\n[Instance]\ninstance-id=2549460219\n",
        Some(2_549_460_219)
    )]
    #[case::missing("[Application]\nname=md.obsidian.Obsidian\n", None)]
    fn the_instance_is_read_from_the_flatpak_info(
        #[case] info: &str,
        #[case] expected: Option<u64>,
    ) {
        assert_eq!(flatpak_instance(info), expected);
    }

    #[rstest]
    fn a_file_beside_the_own_executable_has_both_views() {
        let exe = std::env::current_exe().unwrap();
        let paths = beside_exe(std::process::id(), "locales").expect("the executable reads");
        assert_eq!(paths.host_view, exe.with_file_name("locales"));
        let mut own_view = PathBuf::from(format!("/proc/{}/root", std::process::id()));
        own_view.push(paths.host_view.strip_prefix("/").unwrap());
        assert_eq!(paths.own_view, own_view);
    }

    #[rstest]
    #[case::plain("1234 (bash) S 1000 1234", Some(1000))]
    #[case::spaces_and_parentheses("99 (Web (Content) 2) S 42 99", Some(42))]
    #[case::cut_short("7 (x)", None)]
    fn the_parent_is_read_after_the_command_name(#[case] stat: &str, #[case] parent: Option<u32>) {
        assert_eq!(parent_of(stat), parent);
    }
}
