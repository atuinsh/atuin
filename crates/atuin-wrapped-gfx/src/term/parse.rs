//! A byte-at-a-time parser for keys and terminal answers (04-detection.md §4.5, 11 §11.1).
//!
//! Every complete sequence becomes a key, an answer, or nothing; no key ever comes from part of
//! one. An `ESC` straight before an answer is the Escape key, since the frame fences keep answers
//! coming; before a key, `ESC ESC` is the key's Alt prefix. An `ESC` inside a string aborts it
//! unless `\` follows (as in xterm), so the bytes after it start a new sequence. A string or CSI
//! that outgrows its limit is still read to its end and then dropped, so its tail never turns into
//! keys. Pastes (`CSI 200~` to `CSI 201~`) are dropped whole by matching the end marker byte by
//! byte, whatever the paste holds. Ground decodes UTF-8; a sequence broken by a byte that can't
//! continue it is dropped whole, and that byte starts afresh.

use std::num::NonZeroU16;
use std::time::{Duration, Instant};

use super::WindowSize;
use crate::size::{Grid, PixelSize};

#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    Key(Key),
    Answer(Answer),
}

/// A key as the viewer pressed it (design 08 §8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Escape,
    Left,
    Right,
    Up,
    Down,
    /// A control byte: `Ctrl(b'c')` for 0x03, `Ctrl(b'\\')` for 0x1c, `Ctrl(b'z')` for 0x1a.
    Ctrl(u8),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// `APC G i=..[,p=..];OK|CODE:text ST`
    Kitty(KittyAnswer),
    /// `CSI ? Ps (; Ps)* c`
    Da1 {
        attrs: Vec<u16>,
    },
    /// `CSI > Pp ; Pv ; Pc c`
    Da2 {
        params: Vec<u16>,
    },
    /// `DCS >| text ST`
    Version(String),
    /// `CSI 6 ; h ; w t`
    CellSize {
        width: u16,
        height: u16,
    },
    /// `CSI 4 ; h ; w t`
    TextArea {
        width: u16,
        height: u16,
    },
    /// `CSI 48 ; rows ; cols ; hpx ; wpx t`
    Resized(WindowSize),
    /// `CSI ? mode ; value $y`
    Mode {
        mode: u16,
        value: u8,
    },
    /// `CSI ? Pi ; Ps ; Pv... S`
    Graphics {
        item: u16,
        status: u16,
        values: Vec<u16>,
    },
    /// `CSI 0 n`
    Status,
    /// `OSC 1337;ReportCellSize=h;w;scale ST|BEL`
    ITermCellSize {
        height: f32,
        width: f32,
        scale: f32,
    },
    /// `CSI I`, `CSI O`
    Focus(Focus),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyAnswer {
    pub id: u32,
    pub placement: Option<u32>,
    pub reply: Result<(), KittyError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    In,
    Out,
}

/// Whether a DECRPM value means "supported": 1 (set) or 2 (reset).
#[must_use]
pub const fn mode_supported(value: u8) -> bool {
    matches!(value, 1 | 2)
}

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
/// How long a lone `ESC` waits for the rest of a sequence before it is the Escape key.
const LONE_ESC: Duration = Duration::from_millis(50);
/// How long an unfinished sequence may take, from its `ESC` (a paste: from its last byte).
const STALE: Duration = Duration::from_secs(1);
const MAX_STRING_BYTES: usize = 64 * 1024;
const MAX_CSI_BYTES: usize = 256;
const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StringKind {
    Dcs,
    Apc,
    Osc,
    /// SOS and PM: read to their end and dropped.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum State {
    #[default]
    Ground,
    Esc,
    Ss3,
    /// `overflow`: longer than [`MAX_CSI_BYTES`], dropped at its final byte.
    Csi {
        overflow: bool,
    },
    /// `overflow`: longer than [`MAX_STRING_BYTES`], dropped at its terminator.
    String {
        kind: StringKind,
        overflow: bool,
    },
    StringEsc {
        kind: StringKind,
        overflow: bool,
    },
    /// `matched`: how many bytes of [`PASTE_END`] were just seen.
    Paste {
        matched: usize,
    },
    /// A UTF-8 character in ground: `buf` holds its bytes so far, `need` more must follow.
    Utf8 {
        need: u8,
    },
}

/// Keys and answers from the terminal's input, fed in whatever pieces `read` returns.
#[derive(Debug, Default)]
pub struct Parser {
    state: State,
    /// The pending sequence's bytes after its introducer.
    buf: Vec<u8>,
    /// When the pending sequence's `ESC` arrived, or a paste's last byte; `None` in ground.
    since: Option<Instant>,
    /// Whether another `ESC` came straight before the pending sequence's `ESC`.
    escape_before: bool,
}

impl Parser {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds bytes read at `now`, appending each complete key or answer to `out`.
    pub fn feed(&mut self, bytes: &[u8], now: Instant, out: &mut Vec<Parsed>) {
        self.tick(now, out);
        for &byte in bytes {
            self.step(byte, now, out);
        }
    }

    /// Turns a lone ESC older than 50 ms into `Key::Escape` and drops sequences older than 1 s.
    pub fn tick(&mut self, now: Instant, out: &mut Vec<Parsed>) {
        let Some(deadline) = self.deadline() else {
            return;
        };
        if now < deadline {
            return;
        }
        if self.state == State::Esc {
            out.push(Parsed::Key(Key::Escape));
        }
        self.reset();
    }

    /// When `tick` must next run, if something is pending.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        let since = self.since?;
        let wait = match self.state {
            State::Ground => return None,
            State::Esc => LONE_ESC,
            State::Ss3
            | State::Csi { .. }
            | State::String { .. }
            | State::StringEsc { .. }
            | State::Paste { .. }
            | State::Utf8 { .. } => STALE,
        };
        Some(since.checked_add(wait).unwrap_or(since))
    }

    fn reset(&mut self) {
        self.state = State::Ground;
        self.buf.clear();
        self.since = None;
        self.escape_before = false;
    }

    /// Ends the pending sequence as `parsed`. The `ESC` before an answer's own `ESC` is the
    /// Escape key; before a key's, it is the key's Alt prefix, as in rxvt's `ESC ESC [ A`.
    fn finish(&mut self, parsed: Option<Parsed>, out: &mut Vec<Parsed>) {
        if self.escape_before && matches!(parsed, Some(Parsed::Answer(_))) {
            out.push(Parsed::Key(Key::Escape));
        }
        self.reset();
        out.extend(parsed);
    }

    fn step(&mut self, byte: u8, now: Instant, out: &mut Vec<Parsed>) {
        match self.state {
            State::Ground => self.ground(byte, now, out),
            State::Esc => self.after_esc(byte, now),
            State::Ss3 => {
                self.reset();
                match byte {
                    ESC => self.begin_escape(now),
                    _ => out.extend(arrow(byte).map(Parsed::Key)),
                }
            }
            State::Csi { overflow } => self.csi(byte, overflow, now, out),
            State::String { kind, overflow } => self.string(byte, kind, overflow, out),
            State::StringEsc { kind, overflow } => {
                if byte == b'\\' {
                    let body = std::mem::take(&mut self.buf);
                    let answer = (!overflow).then(|| string_answer(kind, &body)).flatten();
                    self.finish(answer.map(Parsed::Answer), out);
                } else {
                    // xterm aborts a string at any other escape; the byte starts the next one.
                    self.buf.clear();
                    self.after_esc(byte, now);
                }
            }
            State::Paste { matched } => self.paste(byte, matched, now),
            State::Utf8 { need } => self.utf8(byte, need, now, out),
        }
    }

    fn ground(&mut self, byte: u8, now: Instant, out: &mut Vec<Parsed>) {
        if byte == ESC {
            self.begin_escape(now);
            return;
        }
        if let Some(need) = utf8_continuations(byte) {
            self.buf.clear();
            self.buf.push(byte);
            self.state = State::Utf8 { need };
            self.since = Some(now);
            return;
        }
        out.extend(key_for(byte).map(Parsed::Key));
    }

    /// A byte after a UTF-8 lead byte. Overlong forms and surrogates fail `from_utf8` and are
    /// dropped like a broken sequence.
    fn utf8(&mut self, byte: u8, need: u8, now: Instant, out: &mut Vec<Parsed>) {
        if !matches!(byte, 0x80..=0xbf) {
            self.reset();
            self.ground(byte, now, out);
            return;
        }
        self.buf.push(byte);
        if need > 1 {
            self.state = State::Utf8 { need: need - 1 };
            return;
        }
        let char = std::str::from_utf8(&self.buf).ok().and_then(|text| text.chars().next());
        self.reset();
        out.extend(char.map(|char| Parsed::Key(Key::Char(char))));
    }

    fn begin_escape(&mut self, now: Instant) {
        self.buf.clear();
        self.state = State::Esc;
        self.since = Some(now);
        self.escape_before = false;
    }

    /// The byte after an `ESC`, whether that `ESC` came in ground or ended a string.
    fn after_esc(&mut self, byte: u8, now: Instant) {
        let string = |kind| State::String {
            kind,
            overflow: false,
        };
        self.state = match byte {
            b'[' => State::Csi { overflow: false },
            b'O' => State::Ss3,
            b'P' => string(StringKind::Dcs),
            b'_' => string(StringKind::Apc),
            b']' => string(StringKind::Osc),
            b'X' | b'^' => string(StringKind::Other),
            ESC => {
                self.begin_escape(now);
                self.escape_before = true;
                return;
            }
            // Alt and a key: a complete sequence that does nothing.
            _ => return self.reset(),
        };
    }

    fn csi(&mut self, byte: u8, overflow: bool, now: Instant, out: &mut Vec<Parsed>) {
        match byte {
            0x40..=0x7e => {
                let body = std::mem::take(&mut self.buf);
                if overflow {
                    return self.reset();
                }
                if body == b"200" && byte == b'~' {
                    self.reset();
                    self.state = State::Paste { matched: 0 };
                    self.since = Some(now);
                    return;
                }
                self.finish(csi_event(&body, byte), out);
            }
            0x20..=0x3f if overflow => {}
            0x20..=0x3f if self.buf.len() >= MAX_CSI_BYTES => {
                self.buf.clear();
                self.state = State::Csi { overflow: true };
            }
            0x20..=0x3f => self.buf.push(byte),
            ESC => self.begin_escape(now),
            // C0 controls, DEL and high bytes inside a CSI are dropped, never keys.
            _ => {}
        }
    }

    fn string(&mut self, byte: u8, kind: StringKind, overflow: bool, out: &mut Vec<Parsed>) {
        match byte {
            ESC => self.state = State::StringEsc { kind, overflow },
            // Terminal.app ends OSC answers with BEL.
            BEL if kind == StringKind::Osc => {
                let body = std::mem::take(&mut self.buf);
                let answer = (!overflow).then(|| string_answer(kind, &body)).flatten();
                self.finish(answer.map(Parsed::Answer), out);
            }
            _ if overflow => {}
            _ if self.buf.len() >= MAX_STRING_BYTES => {
                self.buf = Vec::new();
                self.state = State::String {
                    kind,
                    overflow: true,
                };
            }
            _ => self.buf.push(byte),
        }
    }

    fn paste(&mut self, byte: u8, matched: usize, now: Instant) {
        self.since = Some(now);
        let matched = if PASTE_END.get(matched) == Some(&byte) {
            matched + 1
        } else {
            usize::from(byte == ESC)
        };
        if matched == PASTE_END.len() {
            self.reset();
        } else {
            self.state = State::Paste { matched };
        }
    }
}

/// How many continuation bytes follow a UTF-8 lead byte; `None` for ASCII, a continuation byte,
/// or a byte no UTF-8 character starts with.
const fn utf8_continuations(byte: u8) -> Option<u8> {
    match byte {
        0xc2..=0xdf => Some(1),
        0xe0..=0xef => Some(2),
        0xf0..=0xf4 => Some(3),
        _ => None,
    }
}

/// The key an ASCII byte in ground is; other bytes are no key on their own.
fn key_for(byte: u8) -> Option<Key> {
    Some(match byte {
        b'\r' | b'\n' => Key::Enter,
        0x7f | 0x08 => Key::Backspace,
        b'\t' => Key::Char('\t'),
        0x1c => Key::Ctrl(b'\\'),
        0x00..=0x1f => Key::Ctrl(b'`' + byte),
        0x20..=0x7e => Key::Char(char::from(byte)),
        0x80..=0xff => return None,
    })
}

/// The arrow a `CSI` or `SS3` final byte names.
const fn arrow(last: u8) -> Option<Key> {
    Some(match last {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'C' => Key::Right,
        b'D' => Key::Left,
        _ => return None,
    })
}

/// A complete `CSI body final`: an arrow, focus, or an answer.
fn csi_event(body: &[u8], last: u8) -> Option<Parsed> {
    let (prefix, rest) = match body.split_first() {
        Some((&marker @ (b'<' | b'=' | b'>' | b'?'), rest)) => (Some(marker), rest),
        _ => (None, body),
    };
    let split = rest.iter().position(|b| (0x20..=0x2f).contains(b)).unwrap_or(rest.len());
    let (params, intermediates) = rest.split_at(split);
    if intermediates.iter().any(|b| !(0x20..=0x2f).contains(b)) {
        return None;
    }
    let fields = fields(params)?;
    let answer = match (prefix, intermediates, last) {
        (None, b"", b'A' | b'B' | b'C' | b'D') if body.is_empty() => {
            return arrow(last).map(Parsed::Key);
        }
        (None, b"", b'I') if body.is_empty() => Answer::Focus(Focus::In),
        (None, b"", b'O') if body.is_empty() => Answer::Focus(Focus::Out),
        (Some(b'?'), b"", b'c') => Answer::Da1 {
            attrs: fields.into_iter().flatten().collect(),
        },
        (Some(b'>'), b"", b'c') => Answer::Da2 {
            params: fields.into_iter().flatten().collect(),
        },
        (None, b"", b't') => window_answer(&fields)?,
        (Some(b'?'), b"$", b'y') => match fields[..] {
            [Some(mode), Some(value)] => Answer::Mode {
                mode,
                value: u8::try_from(value).ok()?,
            },
            _ => return None,
        },
        (Some(b'?'), b"", b'S') => match fields[..] {
            [Some(item), Some(status), ref values @ ..] => Answer::Graphics {
                item,
                status,
                values: values.iter().copied().collect::<Option<_>>()?,
            },
            _ => return None,
        },
        (None, b"", b'n') if fields == [Some(0)] => Answer::Status,
        _ => return None,
    };
    Some(Parsed::Answer(answer))
}

/// `CSI 6;h;w t`, `CSI 4;h;w t` or `CSI 48;rows;cols;hpx;wpx t`.
fn window_answer(fields: &[Option<u16>]) -> Option<Answer> {
    Some(match *fields {
        [Some(6), Some(height), Some(width)] => Answer::CellSize { width, height },
        [Some(4), Some(height), Some(width)] => Answer::TextArea { width, height },
        [Some(48), Some(rows), Some(cols), Some(hpx), Some(wpx)] => Answer::Resized(WindowSize {
            grid: Grid {
                cols: NonZeroU16::new(cols)?,
                rows: NonZeroU16::new(rows)?,
            },
            px: PixelSize::new(wpx, hpx).ok(),
        }),
        _ => return None,
    })
}

/// Semicolon-separated numbers, `None` for an empty one; `None` overall when one isn't a `u16`.
fn fields(params: &[u8]) -> Option<Vec<Option<u16>>> {
    if params.is_empty() {
        return Some(Vec::new());
    }
    params
        .split(|&b| b == b';')
        .map(|field| {
            if field.is_empty() {
                return Some(None);
            }
            std::str::from_utf8(field).ok()?.parse().ok().map(Some)
        })
        .collect()
}

/// A complete DCS, APC or OSC string.
fn string_answer(kind: StringKind, body: &[u8]) -> Option<Answer> {
    match kind {
        StringKind::Apc => kitty_answer(body.strip_prefix(b"G")?).map(Answer::Kitty),
        StringKind::Dcs => {
            let text = body.strip_prefix(b">|")?;
            Some(Answer::Version(String::from_utf8_lossy(text).into_owned()))
        }
        StringKind::Osc => iterm_cell_size(body.strip_prefix(b"1337;ReportCellSize=")?),
        StringKind::Other => None,
    }
}

/// `i=<id>[,p=<placement>][,...];OK` or `...;<CODE>:<message>`.
fn kitty_answer(body: &[u8]) -> Option<KittyAnswer> {
    let text = String::from_utf8_lossy(body);
    let (keys, message) = text.split_once(';')?;
    let mut id = None;
    let mut placement = None;
    for pair in keys.split(',') {
        match pair.split_once('=')? {
            ("i", value) => id = Some(value.parse().ok()?),
            ("p", value) => placement = Some(value.parse().ok()?),
            _ => {}
        }
    }
    let reply = if message == "OK" {
        Ok(())
    } else {
        let (code, message) = message.split_once(':').unwrap_or((message, ""));
        Err(KittyError {
            code: code.to_owned(),
            message: message.trim_start().to_owned(),
        })
    };
    Some(KittyAnswer {
        id: id?,
        placement,
        reply,
    })
}

/// `h;w;scale` in points; a missing scale means 1.
fn iterm_cell_size(body: &[u8]) -> Option<Answer> {
    let text = std::str::from_utf8(body).ok()?;
    let parts: Vec<f32> = text.split(';').map(str::parse).collect::<Result<_, _>>().ok()?;
    let (height, width, scale) = match parts[..] {
        [height, width] => (height, width, 1.0),
        [height, width, scale] => (height, width, scale),
        _ => return None,
    };
    Some(Answer::ITermCellSize {
        height,
        width,
        scale,
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const PRESS: &[u8] = b"\x1b";
    const DA1_ANSWER: &[u8] = b"\x1b[?62;22c";
    const KITTY_OK: &[u8] = b"\x1b_Gi=7;OK\x1b\\";
    /// Alt+Up and Alt+Escape in rxvt.
    const ALT_UP: &[u8] = b"\x1b\x1b[A";
    const ALT_ESCAPE: &[u8] = b"\x1b\x1b";

    fn da1() -> Parsed {
        Parsed::Answer(Answer::Da1 {
            attrs: vec![62, 22],
        })
    }

    fn kitty_ok() -> Parsed {
        Parsed::Answer(Answer::Kitty(KittyAnswer {
            id: 7,
            placement: None,
            reply: Ok(()),
        }))
    }

    /// Everything that `reads` give, each read `gap` after the last, and then a tick once every
    /// wait is over.
    fn parse(reads: &[&[u8]], gap: Duration) -> Vec<Parsed> {
        let mut parser = Parser::new();
        let mut out = Vec::new();
        let mut now = Instant::now();
        for read in reads {
            parser.feed(read, now, &mut out);
            now += gap;
        }
        parser.tick(now + STALE, &mut out);
        out
    }

    #[rstest]
    #[case::alone(&[PRESS], vec![Parsed::Key(Key::Escape)])]
    #[case::before_da1(&[PRESS, DA1_ANSWER], vec![Parsed::Key(Key::Escape), da1()])]
    #[case::before_kitty(&[PRESS, KITTY_OK], vec![Parsed::Key(Key::Escape), kitty_ok()])]
    #[case::after_da1(&[DA1_ANSWER, PRESS], vec![da1(), Parsed::Key(Key::Escape)])]
    #[case::alt_up(&[ALT_UP], vec![Parsed::Key(Key::Up)])]
    #[case::alt_escape(&[ALT_ESCAPE], vec![Parsed::Key(Key::Escape)])]
    fn escape(
        #[case] reads: &[&[u8]],
        #[case] expected: Vec<Parsed>,
        #[values(Duration::ZERO, Duration::from_millis(10))] gap: Duration,
    ) {
        assert_eq!(parse(reads, gap), expected);
    }
}
