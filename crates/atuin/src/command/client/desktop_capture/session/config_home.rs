//! Whether the user's logins set `XDG_CONFIG_HOME`, which decides where fish, Nushell, and the
//! desktop's autostart look for setup's files.

use std::path::{Path, PathBuf};

use atuin_common::fs::files_with_extension;

use super::{ENVIRONMENT_DIR, SYSTEM_ENVIRONMENT_DIR};

/// The files, relative to the home, in which a login sets variables for the user.
const USER_FILES: [&str; 6] =
    [".profile", ".bash_profile", ".bash_login", ".zshenv", ".zprofile", ".pam_environment"];

/// The files in which a login sets variables for every user.
const SYSTEM_FILES: [&str; 3] = ["/etc/environment", "/etc/security/pam_env.conf", "/etc/profile"];

/// The directories whose files a login reads to set variables, with the extension of those
/// files.
const SYSTEM_DIRS: [Dir; 2] = [
    Dir {
        path: SYSTEM_ENVIRONMENT_DIR,
        extension: "conf",
    },
    Dir {
        path: "/etc/profile.d",
        extension: "sh",
    },
];

/// The directory of `environment.d` in the home.
const USER_ENVIRONMENT_DIR: Dir = Dir {
    path: ENVIRONMENT_DIR,
    extension: "conf",
};

/// A directory of files that set variables.
struct Dir {
    path: &'static str,
    extension: &'static str,
}

impl Dir {
    /// The files of the directory, which is under `base` when its path is relative.
    fn files(&self, base: &Path) -> impl Iterator<Item = PathBuf> {
        let dir = base.join(self.path);
        files_with_extension(&dir, self.extension)
    }
}

/// Whether any login file for the user at `home` sets `XDG_CONFIG_HOME`.
pub fn set_at_login(home: &Path) -> bool {
    let mut path = home.to_path_buf();
    let in_user_files = USER_FILES.iter().any(|name| {
        path.push(name);
        let found = sets_config_home(&path);
        path.pop();
        found
    });
    in_user_files
        || SYSTEM_FILES.iter().any(|file| sets_config_home(Path::new(file)))
        || SYSTEM_DIRS
            .iter()
            .flat_map(|dir| dir.files(Path::new("/")))
            .any(|file| sets_config_home(&file))
        || USER_ENVIRONMENT_DIR.files(home).any(|file| sets_config_home(&file))
}

const CONFIG_HOME_VAR: &[u8] = b"XDG_CONFIG_HOME";

/// Whether the file at `path` assigns `XDG_CONFIG_HOME`, in the syntax of `sh`, of
/// `environment.d`, or of `pam_env`.
fn sets_config_home(path: &Path) -> bool {
    let Ok(text) = std::fs::read(path) else {
        return false;
    };
    text.split(|&byte| byte == b'\n').any(line_sets_config_home)
}

/// Whether `line` assigns `XDG_CONFIG_HOME`.
fn line_sets_config_home(line: &[u8]) -> bool {
    let line = line.split(|&byte| byte == b'#').next().unwrap_or_default();
    let mut offset = 0;
    while let Some(pos) =
        line[offset..].windows(CONFIG_HOME_VAR.len()).position(|bytes| bytes == CONFIG_HOME_VAR)
    {
        let start = offset + pos;
        let end = start + CONFIG_HOME_VAR.len();
        let boundary = start == 0
            || line[start - 1].is_ascii_whitespace()
            || matches!(line[start - 1], b';' | b'&' | b'|' | b'(' | b'{');
        let after = &line[end..];
        if boundary && (after.starts_with(b"=") || starts_pam_env_directive(after)) {
            return true;
        }
        offset = end;
    }
    false
}

/// Whether `after` begins with one or more horizontal whitespace characters followed by `DEFAULT`
/// or `OVERRIDE`, as in `pam_env.conf`.
fn starts_pam_env_directive(after: &[u8]) -> bool {
    let whitespace = after.iter().take_while(|byte| matches!(byte, b' ' | b'\t')).count();
    if whitespace == 0 {
        return false;
    }
    let rest = &after[whitespace..];
    rest.starts_with(b"DEFAULT") || rest.starts_with(b"OVERRIDE")
}

#[cfg(test)]
mod tests {
    use atuin_common::path::PathBufExt as _;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::sh("export XDG_CONFIG_HOME=\"$HOME/cfg\"\n", true)]
    #[case::environment_d("XDG_CONFIG_HOME=${HOME}/cfg\n", true)]
    #[case::pam_env("XDG_CONFIG_HOME DEFAULT=@{HOME}/cfg\n", true)]
    #[case::pam_env_tab("XDG_CONFIG_HOME\tDEFAULT=@{HOME}/cfg\n", true)]
    #[case::pam_env_multiple_spaces("XDG_CONFIG_HOME   OVERRIDE=@{HOME}/cfg\n", true)]
    #[case::pam_env_mixed_whitespace("XDG_CONFIG_HOME \t OVERRIDE=@{HOME}/cfg\n", true)]
    #[case::after_read("echo \"$XDG_CONFIG_HOME\"; export XDG_CONFIG_HOME=\"$HOME/cfg\"\n", true)]
    #[case::trailing_comment_after_assignment(
        "export XDG_CONFIG_HOME=\"$HOME/cfg\" # custom\n",
        true
    )]
    #[case::commented_out("# export XDG_CONFIG_HOME=\"$HOME/cfg\"\n", false)]
    #[case::in_trailing_comment("export FOO=1 # XDG_CONFIG_HOME=\"$HOME/cfg\"\n", false)]
    #[case::prefixed_name("MY_XDG_CONFIG_HOME=/foo\n", false)]
    #[case::prefixed_export("export MY_XDG_CONFIG_HOME=/foo\n", false)]
    #[case::repeated_prefixed("XDG_CONFIG_HOMEXDG_CONFIG_HOME=/foo\n", false)]
    #[case::variable_reference("test $XDG_CONFIG_HOME=/foo\n", false)]
    #[case::only_read("echo \"${XDG_CONFIG_HOME:-$HOME/.config}\"\n", false)]
    fn reads_assignments(#[case] text: &str, #[case] expected: bool) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf().joined("profile");
        std::fs::write(&path, text).unwrap();

        assert_eq!(sets_config_home(&path), expected);
    }

    /// A file of `environment.d` in the home counts, and one with another extension doesn't.
    #[rstest]
    #[case::conf("10-xdg.conf", true)]
    #[case::other_extension("10-xdg.conf.bak", false)]
    fn reads_the_environment_d_of_the_home(#[case] name: &str, #[case] expected: bool) {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(USER_ENVIRONMENT_DIR.path);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.joined(name), "XDG_CONFIG_HOME=${HOME}/cfg\n").unwrap();

        let found = USER_ENVIRONMENT_DIR.files(home.path()).any(|path| sets_config_home(&path));

        assert_eq!(found, expected);
    }
}
