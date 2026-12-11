//! Config files written in Luau: `atuin.lua` or `.atuin.lua` in a project's directory, and in
//! `$ATUIN_HOME` for the user's own.
//!
//! A file starts with the version of the config it's written for, as `-- atuin:version=1`.
//!
//! A file sets its config, as `atuin.config = { org = "acme" }`, which [`Config`] reads and
//! [`TYPES`] declares for an editor. A key it doesn't know fails the file, as a typo may be what
//! keeps a project's threads to itself. Its `upload` may hold functions, and its `org` may be one,
//! which serde can't read. So they're read apart, and run in the file's VM: by [`Upload`] and by
//! [`SharedWith`].
//!
//! A file may still set the deprecated `orgs`, a list from when a project could belong to several
//! organizations. Atuin reads it as `org` set to the first of them, or to `false` for an empty
//! list, and warns the user.
//!
//! A project's file comes with whatever repository the user cloned, and runs with no prompt, so
//! each file runs in a Luau VM of its own that can build a table and little else: no files, no
//! clock, a few megabytes and half a second. Its `require` returns atuin's own modules and reads no
//! file. The one module, `@atuinsh/git`, tells the file what git checkout a directory is in.

mod git;
mod header;
mod orgs;
mod sharing;
mod upload;
mod vm;

use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use atuin_common::userio;
use serde::Deserialize;
use thiserror::Error;

use self::git::Git;
use self::header::Header;
pub use self::header::HeaderError;
use self::orgs::Orgs;
pub use self::orgs::{Org, OrgSlug, OrgSlugError};
use self::sharing::OrgFunction;
pub use self::sharing::SharedWith;
pub use self::upload::{RuleName, Subject, Thread, Upload};
use self::vm::Vm;

/// The names a directory's config file may have, of which it may hold one.
const FILE_NAMES: [&str; 2] = ["atuin.lua", ".atuin.lua"];

/// The longest file read: a config is a few tables, and the file is read whole before it runs.
const MAX_SOURCE_BYTES: u64 = 1024 * 1024;

/// The longest path a file may hand atuin to look up. Looking a path up walks its ancestors and
/// copies each one, which a Lua time limit can't stop, so this bounds the walk. It's Linux's
/// `PATH_MAX`, past which the OS resolves no path, so no real directory is longer.
const MAX_PATH_BYTES: usize = 4096;

/// The Luau types of a config file, for an editor's language server: `atuin config types` prints
/// them.
pub const TYPES: &str = include_str!("atuin.d.luau");

/// The alias a config file requires atuin's modules by: the `atuinsh` of `@atuinsh/git`.
pub const MODULE_ALIAS: &str = "atuinsh";

/// The Luau types of each module a config file may require, for an editor's language server.
/// `atuin config types DIR` writes them to `DIR`, which a `.luaurc` then names as [`MODULE_ALIAS`].
pub const MODULE_TYPES: [ModuleTypes; 1] = [Git::TYPES];

/// The Luau types of a module a config file may require.
#[derive(Debug, Clone, Copy)]
pub struct ModuleTypes {
    /// The module's name under [`MODULE_ALIAS`], as `git`.
    pub name: &'static str,
    /// A Luau module that declares the module's types.
    pub source: &'static str,
}

impl ModuleTypes {
    /// The file an editor reads the types from, in the directory [`MODULE_ALIAS`] names: `git.luau`.
    #[must_use]
    pub fn file_name(&self) -> String {
        format!("{}.luau", self.name)
    }
}

/// The configuration a user can set.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Config {
    /// The organization that owns the project, with whose members the threads started at or under
    /// the file's directory are shared, if the file says. A file that doesn't leaves it to the
    /// next.
    ///
    /// If a user is not a member of the org, atuin will skip uploading anything. A file whose `org`
    /// is a function has none here, or the first of its deprecated `orgs`, as
    /// [`SharedWith::lookup`] runs the function.
    pub org: Option<Org>,
}

impl Config {
    /// The source of a config file that sets this config.
    fn to_source(&self) -> String {
        let Self { org } = self;
        let org = match org {
            None => String::new(),
            Some(org) => format!(
                "  -- The organization that owns this project, or false for none.\n  {},\n",
                org.assignment()
            ),
        };
        format!("-- atuin:version=1\n\natuin.config = {{\n{org}}}\n")
    }
}

/// The keys of `atuin.config` as a file sets them, the deprecated `orgs` among them.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Keys {
    org: Option<Org>,
    /// Deprecated for `org`, as a project belongs to one organization.
    orgs: Option<Orgs>,
}

impl Keys {
    /// The config of the file at `path`: its `org`, or the first of its `orgs`. Warns the user of
    /// a file that sets `orgs`, and logs it.
    fn into_config(self, path: &Path) -> Config {
        let Self { org, orgs } = self;
        let from_orgs = orgs.map(Orgs::into_org);
        if let Some(read_as) = &from_orgs {
            let (path, org) = (path.display().to_string(), read_as.assignment());
            userio::log::warn!(
                "lua-config-orgs-deprecated",
                path = path.clone(),
                org = org.clone()
            );
            // A daemon a client spawned shows the user nothing, so its log keeps this. Info is a log
            // file's default level, and below the warnings a command prints, so the command that
            // just warned the user doesn't print it twice.
            tracing::info!(
                path,
                org,
                "a config file sets the deprecated `orgs`; it reads as `org`"
            );
        }
        Config {
            org: org.or(from_orgs),
        }
    }
}

/// A config file and the config it sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFile {
    path: PathBuf,
    config: Config,
}

impl ConfigFile {
    /// Writes `config` to a new `.atuin.lua` in `dir`, which mustn't have a config file yet.
    ///
    /// **Blocks** on the disk, as [`ConfigFile::in_dir`] does.
    pub fn create(dir: &Path, config: Config) -> Result<Self, CreateError> {
        if let Some(existing) = Source::in_dir(dir)? {
            return Err(CreateError::Exists {
                path: existing.path,
            });
        }

        let [_, dotted] = FILE_NAMES;
        let path = dir.join(dotted);
        let opened = OpenOptions::new().write(true).create_new(true).open(&path);
        let mut file = match opened {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(CreateError::Exists { path });
            }
            Err(source) => return Err(CreateError::Write { path, source }),
        };
        if let Err(source) = file.write_all(config.to_source().as_bytes()) {
            return Err(CreateError::Write { path, source });
        }
        Ok(Self { path, config })
    }

    /// The config file in `dir`, if it has one: the user's own when `dir` is `$ATUIN_HOME`.
    ///
    /// **Blocks** on the disk, for as long as a network mount under `dir` hangs, and runs the file,
    /// so call it off the async runtime.
    pub fn in_dir(dir: &Path) -> Result<Option<Self>, LoadError> {
        Ok(Evaluated::in_dir(dir)?.map(|evaluated| evaluated.file))
    }

    /// The config files of the projects at and above `dir`, the nearest first, each run as it's
    /// reached. Blocks as [`ConfigFile::in_dir`] does.
    pub fn projects(dir: &Path) -> impl Iterator<Item = Result<Self, LoadError>> {
        dir.ancestors().filter_map(|ancestor| Self::in_dir(ancestor).transpose())
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub const fn config(&self) -> &Config {
        &self.config
    }

    #[must_use]
    pub fn into_config(self) -> Config {
        self.config
    }
}

/// A config file once it has run: the config it sets, and its functions with the VM they run in.
///
/// It holds the VM, which can't leave the thread it was made on.
#[derive(Debug)]
struct Evaluated {
    file: ConfigFile,
    upload: Upload,
    org: Option<OrgFunction>,
}

impl Evaluated {
    /// Runs the config file in `dir`, if it has one.
    fn in_dir(dir: &Path) -> Result<Option<Self>, LoadError> {
        let Some(source) = Source::in_dir(dir)? else {
            return Ok(None);
        };
        Vm::load(source.into_script()?)?.eval().map(Some)
    }

    /// Runs the config files of the projects at and above `dir`, the nearest first, each as it's
    /// reached.
    fn projects(dir: &Path) -> impl Iterator<Item = Result<Self, LoadError>> {
        dir.ancestors().filter_map(|ancestor| Self::in_dir(ancestor).transpose())
    }
}

#[derive(Debug, Error)]
pub enum LoadError {
    #[error("{} has both atuin.lua and .atuin.lua; remove one", dir.display())]
    BothFiles {
        dir: PathBuf,
    },
    #[error("failed to read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} is over {MAX_SOURCE_BYTES} bytes", path.display())]
    TooLarge {
        path: PathBuf,
    },
    #[error("{} has an invalid header; it needs `-- atuin:version=1`", path.display())]
    Header {
        path: PathBuf,
        #[source]
        source: HeaderError,
    },
    #[error("failed to run {}", path.display())]
    Run {
        path: PathBuf,
        #[source]
        source: mlua::Error,
    },
    #[error("{} doesn't set a valid `atuin.config`", path.display())]
    Invalid {
        path: PathBuf,
        #[source]
        source: mlua::Error,
    },
    #[error("`upload.{rule}` of {} failed", path.display())]
    Rule {
        path: PathBuf,
        rule: &'static str,
        #[source]
        source: mlua::Error,
    },
    #[error("`org` of {} failed", path.display())]
    Org {
        path: PathBuf,
        #[source]
        source: mlua::Error,
    },
}

#[derive(Debug, Error)]
pub enum CreateError {
    #[error("{} already exists", path.display())]
    Exists {
        path: PathBuf,
    },
    #[error(transparent)]
    Lookup(#[from] LoadError),
    #[error("failed to write {}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl LoadError {
    /// The file at fault, or the directory holding both.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::BothFiles { dir: path }
            | Self::Read { path, .. }
            | Self::TooLarge { path }
            | Self::Header { path, .. }
            | Self::Run { path, .. }
            | Self::Invalid { path, .. }
            | Self::Rule { path, .. }
            | Self::Org { path, .. } => path,
        }
    }
}

/// A config file, read whole.
struct Source {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl Source {
    /// The config file in `dir`, under either of [`FILE_NAMES`], if it has one.
    fn in_dir(dir: &Path) -> Result<Option<Self>, LoadError> {
        let [plain, dotted] = FILE_NAMES.map(|name| dir.join(name));
        match (Self::read(plain)?, Self::read(dotted)?) {
            (Some(_), Some(_)) => Err(LoadError::BothFiles {
                dir: dir.to_path_buf(),
            }),
            (found, None) | (None, found) => Ok(found),
        }
    }

    /// The file at `path`, or `None` when there's none.
    fn read(path: PathBuf) -> Result<Option<Self>, LoadError> {
        let opened = match File::open(&path) {
            Ok(file) => file,
            Err(err)
                if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) =>
            {
                return Ok(None);
            }
            Err(source) => return Err(LoadError::Read { path, source }),
        };

        let mut bytes = Vec::new();
        // One byte past the limit, to tell a file at it from one over it.
        if let Err(source) = opened.take(MAX_SOURCE_BYTES + 1).read_to_end(&mut bytes) {
            return Err(LoadError::Read { path, source });
        }
        if bytes.len() as u64 > MAX_SOURCE_BYTES {
            return Err(LoadError::TooLarge { path });
        }
        Ok(Some(Self { path, bytes }))
    }

    /// The script this file is, once its header names a version this atuin reads.
    fn into_script(self) -> Result<Script, LoadError> {
        match header::parse(&self.bytes) {
            Ok(header) => Ok(Script {
                path: self.path,
                bytes: self.bytes,
                header,
            }),
            Err(source) => Err(LoadError::Header {
                path: self.path,
                source,
            }),
        }
    }
}

/// A config file whose header names a version this atuin reads, so it may run.
struct Script {
    path: PathBuf,
    bytes: Vec<u8>,
    header: Header,
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use atuin_common::userio::log::{Held, SinkStack, UserFilterExt as _, UserLayer};
    use parking_lot::Mutex;
    use proptest::prelude::*;
    use rstest::{fixture, rstest};
    use tempfile::TempDir;
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};

    use super::*;

    /// The header of the tests whose subject is the rest of the file.
    const V1: &str = "-- atuin:version=1\n";

    const ACME: &str = r#"-- atuin:version=1
atuin.config = { org = "acme" }"#;

    #[fixture]
    fn root() -> TempDir {
        tempfile::tempdir().expect("a temp dir")
    }

    fn write(root: &Path, file: &str, source: &str) -> PathBuf {
        let path = root.join(file);
        fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        fs::write(&path, source).expect("write");
        path
    }

    fn org(body: &str) -> Result<Option<Org>, LoadError> {
        let root = root();
        write(root.path(), "atuin.lua", &format!("{V1}{body}"));
        let file = ConfigFile::in_dir(root.path())?.expect("a config file");
        Ok(file.into_config().org)
    }

    fn named(slug: &str) -> Org {
        Org::Slug(slug.parse().expect("a slug"))
    }

    #[rstest]
    #[case::assigned(r#"atuin.config = { org = "acme" }"#, Some(named("acme")))]
    #[case::assigned_field_by_field(
        r#"atuin.config = {} atuin.config.org = "acme""#,
        Some(named("acme"))
    )]
    #[case::computed(
        r#"atuin.config = { org = table.concat({ "ac", "me" }) }"#,
        Some(named("acme"))
    )]
    #[case::none(r"atuin.config = { org = false }", Some(Org::Nobody))]
    #[case::unset(r"atuin.config = {}", None)]
    #[case::beside_upload(
        r#"atuin.config = { org = "acme", upload = { threads = function() return true end } }"#,
        Some(named("acme"))
    )]
    #[case::deprecated_orgs(r#"atuin.config = { orgs = { "acme" } }"#, Some(named("acme")))]
    #[case::deprecated_orgs_are_their_first(
        r#"atuin.config = { orgs = { "acme", "globex" } }"#,
        Some(named("acme"))
    )]
    #[case::deprecated_orgs_without_one_are_none(
        r"atuin.config = { orgs = {} }",
        Some(Org::Nobody)
    )]
    #[case::org_decides_over_deprecated_orgs(
        r#"atuin.config = { org = "globex", orgs = { "acme" } }"#,
        Some(named("globex"))
    )]
    fn a_file_sets_its_config(#[case] source: &str, #[case] expected: Option<Org>) {
        assert_eq!(org(source).expect("a config"), expected);
    }

    /// A typo could be what keeps a project's threads to itself, so it fails the file rather than
    /// leaving the setting to a file further up.
    #[rstest]
    #[case::unknown_key(r#"atuin.config = { organization = "acme" }"#)]
    #[case::switches_config_toml_had(r"atuin.config = { enabled = true, upload_output = true }")]
    #[case::nested_under_sharing(r#"atuin.config = { sharing = { org = "acme" } }"#)]
    #[case::a_list(r#"atuin.config = { org = { "acme" } }"#)]
    #[case::true_names_no_org(r"atuin.config = { org = true }")]
    #[case::not_a_table(r"atuin.config = 5")]
    #[case::sets_nothing(r"local x = 1")]
    #[case::misspells_config(r"atuin.confg = {}")] // codespell:ignore confg
    #[case::returns_its_config(r#"return { org = "acme" }"#)]
    #[case::not_a_slug(r#"atuin.config = { org = "ac me" }"#)]
    #[case::an_empty_slug(r#"atuin.config = { org = "" }"#)]
    #[case::deprecated_orgs_of_one_slug(r#"atuin.config = { orgs = "acme" }"#)]
    #[case::deprecated_orgs_not_a_slug(r#"atuin.config = { orgs = { "ac me" } }"#)]
    #[case::deprecated_orgs_as_a_function(r"atuin.config = { orgs = function() return nil end }")]
    fn a_file_that_says_something_else_is_invalid(#[case] source: &str) {
        assert!(matches!(org(source), Err(LoadError::Invalid { .. })), "{source}");
    }

    /// Lua shares one string between the entries that hold it, but Rust copies it into each, so
    /// atuin must stop before it copies far more than the VM's memory limit lets a file hold.
    #[rstest]
    #[case::a_long_org(r#"atuin.config = { org = string.rep("x", 1024 * 1024) }"#)]
    #[case::a_long_string_repeated(
        r#"local s = string.rep("x", 1024 * 1024) local orgs = {} for i = 1, 64 do orgs[i] = s end atuin.config = { orgs = orgs }"#
    )]
    #[case::a_slug_repeated(
        r#"local orgs = {} for i = 1, 100000 do orgs[i] = "acme" end atuin.config = { orgs = orgs }"#
    )]
    fn a_file_cant_make_atuin_copy_more_than_the_vm_holds(#[case] source: &str) {
        assert!(matches!(org(source), Err(LoadError::Invalid { .. })), "{source}");
    }

    /// The user is told what to write instead of the deprecated `orgs`, as atuin reads it.
    #[rstest]
    #[case::org(r#"atuin.config = { org = "acme" }"#, &[])]
    #[case::deprecated_orgs(
        r#"atuin.config = { orgs = { "acme", "globex" } }"#,
        &[r#"PATH sets `orgs`, which is deprecated, as a project belongs to one organization. Atuin reads it as `org = "acme"`, so write that instead."#]
    )]
    #[case::deprecated_orgs_without_one(
        r"atuin.config = { orgs = {} }",
        &["PATH sets `orgs`, which is deprecated, as a project belongs to one organization. Atuin reads it as `org = false`, so write that instead."]
    )]
    fn a_file_that_sets_orgs_warns_the_user(
        root: TempDir,
        #[case] source: &str,
        #[case] expected: &[&str],
    ) {
        let path = write(root.path(), "atuin.lua", &format!("{V1}{source}"));
        // A stack of the test's own, as tests on other threads may push to the process's.
        let stack: &'static SinkStack = Box::leak(Box::new(SinkStack::new()));
        let held = Held::default();
        let _sink = stack.push(held.clone());
        let subscriber = tracing_subscriber::registry().with(UserLayer::new(stack));

        tracing::subscriber::with_default(subscriber, || ConfigFile::in_dir(root.path()))
            .expect("a config file");

        let warnings: Vec<String> = held.take().into_iter().map(|message| message.text).collect();
        let path = path.display().to_string();
        let expected: Vec<String> =
            expected.iter().map(|text| text.replace("PATH", &path)).collect();
        assert_eq!(warnings, expected);
    }

    /// A daemon that a client spawned shows the user nothing, so its log must say what it read. It
    /// logs at info, which a command doesn't print, as the command already warned the user.
    #[rstest]
    #[case::org(r#"atuin.config = { org = "acme" }"#, 0)]
    #[case::deprecated_orgs(r#"atuin.config = { orgs = { "acme" } }"#, 1)]
    fn a_file_that_sets_orgs_is_logged(root: TempDir, #[case] source: &str, #[case] count: usize) {
        write(root.path(), "atuin.lua", &format!("{V1}{source}"));
        let logged = Logged::default();
        let filter = EnvFilter::new("info").without_user_messages();
        let subscriber = tracing_subscriber::registry().with(logged.clone().with_filter(filter));

        tracing::subscriber::with_default(subscriber, || ConfigFile::in_dir(root.path()))
            .expect("a config file");

        assert_eq!(*logged.0.lock(), vec![tracing::Level::INFO; count]);
    }

    /// The events a log records, by level.
    #[derive(Clone, Default)]
    struct Logged(Arc<Mutex<Vec<tracing::Level>>>);

    impl<S: tracing::Subscriber> Layer<S> for Logged {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            self.0.lock().push(*event.metadata().level());
        }
    }

    /// The header decides what a file runs against, so a file whose header doesn't name a version
    /// this atuin reads never runs.
    #[rstest]
    #[case::no_header("while true do end")]
    #[case::a_newer_version("-- atuin:version=2\nwhile true do end")]
    fn a_file_without_a_version_it_reads_is_not_run(root: TempDir, #[case] source: &str) {
        let path = write(root.path(), "atuin.lua", source);

        let err = ConfigFile::in_dir(root.path()).expect_err("a file that isn't run");

        assert!(matches!(err, LoadError::Header { .. }), "{err:?}");
        assert_eq!(err.path(), path);
    }

    #[rstest]
    #[case::atuin_lua("atuin.lua")]
    #[case::dot_atuin_lua(".atuin.lua")]
    fn either_name_is_a_config_file(root: TempDir, #[case] name: &str) {
        let path = write(root.path(), name, ACME);

        let file = ConfigFile::in_dir(root.path()).expect("a lookup").expect("a config file");

        assert_eq!(file.path(), path);
    }

    #[rstest]
    fn a_directory_with_both_names_fails(root: TempDir) {
        write(root.path(), "atuin.lua", ACME);
        write(root.path(), ".atuin.lua", ACME);

        let err = ConfigFile::in_dir(root.path()).expect_err("an ambiguous directory");

        assert!(matches!(err, LoadError::BothFiles { .. }));
        assert_eq!(err.path(), root.path());
    }

    #[rstest]
    fn a_directory_without_one_has_none(root: TempDir) {
        assert_eq!(ConfigFile::in_dir(root.path()).expect("a lookup"), None);
        assert_eq!(ConfigFile::in_dir(&root.path().join("missing")).expect("a lookup"), None);
    }

    #[rstest]
    fn a_file_over_the_limit_is_not_run(root: TempDir) {
        let path = write(
            root.path(),
            "atuin.lua",
            &"-".repeat(usize::try_from(MAX_SOURCE_BYTES).expect("fits") + 1),
        );

        let err = ConfigFile::in_dir(root.path()).expect_err("a file too large");

        assert!(matches!(err, LoadError::TooLarge { .. }));
        assert_eq!(err.path(), path);
    }

    #[rstest]
    fn projects_are_found_nearest_first(root: TempDir) {
        let outer = write(root.path(), "work/atuin.lua", ACME);
        let inner = write(root.path(), "work/sub/.atuin.lua", ACME);

        let found: Vec<_> = ConfigFile::projects(&root.path().join("work/sub/deep"))
            .map(|file| file.expect("a config file").path().to_path_buf())
            .collect();

        assert_eq!(found, [inner, outer]);
    }

    /// The caller stops at the first file that settles what it's after, so one further up that's
    /// broken never fails it.
    #[rstest]
    fn projects_are_run_only_as_they_are_reached(root: TempDir) {
        write(root.path(), "work/atuin.lua", &format!("{V1}this is not lua"));
        let inner = write(root.path(), "work/sub/atuin.lua", ACME);

        let first = ConfigFile::projects(&root.path().join("work/sub")).next().expect("a file");

        assert_eq!(first.expect("the nearest file").path(), inner);
    }

    fn slug() -> impl Strategy<Value = OrgSlug> {
        "[A-Za-z0-9_]([A-Za-z0-9_-]{0,30}[A-Za-z0-9_])?"
            .prop_filter_map("a slug", |s| s.parse().ok())
    }

    fn config() -> impl Strategy<Value = Config> {
        let org = prop_oneof![slug().prop_map(Org::Slug), Just(Org::Nobody)];
        proptest::option::of(org).prop_map(|org| Config { org })
    }

    proptest! {
        /// `atuin workspace init` writes a file for the config the user gave, so atuin must read
        /// that same config back from it.
        #[test]
        fn a_created_file_sets_the_config_it_was_created_with(config in config()) {
            let root = root();

            let created = ConfigFile::create(root.path(), config).expect("a created file");
            let read = ConfigFile::in_dir(root.path()).expect("a lookup").expect("a config file");

            prop_assert_eq!(read, created);
        }
    }

    #[rstest]
    #[case::an_org(Some(named("acme")), r#"org = "acme""#)]
    #[case::none(Some(Org::Nobody), "org = false")]
    fn a_created_file_reads_as_one_written_by_hand(
        root: TempDir,
        #[case] org: Option<Org>,
        #[case] assignment: &str,
    ) {
        let file = ConfigFile::create(root.path(), Config { org }).expect("a created file");

        assert_eq!(file.path(), root.path().join(".atuin.lua"));
        assert_eq!(
            fs::read_to_string(file.path()).expect("the file"),
            format!(
                "-- atuin:version=1

atuin.config = {{
  -- The organization that owns this project, or false for none.
  {assignment},
}}
"
            )
        );
    }

    #[rstest]
    #[case::atuin_lua("atuin.lua")]
    #[case::dot_atuin_lua(".atuin.lua")]
    fn a_directory_with_a_config_file_gets_no_second_one(root: TempDir, #[case] name: &str) {
        let path = write(root.path(), name, ACME);

        let err = ConfigFile::create(root.path(), Config::default()).expect_err("an existing file");

        assert!(
            matches!(&err, CreateError::Exists { path: existing } if *existing == path),
            "{err:?}"
        );
        assert_eq!(fs::read_to_string(&path).expect("the file"), ACME);
    }
}
