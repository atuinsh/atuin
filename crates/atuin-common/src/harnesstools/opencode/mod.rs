use std::path::{Path, PathBuf};

use super::rehydrate::{RehydrateError, RehydrateSession, Rehydrated};
use super::resume::{self, CwdRequirement, ResumeError, ResumePlan, ResumeTarget};
use super::{
    Harness, HookChange, HookChanges, HookSet, InstallHookError, TS_ATUIN_LINE,
    plugin_with_executable,
};
use crate::atuin_exe::launch_path;
use crate::dirs::home_dir;
use crate::env::var_nonempty;
use crate::path::PathBufExt as _;

pub mod rehydrate;
pub mod session;

#[derive(Debug, Clone, Copy, Default)]
pub struct Opencode;

impl Opencode {
    #[must_use]
    pub fn new() -> Self {
        Self {}
    }
}

/// opencode's global config directory. It is XDG-compliant: `$XDG_CONFIG_HOME/opencode`, falling
/// back to `~/.config/opencode`.
pub(crate) fn config_dir() -> PathBuf {
    var_nonempty("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().joined(".config"))
        .joined("opencode")
}

/// The plugin for opencode 1.x, whose loaders (up to 1.3) call every export of a plugin file.
const PLUGIN_1: &str = super::plugin_text!("opencode/atuin.ts");
/// The plugin for opencode 2, which loads a default export's `id` and `setup`.
const PLUGIN_2: &str = super::plugin_text!("opencode/atuin.v2.ts");

/// The plugin for the opencode of major version `major`: no export shape loads in both. One
/// whose version can't be told (not installed yet) gets 1.x's, which npm still ships.
const fn plugin_for(major: Option<u64>) -> &'static str {
    match major {
        Some(major) if major >= 2 => PLUGIN_2,
        _ => PLUGIN_1,
    }
}

/// Atuin's plugin, in the directory that opencode loads plugins from.
fn plugin_path() -> PathBuf {
    config_dir().joined("plugins").joined("atuin.ts")
}

impl Opencode {
    /// Writes the plugin for the opencode that `program` runs.
    async fn install_plugin_for(program: &Path) -> Result<(), InstallHookError> {
        let plugin = plugin_for(rehydrate::major_version(program).await.ok());
        let plugin = plugin_with_executable(plugin, TS_ATUIN_LINE, launch_path().await?)?;
        super::write_own_file(&plugin_path(), &plugin).await
    }
}

impl Harness for Opencode {
    fn name(&self) -> &'static str {
        "opencode"
    }

    fn display_name(&self) -> &'static str {
        "opencode"
    }

    /// No, and it can't: opencode keeps no fork link of its own (`opencode import` writes none),
    /// and atuin's, the fork's marker, is a row whose text capture doesn't keep, so sync never
    /// carries it. Written again on a restore, the marker would need a part id of its own: a row
    /// the other machine lacks, which capture would push as new.
    fn restores_fork_links(&self) -> bool {
        false
    }

    fn program(&self) -> &'static str {
        "opencode"
    }

    fn home_vars(&self) -> &'static [&'static str] {
        &["XDG_CONFIG_HOME", "XDG_DATA_HOME", "OPENCODE_DB", "OPENCODE_DISABLE_CHANNEL_DB"]
    }

    /// The hooks are Atuin's plugin, which carries the prompt hook along with the history hooks.
    async fn change_hooks(&self, changes: HookChanges) -> Result<HookSet, InstallHookError> {
        match changes.history {
            HookChange::Install => Self::install_plugin_for(Path::new(self.program())).await?,
            HookChange::Remove => super::remove_own_file(&plugin_path()).await?,
            HookChange::Keep => {}
        }
        self.hooks().await
    }

    async fn hooks(&self) -> Result<HookSet, InstallHookError> {
        let history = super::own_file_exists(&plugin_path()).await?;
        Ok(HookSet {
            history,
            prompt: false,
        })
    }

    /// `opencode --session <id>`. opencode looks the id up in its one global database and serves
    /// the session from the directory recorded for it, but the TUI starts in the directory it is
    /// run from (its project's session list, config and the new sessions it creates), so the
    /// session's own is the one to be in.
    fn resume_plan(&self, target: &ResumeTarget) -> Result<ResumePlan, ResumeError> {
        let args = ["--session".to_owned(), target.id.clone()];
        Ok(resume::plan(target, CwdRequirement::Preferred, self.program(), args))
    }

    async fn locate(&self, id: &str) -> Option<PathBuf> {
        session::locate(&session::default_db()?, id).await
    }

    async fn rehydrate(&self, session: &RehydrateSession) -> Result<Rehydrated, RehydrateError> {
        rehydrate::rehydrate(session).await.map(Rehydrated::at)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// Each opencode gets the plugin its loader takes: 1.x (and one whose version can't be told)
    /// a named plugin function, the only export; 2 a default export with an `id` and `setup`.
    #[rstest]
    #[case::none(None, PLUGIN_1)]
    #[case::one(Some(1), PLUGIN_1)]
    #[case::two(Some(2), PLUGIN_2)]
    #[case::three(Some(3), PLUGIN_2)]
    fn each_opencode_gets_the_plugin_it_loads(#[case] major: Option<u64>, #[case] want: &str) {
        assert_eq!(plugin_for(major), want);
        let exports = |plugin: &str| -> Vec<String> {
            plugin.lines().filter(|l| l.starts_with("export ")).map(str::to_owned).collect()
        };
        assert_eq!(exports(PLUGIN_1), [
            "export const AtuinPlugin: Plugin = async ({ directory }) => {"
        ]);
        assert_eq!(exports(PLUGIN_2), ["export default { id: \"atuin\", setup };"]);
    }

    /// Whether `node` is here and runs TypeScript as it is.
    fn node_runs_typescript() -> bool {
        std::process::Command::new("node")
            .args(["-e", "process.exit(process.features.typescript ? 0 : 1)"])
            .status()
            .is_ok_and(|status| status.success())
    }

    #[cfg(unix)]
    #[rstest]
    fn both_plugins_deliver_interrupts_only_for_opted_in_sessions() {
        use std::os::unix::fs::PermissionsExt;
        if !node_runs_typescript() {
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let stub = dir.path().join("atuin");
        std::fs::write(
            &stub,
            r#"#!/bin/sh
[ "$*" = "hook opencode" ] || exit 1
read -r payload || :
echo "$payload" >> calls
case "$payload" in
  *disabled*) exit 0 ;;
  *UserPromptSubmit*private-canary*) echo '{}' ;;
  *PreToolUse*) echo '{"hookSpecificOutput":{"additionalContext":"related"}}' ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.path().join("v1.ts"), PLUGIN_1).unwrap();
        std::fs::write(dir.path().join("v2.ts"), PLUGIN_2).unwrap();
        std::fs::write(dir.path().join("driver.mts"), r#"import assert from "node:assert/strict";
import { AtuinPlugin } from "./v1.ts";
import v2 from "./v2.ts";
const directory = process.cwd();
const one = await AtuinPlugin({ directory });
const hooks = {};
const add = (kind) => (name, fn) => { (hooks[kind + name] ??= []).push(fn); };
v2.setup({
  session: { get: async () => ({location: {directory}}), hook: add("session") },
  tool: { hook: add("tool") }, shell: { hook: add("shell") }
});
for (const sessionID of ["active","disabled"]) {
  const parts = [{ type: "text", text: "private-canary" }];
  await one["chat.message"]({sessionID}, {parts});
  const output = {output: "tool"};
  await one["tool.execute.after"]({sessionID,tool:"read"}, output);
  assert.equal(output.output, sessionID === "active" ? "tool\n\nrelated" : "tool");
  const prompt = {text: "private-canary"};
  for (const fn of hooks.sessionprompt) await fn({sessionID, prompt});
  const result = {content: []};
  for (const fn of hooks["toolexecute.after"]) await fn({sessionID,tool:"read",status:"completed",result});
  assert.deepEqual(result.content, sessionID === "active" ? [{type:"text",text:"related"}] : []);
}
"#).unwrap();
        let path = crate::env::var("PATH").unwrap_or_default();
        let ran = std::process::Command::new("node")
            .arg("driver.mts")
            .current_dir(dir.path())
            .env("PATH", format!("{}:{path}", dir.path().display()))
            .env_remove("ATUIN_INTERRUPT_EVALUATOR")
            .output()
            .unwrap();
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
        // The prompt hook asks for desktop context once for each session.
        let desktop_context_calls = if cfg!(feature = "prompt-hook") {
            2
        } else {
            0
        };
        assert_eq!(calls.lines().count(), 6 + desktop_context_calls);
    }

    /// A fake opencode 2 driving the plugin through its hooks as opencode calls them for a shell
    /// call (`execute.before`, `create.before`, `execute.after`): one call per way a call ends.
    const DRIVER: &str = r#"
import plugin from "./atuin.ts";
const hooks = {};
const add = (kind) => (name, fn) => { (hooks[`${kind}.${name}`] ??= []).push(fn); };
plugin.setup({ session: { hook: add("session") }, tool: { hook: add("tool") }, shell: { hook: add("shell") } });
const fire = async (name, payload) => { for (const fn of hooks[name] ?? []) await fn(payload); };
async function call(id, command, after) {
    await fire("tool.execute.before", { tool: "shell", id, input: { command, description: `about ${id}` } });
    const shell = { command, cwd: "." };
    await fire("shell.create.before", shell);
    shell.cwd = process.cwd();
    await fire("tool.execute.after", { tool: "shell", id, input: { command }, ...after });
}
const done = (metadata) => ({ status: "completed", result: { content: [], metadata } });
await call("c1", "true", done({ status: "completed", truncated: false, exit: 0 }));
await call("c2", "false", done({ status: "completed", truncated: false, exit: 1 }));
await call("c3", "sleep 999", done({ status: "completed", truncated: false, timeout: true, signal: "SIGTERM" }));
await call("c4", "npm run dev", done({ status: "running", truncated: false, shellID: "sh_1" }));
await call("c5", "rm -rf x", { status: "error", error: new Error("denied") });
await fire("tool.execute.after", { tool: "read", id: "c6", status: "completed", result: {} });
"#;

    /// The opencode 2 plugin records each shell command that ended, with its exit code (a
    /// timeout's 124); not one left running in the background, nor one that was denied.
    #[cfg(unix)]
    #[rstest]
    fn the_opencode_2_plugin_records_commands_that_ended() {
        use std::os::unix::fs::PermissionsExt;
        if !node_runs_typescript() {
            eprintln!("skipped: no node that runs TypeScript");
            return;
        }
        // next to the test binary: CI's temporary directory is mounted without exec
        let exe = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let log = dir.path().join("atuin.log");
        let stub = dir.path().join("atuin");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\necho \"$@\" >> {log}\n[ \"$2\" = start ] && echo h_1\nexit 0\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.path().join("atuin.ts"), PLUGIN_2).unwrap();
        std::fs::write(dir.path().join("driver.mts"), DRIVER).unwrap();
        let path = crate::env::var("PATH").unwrap_or_default();

        let ran = std::process::Command::new("node")
            .arg("driver.mts")
            .current_dir(dir.path())
            .env("PATH", format!("{}:{path}", dir.path().display()))
            .output()
            .unwrap();
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));

        let calls: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| match line.split_once(" --duration ") {
                // how long it took is not the test's business
                Some((before, nanos)) => {
                    assert!(nanos.parse::<u64>().is_ok(), "{line}");
                    format!("{before} --duration _")
                }
                None => line.to_owned(),
            })
            .collect();
        let start = |id: &str, command: &str| {
            format!(
                "history start --author opencode --author-kind agent --intent about {id} -- \
                 {command}"
            )
        };
        let end = |exit: i32| format!("history end h_1 --exit {exit} --duration _");
        assert_eq!(calls, [
            start("c1", "true"),
            end(0),
            start("c2", "false"),
            end(1),
            start("c3", "sleep 999"),
            end(124),
        ]);
    }

    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn the_plugin_follows_the_major_version_and_stays_removable() {
        use std::os::unix::fs::PermissionsExt;

        use crate::env::mock::MockEnv;

        const PLUGIN_1_EXPORT: &str = "export const AtuinPlugin";
        const PLUGIN_2_EXPORT: &str = r#"export default { id: "atuin", setup };"#;

        let exe = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let env = MockEnv::install();
        env.set("XDG_CONFIG_HOME", dir.path().join("config"));

        let stub = dir.path().join("opencode");
        let write_stub = |version: &str| {
            std::fs::write(&stub, format!("#!/bin/sh\necho '{version}'\n")).unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        };

        let history = |history| HookSet {
            history,
            prompt: false,
        };
        write_stub("1.18.32");
        assert_eq!(Opencode.hooks().await.unwrap(), history(false));
        Opencode::install_plugin_for(&stub).await.unwrap();
        assert_eq!(Opencode.hooks().await.unwrap(), history(true));
        let installed = plugin_path();
        assert!(std::fs::read_to_string(&installed).unwrap().contains(PLUGIN_1_EXPORT));

        // Upgrading opencode to 2.x leaves the 1.x plugin detectable for removal while
        // reinstalling replaces it with the 2.x plugin shape.
        write_stub("opencode v2.4.3");
        assert_eq!(Opencode.hooks().await.unwrap(), history(true));
        Opencode::install_plugin_for(&stub).await.unwrap();
        assert_eq!(Opencode.hooks().await.unwrap(), history(true));
        assert!(std::fs::read_to_string(&installed).unwrap().contains(PLUGIN_2_EXPORT));

        // Removing the plugin leaves no hooks behind.
        assert_eq!(
            Opencode.change_hooks(HookChanges::exactly(HookSet::NONE)).await.unwrap(),
            HookSet::NONE
        );
        assert_eq!(Opencode.hooks().await.unwrap(), history(false));
    }
}
