//! `@atuinsh/git`, which tells a config file what git checkout a directory is in.
//!
//! It finds a checkout by its `.git` entry as the workspace filter does, through
//! [`atuin_common::utils`], so a file and the filter agree on where a checkout is. It runs no git
//! and reads no repository's config.

use std::path::PathBuf;

use atuin_common::path::AbsPathBuf;
use atuin_common::utils::{git_checkout_root, in_git_repo};
use mlua::{Lua, Table, UserData, UserDataMethods};
use thiserror::Error;

use super::{MAX_PATH_BYTES, ModuleTypes};

/// The `@atuinsh/git` module.
pub(super) struct Git;

impl Git {
    /// The name a file requires the module by.
    pub(super) const NAME: &str = "@atuinsh/git";

    /// The module's types, for an editor.
    pub(super) const TYPES: ModuleTypes = ModuleTypes {
        name: "git",
        source: include_str!("git.luau"),
    };

    /// The module's table, which a file can't change.
    pub(super) fn module(lua: &Lua) -> mlua::Result<Table> {
        let git = lua.create_table()?;
        let repo = lua.create_function(|_, path: PathBuf| {
            Repo::holding(path).map_err(mlua::Error::external)
        })?;
        git.raw_set("repo", repo)?;
        git.set_readonly(true);
        Ok(git)
    }
}

/// The git checkout a directory is in, as `git.repo` returns it.
#[derive(Debug)]
struct Repo {
    /// The checkout's top directory.
    root: PathBuf,
    /// The top directory of the checkout a linked worktree was added from, or `root` for any
    /// other checkout. A worktree of a bare repository has no main worktree, so it is its own.
    main_worktree: PathBuf,
}

impl Repo {
    /// The checkout that holds `path`, which needn't exist, if one does.
    fn holding(path: PathBuf) -> Result<Option<Self>, GitError> {
        let len = path.as_os_str().len();
        if len > MAX_PATH_BYTES {
            return Err(GitError::TooLong(len));
        }
        let path = AbsPathBuf::new(path)
            .map_err(|err| GitError::Relative(err.into_path_buf()))?
            .normalize_lexically();
        let Some(root) = git_checkout_root(&path) else {
            return Ok(None);
        };
        // `root` has the `.git` entry, so the lookup starts and ends there.
        let main_worktree = in_git_repo(&root).unwrap_or_else(|| root.clone());
        Ok(Some(Self {
            root,
            main_worktree,
        }))
    }
}

impl UserData for Repo {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("root", |_, repo, ()| Ok(repo.root.clone()));
        methods.add_method("main_worktree", |_, repo, ()| Ok(repo.main_worktree.clone()));
    }
}

#[derive(Debug, Error)]
enum GitError {
    #[error("git.repo takes an absolute path, such as `ctx.dir`, and was given {0:?}")]
    Relative(PathBuf),
    #[error("git.repo takes a path of at most {MAX_PATH_BYTES} bytes, and was given one of {0}")]
    TooLong(usize),
}

/// Checkouts as git leaves them on disk, for tests.
#[cfg(test)]
pub(super) struct FakeGit;

#[cfg(test)]
impl FakeGit {
    /// A checkout at `dir` with a `.git` directory, as `git clone` leaves one.
    pub(super) fn checkout(dir: &std::path::Path) {
        std::fs::create_dir_all(dir.join(".git")).expect("mkdir");
    }

    /// A worktree at `dir` linked from the checkout at `main`, as `git worktree add` leaves one:
    /// its `.git` file points into the main checkout's `.git`.
    pub(super) fn worktree(dir: &std::path::Path, main: &std::path::Path) {
        use atuin_common::path::PathBufExt as _;

        let name = dir.file_name().expect("a worktree's name");
        let git_dir = main.join(".git").joined("worktrees").joined(name);
        std::fs::create_dir_all(&git_dir).expect("mkdir");
        std::fs::write(git_dir.join("commondir"), "../..\n").expect("write");
        std::fs::create_dir_all(dir).expect("mkdir");
        let gitfile = format!("gitdir: {}\n", git_dir.display());
        std::fs::write(dir.join(".git"), gitfile).expect("write");
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::*;

    /// Checkouts in a temp dir, whose path has its symlinks resolved, as the main worktree's is.
    struct Checkouts {
        _dir: TempDir,
        base: PathBuf,
    }

    impl Checkouts {
        fn path(&self, name: &str) -> PathBuf {
            self.base.join(name)
        }

        /// What `git.repo(path)` says: the root and main worktree of the checkout holding `path`.
        fn repo(path: &Path) -> mlua::Result<Option<(PathBuf, PathBuf)>> {
            let lua = Lua::new();
            lua.globals().set("git", Git::module(&lua)?)?;
            lua.globals().set("path", path.to_path_buf())?;
            let (root, main_worktree) = lua
                .load(
                    r"local repo = git.repo(path)
if repo == nil then return nil end
return repo:root(), repo:main_worktree()",
                )
                .eval::<(Option<PathBuf>, Option<PathBuf>)>()?;
            Ok(root.zip(main_worktree))
        }
    }

    #[fixture]
    fn checkouts() -> Checkouts {
        let dir = tempfile::tempdir().expect("a temp dir");
        let base = AbsPathBuf::canonicalize(dir.path()).expect("a temp dir").into_path_buf();
        let checkouts = Checkouts { _dir: dir, base };
        FakeGit::checkout(&checkouts.path("main"));
        FakeGit::worktree(&checkouts.path("feature"), &checkouts.path("main"));
        fs::create_dir_all(checkouts.path("plain")).expect("mkdir");
        checkouts
    }

    #[cfg(not(windows))]
    #[rstest]
    #[case::outside_a_checkout("plain", None)]
    #[case::a_checkout("main", Some(("main", "main")))]
    #[case::below_a_checkout("main/src/deep", Some(("main", "main")))]
    #[case::that_doesnt_exist_yet("main/gone", Some(("main", "main")))]
    #[case::a_linked_worktree("feature/src", Some(("feature", "main")))]
    #[case::out_of_a_checkout_by_dot_dot("main/../plain", None)]
    fn a_repo_is_the_checkout_that_holds_a_path(
        checkouts: Checkouts,
        #[case] path: &str,
        #[case] expected: Option<(&str, &str)>,
    ) {
        let repo = Checkouts::repo(&checkouts.path(path)).expect("a lookup");

        let expected = expected.map(|(root, main)| (checkouts.path(root), checkouts.path(main)));
        assert_eq!(repo, expected);
    }

    /// An editor checks a file against the types, so they declare each of the module's functions.
    #[rstest]
    fn the_types_declare_the_modules_functions() {
        let lua = Lua::new();
        let keys = |table: Table| {
            let mut keys: Vec<String> =
                table.pairs::<String, mlua::Value>().map(|pair| pair.expect("a pair").0).collect();
            keys.sort_unstable();
            keys
        };

        let declared = lua.load(Git::TYPES.source).eval::<Table>().expect("the types run");
        let module = Git::module(&lua).expect("the module");

        assert_eq!(keys(declared), keys(module));
    }

    /// Looking a path up walks every ancestor, so one past what the OS resolves fails at once.
    #[rstest]
    #[case::at_the_limit(MAX_PATH_BYTES, true)]
    #[case::past_it(MAX_PATH_BYTES + 1, false)]
    #[case::far_past_it(1_000_000, false)]
    fn a_path_too_long_to_exist_fails(#[case] len: usize, #[case] looked_up: bool) {
        // A temp dir is absolute on every platform, and `/` separates components on each.
        let temp = tempfile::tempdir().expect("a temp dir");
        let base = temp.path().to_str().expect("a UTF-8 temp dir");
        let padded = format!("{base}{}", "/x".repeat(len / 2));
        let path = PathBuf::from(padded.get(..len).expect("a path that long"));

        let repo = Checkouts::repo(&path);

        assert_eq!(repo.is_ok(), looked_up, "{repo:?}");
    }

    /// A relative path would be relative to wherever the daemon runs.
    #[rstest]
    #[case::dot(".")]
    #[case::a_name("src")]
    #[case::up("../src")]
    fn a_relative_path_fails(#[case] path: &str) {
        let err = Checkouts::repo(Path::new(path)).expect_err("a relative path");

        assert!(err.to_string().contains("ctx.dir"), "{err}");
    }
}
