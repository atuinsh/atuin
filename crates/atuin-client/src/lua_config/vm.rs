//! The Luau VM a config file runs in.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use mlua::chunk::ChunkMode;
use mlua::{Function, Lua, LuaOptions, LuaSerdeExt as _, StdLib, Table, Value, VmState};
use serde::Deserialize;
use thiserror::Error;

use super::git::Git;
use super::header::Version;
use super::sharing::OrgFunction;
use super::upload::{Rules, Upload};
use super::{ConfigFile, Evaluated, Keys, LoadError, Script};

/// The globals a config file sees, beside `atuin`
const GLOBALS: [&str; 19] = [
    "assert", "error", "ipairs", "next", "pairs", "pcall", "rawequal", "rawget", "rawlen",
    "select", "tonumber", "tostring", "type", "typeof", "unpack", "xpcall", "math", "string",
    "table",
];

/// The most a file's VM may allocate: a config is a few small tables.
const MEMORY_LIMIT_BYTES: usize = 8 * 1024 * 1024;

/// The longest a file may run: one runs in microseconds, so this only stops one that never ends.
const TIME_LIMIT: Duration = Duration::from_millis(500);

/// The longest one call of a file's function may run: a function compares a few strings, so this
/// only stops one that never ends, without holding up the capture that asks it for long.
pub(super) const CALL_TIME_LIMIT: Duration = Duration::from_millis(50);

/// The `atuin` global, as a file leaves it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AtuinGlobal {
    config: Keys,
}

/// A fresh VM with one script compiled in it. [`Vm::eval`] consumes the VM, so no two files share
/// one.
#[derive(Debug)]
pub struct Vm {
    path: PathBuf,
    lua: Lua,
    env: Table,
    chunk: Function,
}

impl Vm {
    /// Builds a VM for the script's version, and compiles the script in it.
    pub fn load(script: Script) -> Result<Self, LoadError> {
        let Script {
            path,
            bytes,
            header,
        } = script;
        let run = |source| LoadError::Run {
            path: path.clone(),
            source,
        };

        let libraries = StdLib::STRING | StdLib::TABLE | StdLib::MATH;
        let lua = Lua::new_with(libraries, LuaOptions::new()).map_err(run)?;
        let env = match header.version {
            Version::V1 => Self::v1_environment(&lua),
        }
        .map_err(run)?;

        lua.sandbox(true).map_err(run)?;
        lua.set_memory_limit(MEMORY_LIMIT_BYTES).map_err(run)?;
        let chunk = lua
            .load(bytes)
            .set_name(format!("@{}", path.display()))
            .set_mode(ChunkMode::Text)
            .set_environment(env.clone())
            .into_function()
            .map_err(run)?;

        Ok(Self {
            path,
            lua,
            env,
            chunk,
        })
    }

    /// Runs the script and reads the config it sets as `atuin.config`, and its functions, which
    /// keep the VM to run in.
    pub fn eval(self) -> Result<Evaluated, LoadError> {
        limit_to(&self.lua, TIME_LIMIT);
        if let Err(source) = self.chunk.call::<()>(()) {
            return Err(LoadError::Run {
                path: self.path,
                source,
            });
        }

        let read = self.env.raw_get("atuin").and_then(|atuin: Value| {
            Functions::read_beside(atuin, |rest| self.lua.from_value::<AtuinGlobal>(rest))
        });
        match read {
            Ok((AtuinGlobal { config }, Functions { upload, org })) => Ok(Evaluated {
                file: ConfigFile {
                    config: config.into_config(&self.path),
                    path: self.path.clone(),
                },
                org: org.map(|org| OrgFunction::new(self.lua.clone(), org)),
                upload: Upload::new(self.path, self.lua, upload),
            }),
            Err(source) => Err(LoadError::Invalid {
                path: self.path,
                source,
            }),
        }
    }

    fn v1_environment(lua: &Lua) -> mlua::Result<Table> {
        let globals = lua.globals();
        let env = lua.create_table()?;
        for name in GLOBALS {
            env.raw_set(name, globals.raw_get::<Value>(name)?)?;
        }

        env.raw_set("atuin", lua.create_table()?)?;
        env.raw_set("require", Self::require(lua)?)?;
        Ok(env)
    }

    /// The `require` a file sees, which returns atuin's modules and reads no file.
    fn require(lua: &Lua) -> mlua::Result<Function> {
        let git = Git::module(lua)?;
        lua.create_function(move |_, name: String| match name.as_str() {
            Git::NAME => Ok(git.clone()),
            _ => Err(mlua::Error::external(NoModule(name))),
        })
    }
}

#[derive(Debug, Error)]
#[error("no module is named {0:?}; a config file may require \"@atuinsh/git\"")]
struct NoModule(String);

/// What a file's config holds that serde can't read: its `upload`, and its `org` when that's a
/// function.
struct Functions {
    upload: Rules,
    org: Option<Function>,
}

impl Functions {
    /// Reads the functions of `atuin.config`, where `atuin` is the `atuin` global as a file left
    /// it, and the rest of `atuin` with `rest`, which serde does and can't for a function.
    ///
    /// They are out of `atuin.config` while `rest` runs, and back after, as the file's functions
    /// may read them. An `atuin` that isn't a table, or whose `config` isn't, has none, and fails
    /// `rest` instead.
    fn read_beside<T>(
        atuin: Value,
        rest: impl FnOnce(Value) -> mlua::Result<T>,
    ) -> mlua::Result<(T, Self)> {
        let config = match &atuin {
            Value::Table(atuin) => atuin.raw_get::<Value>("config")?,
            _ => Value::Nil,
        };
        let Value::Table(config) = config else {
            let functions = Self {
                upload: Rules::default(),
                org: None,
            };
            return Ok((rest(atuin)?, functions));
        };
        let upload = config.raw_get::<Value>("upload")?;
        // An `org` that isn't a function stays for serde, which reads a slug and `false`.
        let org = config.raw_get::<Value>("org")?.as_function().cloned();
        config.raw_set("upload", Value::Nil)?;
        if org.is_some() {
            config.raw_set("org", Value::Nil)?;
        }
        let read = rest(atuin);
        config.raw_set("upload", upload.clone())?;
        if let Some(org) = &org {
            config.raw_set("org", org.clone())?;
        }
        let upload = Rules::read(upload)?;
        Ok((read?, Self { upload, org }))
    }
}

/// Stops whatever `lua` runs from now on once it has run for `limit`.
pub(super) fn limit_to(lua: &Lua, limit: Duration) {
    let deadline = Instant::now() + limit;
    lua.set_interrupt(move |_| {
        if Instant::now() < deadline {
            Ok(VmState::Continue)
        } else {
            Err(mlua::Error::runtime(format!("ran past {limit:?}")))
        }
    });
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::lua_config::header::Header;
    use crate::lua_config::{Config, MODULE_ALIAS, MODULE_TYPES, Org};

    fn script(bytes: impl Into<Vec<u8>>) -> Script {
        Script {
            path: PathBuf::from("atuin.lua"),
            bytes: bytes.into(),
            header: Header {
                version: Version::V1,
            },
        }
    }

    fn run(source: &str) -> Result<Config, LoadError> {
        Ok(Vm::load(script(source))?.eval()?.file.config)
    }

    /// The `org` a file sets to `slug`, as the tests here read a value out of a file.
    fn slug(slug: &str) -> Org {
        Org::Slug(slug.parse().expect("a slug"))
    }

    /// A project's file comes with a repository someone else wrote, so it gets nothing that reaches
    /// past its own values: `print` writes to the daemon's output, `os` reads the clock.
    #[rstest]
    fn a_file_reaches_nothing_but_its_values(
        #[values(
            "print",
            "loadstring",
            "getfenv",
            "setfenv",
            "getmetatable",
            "setmetatable",
            "collectgarbage",
            "gcinfo",
            "newproxy",
            "_G",
            "io",
            "os",
            "debug",
            "coroutine",
            "buffer",
            "utf8",
            "bit32",
            "vector"
        )]
        global: &str,
    ) {
        let config = run(&format!("atuin.config = {{ org = type({global}) }}"));

        assert_eq!(config.expect("a config").org, Some(slug("nil")), "{global} is reachable");
    }

    #[rstest]
    #[case::syntax(r"atuin.config = {")]
    #[case::raises(r#"error("no")"#)]
    fn a_file_that_fails_to_run_says_so(#[case] source: &str) {
        assert!(matches!(run(source), Err(LoadError::Run { .. })), "{source}");
    }

    /// `pcall` catches the stop where it's raised, but the next check outside it raises again.
    #[rstest]
    #[case::looping(r"while true do end")]
    #[case::catching_the_stop(r"while true do pcall(function() while true do end end) end")]
    #[case::recursing(r"local function f() pcall(f) f() end f()")]
    fn a_file_that_runs_forever_is_stopped(#[case] source: &str) {
        let err = run(source).expect_err("a stopped file");

        assert!(
            matches!(&err, LoadError::Run { source: mlua::Error::RuntimeError(message), .. } if message.contains("ran past")),
            "{err:?}"
        );
    }

    #[rstest]
    fn a_file_that_takes_too_much_memory_is_stopped() {
        let err = run(r#"local s = string.rep("x", 16 * 1024 * 1024) atuin.config = {}"#)
            .expect_err("a stopped file");

        assert!(
            matches!(err, LoadError::Run {
                source: mlua::Error::MemoryError(_),
                ..
            }),
            "{err:?}"
        );
    }

    /// Luau doesn't verify bytecode, which can crash the VM, so a file is only ever compiled.
    #[rstest]
    fn bytecode_is_never_loaded() {
        let bytecode = mlua::chunk::Compiler::new().compile("atuin.config = {}").expect("bytecode");

        let loaded = Vm::load(script(bytecode));

        assert!(matches!(loaded, Err(LoadError::Run { .. })));
    }

    /// mlua's own `require` reads files from the disk, so a file gets atuin's modules and no other.
    #[rstest]
    #[case::a_relative_file(r#"require("./git")"#)]
    #[case::a_bare_name(r#"require("git")"#)]
    #[case::another_scope(r#"require("@atuin/git")"#)]
    #[case::an_unknown_module(r#"require("@atuinsh/fs")"#)]
    #[case::no_name(r"require()")]
    #[case::a_table(r"require({})")]
    fn a_file_requires_only_atuins_modules(#[case] require: &str) {
        let err = run(&format!("{require} atuin.config = {{}}")).expect_err("no module");

        assert!(matches!(err, LoadError::Run { .. }), "{err:?}");
    }

    /// `atuin config types` names each module's types as `@atuinsh/<name>` for an editor, which
    /// is how a file requires the module.
    #[rstest]
    fn a_file_requires_each_module_by_the_name_its_types_have() {
        let requires: Vec<String> = MODULE_TYPES
            .iter()
            .map(|module| format!(r#"require("@{MODULE_ALIAS}/{}")"#, module.name))
            .collect();

        let config = run(&format!("{} atuin.config = {{}}", requires.join(" ")));

        assert!(config.is_ok(), "{config:?}");
    }

    #[rstest]
    fn a_file_gets_the_same_module_each_time() {
        let config = run(r#"local git = require("@atuinsh/git")
local same = require("@atuinsh/git") == git and type(git.repo) == "function"
atuin.config = { org = tostring(same) }"#);

        assert_eq!(config.expect("a config").org, Some(slug("true")));
    }

    #[rstest]
    fn a_file_cant_change_a_module() {
        let err = run(r#"require("@atuinsh/git").repo = nil atuin.config = {}"#)
            .expect_err("a read-only module");

        assert!(matches!(err, LoadError::Run { .. }), "{err:?}");
    }

    #[rstest]
    fn a_file_may_set_globals_but_not_change_a_library() {
        assert!(run(r"x = 1 atuin.config = {}").is_ok());
        assert!(run(r"string.upper = nil atuin.config = {}").is_err(), "a library was changed");
    }
}
