/// The proxy's work on each read of the child's output, for the benchmarks.
#[cfg(unix)]
#[doc(hidden)]
pub mod bench;
#[cfg(unix)]
mod capture;
#[cfg(unix)]
mod debug;
#[cfg(unix)]
mod fish;
#[cfg(unix)]
mod foreground;
#[cfg(unix)]
mod i18n;
#[cfg(unix)]
mod parser;
#[cfg(unix)]
mod pty_proxy;
#[cfg(unix)]
mod rex;
#[cfg(unix)]
mod runtime;
#[cfg(unix)]
mod screen;
#[cfg(unix)]
mod title;

#[cfg(unix)]
pub use capture::{CaptureConfig, CommandCapture, CommandCaptureSink};
#[cfg(unix)]
pub use pty_proxy::{PtyProxy, Shell, current_shell_is_exempt, init_script};
#[cfg(unix)]
pub use rex::revive_reader;
#[cfg(unix)]
pub use screen::{is_pty_proxy_child, parent_socket_path};

#[cfg(not(unix))]
#[allow(dead_code)]
mod unsupported {
    use clap::{Args, Subcommand};

    #[derive(Args, Debug)]
    pub struct PtyProxy {
        /// Highlight `OSC 18188735` escape sequences used to mark the start and end of command
        /// output.
        #[arg(long)]
        debug_markers: bool,

        /// Path to the shell binary that atuin pty-proxy should spawn.
        /// Defaults to the system login shell. Only valid when no subcommand is given.
        #[arg(long, value_name = "PATH")]
        shell: Option<std::path::PathBuf>,

        #[command(subcommand)]
        cmd: Option<Cmd>,
    }

    #[derive(Subcommand, Debug)]
    enum Cmd {
        /// Print shell code to initialize atuin pty-proxy on shell startup
        Init(Init),
    }

    #[derive(Args, Debug)]
    struct Init {
        /// Shell to generate init for. If omitted, attempt auto-detection
        shell: Option<String>,
    }
}

#[cfg(not(unix))]
pub use unsupported::PtyProxy;
