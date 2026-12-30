use std::fs::File;
use std::io::{self, IsTerminal as _, LineWriter, Write};

#[cfg(windows)]
use windows_sys::Win32::System::Console::{GetConsoleOutputCP, SetConsoleOutputCP};

use crate::panic::OnPanicAbort;

/// Writes to stdout, or to the terminal itself if stdout is captured.
///
/// This lets a TUI draw in a command substitution, such as `cmd=$(atuin search -i)`.
#[derive(Debug)]
pub enum Writer {
    Stdout(io::Stdout),
    Tty {
        file: LineWriter<File>,
        /// On Windows, the file takes bytes in the console's code page, and stdout takes UTF-8.
        _utf8: Utf8OutputGuard,
    },
}

impl Writer {
    const TTY: &str = if cfg!(windows) {
        "CONOUT$"
    } else {
        "/dev/tty"
    };

    pub fn new() -> io::Result<Self> {
        let stdout = io::stdout();
        if stdout.is_terminal() {
            return Ok(Self::Stdout(stdout));
        }
        Ok(Self::Tty {
            file: LineWriter::new(File::options().read(true).write(true).open(Self::TTY)?),
            _utf8: Utf8OutputGuard::enable(),
        })
    }
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Stdout(stdout) => stdout.write(buf),
            Self::Tty { file, .. } => file.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Stdout(stdout) => stdout.flush(),
            Self::Tty { file, .. } => file.flush(),
        }
    }
}

/// Keeps the Windows console's output code page at UTF-8 until dropped, or until a panic aborts the
/// process. Does nothing on other systems.
///
/// The code page belongs to the console, so other programs that share the console see it too.
#[must_use = "the code page changes back as soon as this is dropped"]
#[derive(Debug)]
pub struct Utf8OutputGuard {
    /// `None` if there is nothing to change back.
    initial: Option<u32>,
    _on_abort: Option<OnPanicAbort>,
}

impl Utf8OutputGuard {
    const UTF8: u32 = 65001;

    pub fn enable() -> Self {
        let initial = Self::code_page().filter(|&cp| cp != Self::UTF8);
        let on_abort =
            initial.map(|cp| OnPanicAbort::new(Box::new(move || Self::set_code_page(cp))));
        if initial.is_some() {
            Self::set_code_page(Self::UTF8);
        }
        Self {
            initial,
            _on_abort: on_abort,
        }
    }

    #[cfg(windows)]
    #[allow(unsafe_code, reason = "win32 GetConsoleOutputCP FFI")]
    fn code_page() -> Option<u32> {
        Some(unsafe { GetConsoleOutputCP() })
    }

    #[cfg(not(windows))]
    const fn code_page() -> Option<u32> {
        None
    }

    #[cfg(windows)]
    #[allow(unsafe_code, reason = "win32 SetConsoleOutputCP FFI")]
    fn set_code_page(cp: u32) {
        unsafe {
            SetConsoleOutputCP(cp);
        }
    }

    #[cfg(not(windows))]
    const fn set_code_page(_cp: u32) {}
}

impl Drop for Utf8OutputGuard {
    fn drop(&mut self) {
        if let Some(cp) = self.initial {
            Self::set_code_page(cp);
        }
    }
}
