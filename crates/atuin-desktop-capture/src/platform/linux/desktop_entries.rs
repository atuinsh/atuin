//! Finds the names of an application in its desktop entry.

use std::ffi::{OsStr, OsString};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use atuin_common::collections::ForgetfulMap;
use atuin_common::env::var_nonempty;
use atuin_common::path::PathBufExt as _;
use parking_lot::Mutex;
use tokio::time::Instant;

/// How many ids [`DesktopNames`] caches before starting over.
const MAX_CACHED: NonZeroUsize = NonZeroUsize::new(512).unwrap();

/// How long [`DesktopNames`] trusts what it read. An entry that an installation adds or changes
/// counts once this time has passed.
const NAMES_LIFETIME: Duration = Duration::from_secs(60);

/// The directory under the home directory that holds the user's exported Flatpak applications.
///
/// Flatpak adds this directory and [`FLATPAK_SYSTEM_DATA_DIR`] to `XDG_DATA_DIRS` in a login
/// shell, but the daemon that starts the helper may run without them.
const FLATPAK_USER_DATA_DIR: &str = ".local/share/flatpak/exports/share";

/// The directory that holds the exported Flatpak applications of the system.
const FLATPAK_SYSTEM_DATA_DIR: &str = "/var/lib/flatpak/exports/share";

/// The directory that holds the desktop entries of installed Snap packages.
const SNAP_DATA_DIR: &str = "/var/lib/snapd/desktop";

/// The names in desktop entries, cached for [`NAMES_LIFETIME`].
pub struct DesktopNames(Mutex<ForgetfulMap<String, Cached>>);

/// The names that a read of a desktop entry found, and when.
struct Cached {
    names: Vec<String>,
    read_at: Instant,
}

impl Cached {
    fn is_fresh(&self, now: Instant) -> bool {
        now < self.read_at + NAMES_LIFETIME
    }
}

/// The names in the desktop entry whose id is `id`.
struct Read {
    id: String,
    names: Vec<String>,
}

impl Default for DesktopNames {
    fn default() -> Self {
        Self(Mutex::new(ForgetfulMap::new(MAX_CACHED)))
    }
}

impl DesktopNames {
    /// The names in the desktop entry whose id is `id`, as [`names`] gives them.
    ///
    /// The files are read on the blocking pool.
    pub async fn of(&self, id: &str) -> Vec<String> {
        let now = Instant::now();
        if let Some(cached) = self.0.lock().get(id).filter(|cached| cached.is_fresh(now)) {
            return cached.names.clone();
        }
        let id = id.to_owned();
        let Ok(read) = tokio::task::spawn_blocking(move || {
            let names = names(&id);
            Read { id, names }
        })
        .await
        else {
            return Vec::new();
        };
        self.0.lock().insert(read.id, Cached {
            names: read.names.clone(),
            read_at: now,
        });
        read.names
    }
}

/// The names in the desktop entry whose id is `id`: its primary name, and then its distinct
/// translations.
///
/// Returns an empty list when no entry has this id, or when `id` isn't a plain file name.
fn names(id: &str) -> Vec<String> {
    let mut file_name = OsString::with_capacity(id.len() + ".desktop".len());
    file_name.push(id);
    file_name.push(".desktop");
    if id.is_empty() || Path::new(&file_name).file_name() != Some(file_name.as_os_str()) {
        return Vec::new();
    }
    read_entry(&file_name).map_or_else(Vec::new, |entry| names_in(&entry))
}

/// Reads the desktop entry in the file `file_name` from the first data directory that holds one.
///
/// The data directories come in the order of their precedence from the XDG base directory
/// specification, followed by the directories of Flatpak and Snap exports.
fn read_entry(file_name: &OsStr) -> Option<String> {
    let home = atuin_common::dirs::try_home_dir().ok();
    let data_home = var_nonempty("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|home| home.join(".local/share")));
    let data_dirs = var_nonempty("XDG_DATA_DIRS")
        .unwrap_or_else(|| OsString::from("/usr/local/share:/usr/share"));
    let flatpak_user = home.map(|home| home.joined(FLATPAK_USER_DATA_DIR));
    data_home
        .into_iter()
        .chain(std::env::split_paths(&data_dirs))
        .chain(flatpak_user)
        .chain([PathBuf::from(FLATPAK_SYSTEM_DATA_DIR), PathBuf::from(SNAP_DATA_DIR)])
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| std::fs::read_to_string(dir.joined("applications").joined(file_name)).ok())
}

/// The `Name` key of the `[Desktop Entry]` group of `entry`, followed by its distinct
/// translations such as `Name[de]`.
fn names_in(entry: &str) -> Vec<String> {
    let mut primary: Option<&str> = None;
    let mut translations: Vec<&str> = Vec::new();
    let mut in_entry = false;
    for line in entry.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim_end();
        let value = value.trim_start();
        if value.is_empty() {
            continue;
        }
        if key == "Name" {
            primary = Some(value);
        } else if key.strip_prefix("Name[").is_some_and(|rest| rest.ends_with(']'))
            && !translations.contains(&value)
        {
            translations.push(value);
        }
    }
    let mut names = Vec::with_capacity(usize::from(primary.is_some()) + translations.len());
    if let Some(name) = primary {
        names.push(name.to_owned());
    }
    for translation in translations {
        if primary != Some(translation) {
            names.push(translation.to_owned());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn an_entry_gives_its_name_first_and_deduplicates_translations() {
        let entry = "\
[Desktop Entry]
Name[de]=Flare (Signal)
Name[at]=Flare (Signal)
Type=Application
Name = Flare
GenericName=Chat
Name[fr]=Flare

[Desktop Action new-window]
Name=New Window

[Desktop Entry]
Name=Ignored Duplicate Section
";
        assert_eq!(names_in(entry), ["Flare", "Flare (Signal)"]);
    }

    #[rstest]
    #[case::path("../../etc/passwd")]
    #[case::absolute("/etc/passwd")]
    #[case::subdirectory("kde/org.kde.dolphin")]
    #[case::empty("")]
    fn an_id_that_is_not_a_file_name_returns_empty(#[case] id: &str) {
        assert!(names(id).is_empty());
    }

    /// An application that the user installs after a notification of its id still gets its
    /// names later.
    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn cached_names_expire() {
        let cached = Cached {
            names: Vec::new(),
            read_at: Instant::now(),
        };
        tokio::time::advance(NAMES_LIFETIME - Duration::from_millis(1)).await;
        assert!(cached.is_fresh(Instant::now()));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(!cached.is_fresh(Instant::now()));
    }
}
