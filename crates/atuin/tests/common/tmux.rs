use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::common::FreshEnv;
use crate::pty::PtyShell;

pub struct Tmux {
    pub pty: PtyShell,
    kill_server: Command,
}

impl Tmux {
    pub fn start(
        env: &FreshEnv,
        mut vars: BTreeMap<String, String>,
        set_clipboard: &str,
        program: &[&str],
    ) -> Option<Self> {
        if Command::new("tmux").arg("-V").stdout(Stdio::null()).status().is_err() {
            assert!(
                atuin_common::env::var_os("ATUIN_E2E_REQUIRE_SHELLS").is_none(),
                "missing tmux"
            );
            eprintln!("skipping: missing tmux");
            return None;
        }
        // tmux keeps its socket in this directory.
        let socket_dir = env.home().display().to_string();
        vars.insert("TMUX_TMPDIR".to_owned(), socket_dir.clone());

        let mut kill_server = Command::new("tmux");
        kill_server
            .arg("kill-server")
            .env_remove("TMUX")
            .env("TMUX_TMPDIR", socket_dir)
            .stderr(Stdio::null());

        let options = ["-f", "/dev/null", "start-server", ";", "set-option", "-s", "set-clipboard"];
        let session = [";", "new-session", "sh", "-c", "\"$@\"; exec sleep 60", "sh"];
        let args: Vec<_> = options
            .iter()
            .chain(&[set_clipboard])
            .chain(&session)
            .chain(program)
            .map(|&arg| arg.to_owned())
            .collect();
        Some(Self {
            pty: PtyShell::spawn(Path::new("tmux"), &args, env, &vars),
            kill_server,
        })
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let _ = self.kill_server.status();
    }
}
