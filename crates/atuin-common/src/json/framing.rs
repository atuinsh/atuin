//! Writing a run of values as one JSON array or as newline-delimited JSON.

use std::io::{self, Write};

use serde::Serialize;

/// How a [`JsonFramer`] lays out the values it writes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JsonFraming {
    /// One JSON document, `[{…},{…}]`, ended by a newline.
    Array,
    /// One value per line (NDJSON).
    Lines,
}

impl JsonFraming {
    const fn delimiters(self) -> Delimiters {
        match self {
            Self::Array => Delimiters {
                open: b"[",
                between: b",",
                after: b"",
                close: b"]\n",
            },
            Self::Lines => Delimiters {
                open: b"",
                between: b"",
                after: b"\n",
                close: b"",
            },
        }
    }
}

/// The bytes a [`JsonFraming`] writes around and between values.
#[derive(Clone, Copy, Debug)]
struct Delimiters {
    open: &'static [u8],
    between: &'static [u8],
    after: &'static [u8],
    close: &'static [u8],
}

/// Writes a run of values to `W`, laid out as a [`JsonFraming`].
#[must_use = "a JSON array stays open until `finish` is called"]
#[derive(Debug)]
pub struct JsonFramer<W> {
    out: W,
    delimiters: Delimiters,
    /// Whether a value has been written, so the next one needs a separator.
    written: bool,
}

impl<W: Write> JsonFramer<W> {
    /// Start a run on `out`.
    pub fn new(mut out: W, framing: JsonFraming) -> io::Result<Self> {
        let delimiters = framing.delimiters();
        out.write_all(delimiters.open)?;
        Ok(Self {
            out,
            delimiters,
            written: false,
        })
    }

    /// Write one value.
    ///
    /// A failed write keeps its [`io::ErrorKind`], so a caller can tell a closed pipe from a fault.
    pub fn write<T: Serialize + ?Sized>(&mut self, value: &T) -> io::Result<()> {
        if self.written {
            self.out.write_all(self.delimiters.between)?;
        }
        serde_json::to_writer(&mut self.out, value)?;
        self.out.write_all(self.delimiters.after)?;
        self.written = true;
        Ok(())
    }

    /// End the run.
    pub fn finish(mut self) -> io::Result<()> {
        self.out.write_all(self.delimiters.close)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::array_of_none(JsonFraming::Array, &[], "[]\n")]
    #[case::array_of_one(JsonFraming::Array, &[1], "[1]\n")]
    #[case::array_of_two(JsonFraming::Array, &[1, 2], "[1,2]\n")]
    #[case::lines_of_none(JsonFraming::Lines, &[], "")]
    #[case::lines_of_two(JsonFraming::Lines, &[1, 2], "1\n2\n")]
    fn frames_values(#[case] framing: JsonFraming, #[case] values: &[u32], #[case] expected: &str) {
        let mut out = Vec::new();
        let mut framer = JsonFramer::new(&mut out, framing).unwrap();
        for value in values {
            framer.write(value).unwrap();
        }
        framer.finish().unwrap();

        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }

    /// A pipe whose reader has gone away, as when the output is piped into `head`.
    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[rstest]
    fn a_closed_pipe_fails_as_broken_pipe() {
        let mut framer = JsonFramer::new(ClosedPipe, JsonFraming::Lines).unwrap();

        let err = framer.write(&1).unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    /// A writer that fails on the second write, i.e. the first value after the opening `[`.
    struct FailsOnFirstValue {
        out: std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
        calls: usize,
    }

    impl Write for FailsOnFirstValue {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.calls += 1;
            if self.calls == 2 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            self.out.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[rstest]
    fn a_failed_value_does_not_leave_a_separator() {
        let out = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let writer = FailsOnFirstValue {
            out: out.clone(),
            calls: 0,
        };
        let mut framer = JsonFramer::new(writer, JsonFraming::Array).unwrap();

        assert_eq!(framer.write(&1).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        framer.write(&2).unwrap();
        framer.finish().unwrap();

        assert_eq!(String::from_utf8(out.borrow().clone()).unwrap(), "[2]\n");
    }
}
