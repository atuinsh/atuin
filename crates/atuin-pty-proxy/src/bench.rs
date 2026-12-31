use std::num::NonZeroU16;

use crate::CaptureConfig;
use crate::parser::Parser;
use crate::screen::{Emulator, EmulatorOptions, Msg};

/// The parser and the emulator of a proxy, without the terminal and the shell.
pub struct Pipeline {
    parser: Parser,
    emulator: Emulator,
}

impl Pipeline {
    #[must_use]
    pub fn new(rows: NonZeroU16, cols: NonZeroU16, command_capture: Option<CaptureConfig>) -> Self {
        Self {
            parser: Parser::new(),
            emulator: Emulator::new(rows, cols, EmulatorOptions {
                command_capture,
                debug_markers: false,
            }),
        }
    }

    /// Follow `data`, the next read of the child's output.
    pub fn read(&mut self, data: &[u8]) {
        let output = self.parser.read(data.to_vec());
        self.emulator.handle_msg(Msg::Data(output));
    }

    /// The screen, as the proxy sends it to the search UI.
    #[must_use]
    pub fn encoded_screen(&self) -> Vec<u8> {
        self.emulator.encoded_screen()
    }
}
