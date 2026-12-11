//! Questions the proxy asks the user over the whole screen, between two commands.
//!
//! Something outside the proxy may need the user to decide, such as whether to trust a project's
//! config file. An [`Asker`] hands the proxy its question. The proxy asks once a command ends, so
//! no program draws on the screen, and asks on the alternate screen, so the screen comes back as
//! it was. The child's output waits for the answer.
//!
//! The user confirms by typing the question's word and Enter, so no stray key confirms. Keys
//! pressed in the first second are dropped, as the user meant them for the shell.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::parser::{Event, Output};

/// Look up a message in the user's language.
macro_rules! fl {
    ($($args:tt)+) => {
        atuin_common::i18n::fl!(crate::i18n::LOADER; $($args)+)
    };
}

/// Asks the user something between commands, on the proxy's behalf.
pub trait Asker: Send {
    /// The next question waiting for the user, if one is. The proxy calls it on its I/O thread
    /// each time a command ends, so it must be quick when nothing changed.
    fn next(&mut self) -> Option<Question>;

    /// Hands over the user's answer to the question [`Self::next`] last returned.
    fn answer(&mut self, answer: Answer);
}

/// What the user is asked. The proxy shows the text as it is, so it holds no escape codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// What the banner says above the question.
    pub title: String,
    /// The question, a line each.
    pub lines: Vec<String>,
    /// What the user may view before answering, a line each, such as the file in question.
    pub detail: Vec<String>,
    /// What the user types to confirm.
    pub word: String,
}

/// How the user answered a [`Question`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// They typed the question's word.
    Confirmed,
    /// They refused, and don't want to be asked again.
    Refused,
    /// They put the question off.
    Later,
}

/// The proxy's side of an [`Asker`]: the question on the screen, if one is, and the child's output
/// held back while it is.
pub struct Questions {
    asker: Box<dyn Asker>,
    banner: Option<Banner>,
    held: Vec<Output>,
    held_bytes: usize,
    /// Whether a banner is up, which the task reading the user's keys sends them here by.
    up: Arc<AtomicBool>,
}

/// What the user's keys did to the banner.
pub enum Keyed {
    /// The banner stays up, drawn anew as given.
    Drawn(Vec<u8>),
    /// The banner closed: write what's given, then the output held while it was up.
    Closed(&'static [u8], Vec<Output>),
}

impl Questions {
    /// The most output held while a banner is up, past which the proxy stops reading the child's
    /// output until it closes.
    const MAX_HELD_BYTES: usize = 1024 * 1024;

    /// The proxy's side of `asker`. `up` says when keys go to the banner.
    pub fn new(asker: Box<dyn Asker>, up: Arc<AtomicBool>) -> Self {
        Self {
            asker,
            banner: None,
            held: Vec::new(),
            held_bytes: 0,
            up,
        }
    }

    pub const fn is_up(&self) -> bool {
        self.banner.is_some()
    }

    /// Whether the output held while the banner is up is all the proxy holds.
    pub const fn is_full(&self) -> bool {
        self.held_bytes >= Self::MAX_HELD_BYTES
    }

    /// Holds `output` until the banner closes.
    pub fn hold(&mut self, output: Output) {
        self.held_bytes += output.data().len();
        self.held.push(output);
    }

    /// Opens a banner for the asker's next question, if `output`, just written, ends a command
    /// where the proxy's own bytes may follow. Returns what to write to show it.
    pub fn ask_after(&mut self, output: &Output, size: (u16, u16)) -> Option<Vec<u8>> {
        let ends_a_command =
            output.chunks().any(|chunk| matches!(chunk.event, Event::OutputEnd(_)));
        if self.is_up() || !ends_a_command || output.ends_mid_escape_code_or_char() {
            return None;
        }
        let banner = Banner::new(self.asker.next()?, Instant::now());
        let mut shown = Banner::ENTER.to_vec();
        shown.extend(banner.draw(size.0, size.1));
        self.banner = Some(banner);
        self.up.store(true, Ordering::Release);
        Some(shown)
    }

    /// The banner drawn anew for a screen of `size`, if one is up.
    pub fn redraw(&self, size: (u16, u16)) -> Option<Vec<u8>> {
        self.banner.as_ref().map(|banner| banner.draw(size.0, size.1))
    }

    /// Reads the user's keys, which the banner answers or is drawn anew for, on a screen of `size`.
    pub fn key(&mut self, input: &[u8], size: (u16, u16)) -> Option<Keyed> {
        let banner = self.banner.as_mut()?;
        let Some(answer) = banner.key(input, Instant::now()) else {
            return Some(Keyed::Drawn(banner.draw(size.0, size.1)));
        };
        self.asker.answer(answer);
        self.close()
    }

    /// Closes the banner, if one is up, without an answer: the child's output goes on.
    pub fn close(&mut self) -> Option<Keyed> {
        self.banner.take()?;
        self.up.store(false, Ordering::Release);
        self.held_bytes = 0;
        Some(Keyed::Closed(Banner::LEAVE, std::mem::take(&mut self.held)))
    }
}

/// A question on the screen.
#[derive(Debug)]
pub struct Banner {
    question: Question,
    opened: Instant,
    typed: String,
    viewing: bool,
}

impl Banner {
    /// Switches to the alternate screen, which keeps the user's screen to come back to.
    pub const ENTER: &[u8] = b"\x1b[?1049h";

    /// Switches back to the user's screen, as it was.
    pub const LEAVE: &[u8] = b"\x1b[?1049l";

    /// How long after the banner opens the keys pressed are dropped.
    const DEAF_FOR: Duration = Duration::from_secs(1);

    /// The longest the word typed may grow: no word is longer.
    const MAX_TYPED: usize = 64;

    pub fn new(question: Question, opened: Instant) -> Self {
        Self {
            question,
            opened,
            typed: String::new(),
            viewing: false,
        }
    }

    /// The answer the user's `input` gives, read at `now`, if it gives one.
    pub fn key(&mut self, input: &[u8], now: Instant) -> Option<Answer> {
        if now < self.opened + Self::DEAF_FOR {
            return None;
        }
        let mut bytes = input.iter().copied().peekable();
        while let Some(byte) = bytes.next() {
            let answer = match byte {
                // An escape code is a key the banner doesn't take, such as an arrow. A lone escape
                // is the escape key.
                0x1b if bytes.peek() == Some(&b'[') => {
                    let _ = bytes.find(|byte| (0x40..=0x7e).contains(byte) && *byte != b'[');
                    None
                }
                0x1b if bytes.peek().is_none() => Some(Answer::Later),
                // Ctrl-C.
                0x03 => Some(Answer::Later),
                b'\r' | b'\n' => self.submit(),
                0x7f | 0x08 => {
                    self.typed.pop();
                    None
                }
                byte if byte.is_ascii_graphic() => self.press(char::from(byte)),
                _ => None,
            };
            if answer.is_some() {
                return answer;
            }
        }
        None
    }

    fn submit(&mut self) -> Option<Answer> {
        if self.typed == self.question.word {
            return Some(Answer::Confirmed);
        }
        self.typed.clear();
        None
    }

    /// A key that's a command when nothing's typed, and part of the word otherwise.
    fn press(&mut self, key: char) -> Option<Answer> {
        match key {
            'd' if self.typed.is_empty() => Some(Answer::Refused),
            'l' if self.typed.is_empty() => Some(Answer::Later),
            'v' if self.typed.is_empty() => {
                self.viewing = !self.viewing;
                None
            }
            key => {
                if self.typed.len() < Self::MAX_TYPED {
                    self.typed.push(key);
                }
                None
            }
        }
    }

    /// The banner as a screen of `cols` columns and `rows` rows shows it, drawn from its top.
    pub fn draw(&self, cols: u16, rows: u16) -> Vec<u8> {
        let cols = usize::from(cols).max(20);
        let rows = usize::from(rows).max(8);
        let mut screen = String::from("\x1b[0m\x1b[2J\x1b[H");
        let title = Self::fit(&format!(" ⚠  {}", self.question.title), cols);
        let _ = write!(screen, "\x1b[1;97;41m{title:<cols$}\x1b[0m\r\n\r\n");

        // The title, a blank line each side of the body, and two lines of footer.
        let room = rows.saturating_sub(6);
        let (body, footer) = if self.viewing {
            (&self.question.detail, fl!("question-viewing"))
        } else {
            (&self.question.lines, fl!("question-keys", word = self.question.word.clone()))
        };
        for line in body.iter().take(room) {
            let _ = write!(screen, "  {}\r\n", Self::fit(line, cols - 2));
        }
        if let Some(more) = body.len().checked_sub(room).filter(|more| *more > 0) {
            let more = fl!("question-more", count = more);
            let _ = write!(screen, "  \x1b[2m{}\x1b[0m\r\n", Self::fit(&more, cols - 2));
        }
        let _ = write!(screen, "\r\n\x1b[1m  {}\x1b[0m\r\n", Self::fit(&footer, cols - 2));
        let _ = write!(screen, "  > {}", self.typed);
        screen.into_bytes()
    }

    /// `line`, cut to `width` characters.
    fn fit(line: &str, width: usize) -> String {
        line.chars().take(width).collect()
    }
}

#[cfg(test)]
mod tests {
    use rstest::{fixture, rstest};

    use super::*;

    #[fixture]
    fn banner() -> Banner {
        let question = Question {
            title: "A config file asks to run a program".to_owned(),
            lines: vec!["/work/atuin.lua".to_owned()],
            detail: vec!["-- atuin:version=1".to_owned()],
            word: "trust".to_owned(),
        };
        Banner::new(question, Instant::now() - Banner::DEAF_FOR)
    }

    /// The keys the user presses, a read each, and the answer the last gives.
    #[rstest]
    #[case::typing_the_word(&["t", "r", "u", "s", "t", "\r"], Some(Answer::Confirmed))]
    #[case::pasting_the_word(&["\x1b[200~trust\x1b[201~\r"], Some(Answer::Confirmed))]
    #[case::the_word_without_enter(&["trust"], None)]
    #[case::another_word(&["trusty\r"], None)]
    #[case::a_word_cut_back_to_it(&["trusty", "\x7f", "\r"], Some(Answer::Confirmed))]
    #[case::refusing(&["d"], Some(Answer::Refused))]
    #[case::putting_off(&["l"], Some(Answer::Later))]
    #[case::escaping(&["\x1b"], Some(Answer::Later))]
    #[case::interrupting(&["\x03"], Some(Answer::Later))]
    #[case::an_arrow(&["\x1b[A"], None)]
    #[case::a_command_key_inside_the_word(&["tdl\r"], None)]
    #[case::viewing_the_detail(&["v"], None)]
    fn a_key_answers(#[case] reads: &[&str], #[case] expected: Option<Answer>) {
        let mut banner = banner();

        let answers: Vec<_> =
            reads.iter().map(|read| banner.key(read.as_bytes(), Instant::now())).collect();

        assert_eq!(answers.last().copied().flatten(), expected);
        assert!(answers.iter().rev().skip(1).all(Option::is_none), "{answers:?}");
    }

    /// A key the user meant for the shell, pressed as the banner opened, answers nothing.
    #[rstest]
    fn a_key_pressed_as_the_banner_opens_is_dropped() {
        let opened = Instant::now();
        let mut banner = Banner::new(banner().question, opened);

        assert_eq!(banner.key(b"d", opened), None);
        assert_eq!(banner.key(b"d", opened + Banner::DEAF_FOR), Some(Answer::Refused));
    }

    /// A word typed and submitted wrong starts over, so the user can type it again.
    #[rstest]
    fn a_wrong_word_starts_over(mut banner: Banner) {
        let now = Instant::now();

        assert_eq!(banner.key(b"trus\r", now), None);
        assert_eq!(banner.key(b"trust\r", now), Some(Answer::Confirmed));
    }

    #[rstest]
    fn the_banner_shows_the_question_and_then_the_detail(mut banner: Banner) {
        let question = String::from_utf8(banner.draw(80, 24)).expect("UTF-8");
        let _ = banner.key(b"v", Instant::now());
        let detail = String::from_utf8(banner.draw(80, 24)).expect("UTF-8");

        assert!(question.contains("/work/atuin.lua"), "{question}");
        assert!(!question.contains("-- atuin:version=1"), "{question}");
        assert!(detail.contains("-- atuin:version=1"), "{detail}");
    }

    /// Lines past the screen's height are counted, not drawn over the footer.
    #[rstest]
    fn a_detail_too_long_for_the_screen_is_cut(mut banner: Banner) {
        banner.question.detail = (0..100).map(|n| format!("line {n}")).collect();
        let _ = banner.key(b"v", Instant::now());

        let drawn = String::from_utf8(banner.draw(80, 24)).expect("UTF-8");

        assert!(drawn.contains("line 17"), "{drawn}");
        assert!(!drawn.contains("line 18"), "{drawn}");
        assert!(drawn.contains("82"), "{drawn}");
    }
}
