use std::io::{self, Write};

use atuin_client::settings::Tmux;
use atuin_common::env;

use super::StaticInitOptions;
use crate::shell::BASH;

fn write_tmux_config<W: Write>(writer: &mut W, tmux: &Tmux) -> io::Result<()> {
    if tmux.enabled {
        writeln!(writer, "export ATUIN_TMUX_POPUP_WIDTH='{}'", tmux.width)?;
        writeln!(writer, "export ATUIN_TMUX_POPUP_HEIGHT='{}'", tmux.height)
    } else {
        writeln!(writer, "export ATUIN_TMUX_POPUP=false")
    }
}

fn write_static_init<W: Write>(writer: &mut W, options: &StaticInitOptions<'_>) -> io::Result<()> {
    let (bind_ctrl_r, bind_up_arrow, bind_ai_resume) = if env::var("ATUIN_NOBIND").is_ok() {
        (false, false, false)
    } else {
        (
            options.enable_ctrl_r,
            options.enable_up_arrow,
            cfg!(feature = "ai") && options.enable_ai_resume,
        )
    };

    writeln!(writer, "{} && {{", BASH.include_guard)?;

    if env::var_os("ATUIN_NO_BUILTIN_PREEXEC").is_none_or(|s| s.is_empty()) {
        writeln!(writer, "# Set ATUIN_NO_BUILTIN_PREEXEC=1 to disable loading bash-preexec")?;
        writeln!(writer, "__atuin_load_builtin_preexec() {{")?;
        for line in BASH.preexec.lines() {
            writeln!(writer, "    {line}")?;
        }
        writeln!(writer, "}}")?;
    }

    write_tmux_config(writer, options.tmux)?;
    writeln!(writer, "__atuin_bind_ctrl_r={bind_ctrl_r}")?;
    writeln!(writer, "__atuin_bind_up_arrow={bind_up_arrow}")?;
    writeln!(writer, "__atuin_bind_ai_resume={bind_ai_resume}")?;
    writeln!(writer, "{}", BASH.main)?;

    writeln!(writer, "}}") // end include guard
}

pub fn init_static(options: &StaticInitOptions<'_>) {
    if let Err(e) = write_static_init(&mut io::stdout().lock(), options) {
        // This function used to use `println!`, which panics on write failure with this same
        // message. Using a locked `Stdout` object is faster, but `write!` returns an error rather
        // than panicking, so we manually panic here to keep the same behavior.
        panic!("failed printing to stdout: {e}");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::process::Command;

    use rstest::rstest;

    use super::*;

    fn tmux_disabled() -> Tmux {
        Tmux {
            enabled: false,
            width: "80%".to_owned(),
            height: "60%".to_owned(),
        }
    }

    fn run_bash_init(args: &[&str], prelude: &str, epilogue: &str) -> std::process::Output {
        let mut script = Vec::new();
        let tmux = tmux_disabled();
        let options = StaticInitOptions {
            enable_up_arrow: true,
            enable_ctrl_r: true,
            enable_ai_resume: true,
            tmux: &tmux,
        };
        write_static_init(&mut script, &options).unwrap();
        let init_script = String::from_utf8(script).unwrap();

        let wrapper = format!(
            "atuin() {{ if [[ \"$1\" == uuid ]]; then echo test-uuid; fi; \
             }}\n{prelude}\n{init_script}\n{epilogue}\n"
        );

        Command::new("bash")
            .args(args)
            .env("ATUIN_NO_BUILTIN_PREEXEC", "1")
            .arg(&wrapper)
            .output()
            .expect("failed to run bash")
    }

    #[rstest]
    #[case::noediting(&["--noediting", "--norc", "--noprofile", "-ic"], "")]
    #[case::line_editing_disabled(&["--norc", "--noprofile", "-ic"], "set +o emacs +o vi")]
    fn skips_bindings_when_line_editing_disabled(#[case] args: &[&str], #[case] prelude: &str) {
        let output = run_bash_init(
            args,
            prelude,
            "printf 'init=%s pre_bind=%s\\n' \"${__atuin_initialized-unset}\" \
             \"${__atuin_pre_bind_done-unset}\"",
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "stderr: {stderr}");
        assert!(!stderr.contains("bind:"), "unexpected bind warning on stderr: {stderr}");
        assert!(stdout.contains("init=true pre_bind=unset"), "stdout: {stdout}");
    }

    #[test]
    fn binds_keys_when_line_editing_enabled() {
        let output = run_bash_init(
            &["--norc", "--noprofile", "-ic"],
            "set -o emacs",
            "printf 'pre_bind=%s\\n' \"${__atuin_pre_bind_done-unset}\"; bind -m emacs -s",
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "stderr: {stderr}");
        assert!(!stderr.contains("bind:"), "unexpected bind warning on stderr: {stderr}");
        assert!(stdout.contains("pre_bind=true"), "stdout: {stdout}");
        assert!(stdout.contains("\\C-r"), "stdout: {stdout}");
    }
}
