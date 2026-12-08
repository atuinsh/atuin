//! Reading the words of a prompt: its phrases, its shouting, and how rude the profanity filter
//! rates it.

use std::ops::Range;

use rustrict::{Censor, Type};

/// The fewest letters that a text needs before it can count as shouting.
const SHOUT_MIN_LETTERS: usize = 12;

/// How rude the profanity filter rates a text, from least to most.
///
/// The filter also flags harmless technical words. For example, it rates "homoglyphs" as
/// moderately offensive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum FilterRating {
    #[display("clean")]
    Clean,
    #[display("mild")]
    Mild,
    #[display("moderate")]
    Moderate,
    #[display("severe")]
    Severe,
}

impl FilterRating {
    /// How rude the profanity filter rates `text`, counting profanity, offense and meanness.
    pub fn of(text: &str) -> Self {
        let rude = Type::PROFANE | Type::OFFENSIVE | Type::MEAN;
        let analysis = Censor::from_str(text).analyze();
        if analysis.is(rude & Type::SEVERE) {
            Self::Severe
        } else if analysis.is(rude & Type::MODERATE_OR_HIGHER) {
            Self::Moderate
        } else if analysis.is(rude & Type::MILD_OR_HIGHER) {
            Self::Mild
        } else {
            Self::Clean
        }
    }
}

/// Whether most of the letters of `text` are uppercase.
///
/// Words with an `_` or a digit are identifiers and constants, so they don't count.
pub fn is_shouting(text: &str) -> bool {
    let mut letters = 0;
    let mut upper = 0;
    let words =
        text.split_whitespace().filter(|word| !word.contains(|c: char| c == '_' || c.is_numeric()));
    for letter in words.flat_map(str::chars).filter(|c| c.is_alphabetic()) {
        letters += 1;
        upper += usize::from(letter.is_uppercase());
    }
    letters >= SHOUT_MIN_LETTERS && upper * 5 >= letters * 4
}

/// How many `!` marks `text` has.
pub fn bangs(text: &str) -> usize {
    text.matches('!').count()
}

/// How many words of `lower`, a normalized line, have a letter or digit.
pub fn word_count(lower: &str) -> usize {
    lower.split_whitespace().filter(|word| word.contains(char::is_alphanumeric)).count()
}

/// Whether `lower`, a normalized line, says one of `words`.
pub fn says_one_of(lower: &str, words: &[&str]) -> bool {
    lower
        .split_whitespace()
        .any(|word| words.contains(&word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'')))
}

/// The stern order that `text`, a line with its original case, gives, or `None` if the line
/// doesn't order the agent about with an uppercase prohibition.
///
/// The order is "NEVER", "STOP", "DON'T" or "do NOT", each with its uppercase letters, at the start
/// of the line or of a sentence, or after "please" or "and". Words in inline code don't count.
pub fn stern_order(text: &str) -> Option<&'static str> {
    let mut in_code = false;
    let mut imperative = true;
    let mut after_do = false;
    for token in text.split_whitespace() {
        let ticks = token.matches('`').count();
        if in_code || ticks > 0 {
            in_code ^= ticks % 2 == 1;
            imperative = false;
            after_do = false;
            continue;
        }
        let word = token.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
        if word.is_empty() {
            continue;
        }
        let order = match word {
            "NEVER" if imperative => Some("NEVER"),
            "STOP" if imperative => Some("STOP"),
            "DON'T" if imperative => Some("DON'T"),
            "NOT" if after_do => Some("do NOT"),
            _ => None,
        };
        if order.is_some() {
            return order;
        }
        after_do = imperative && word.eq_ignore_ascii_case("do");
        imperative = token.ends_with(['.', '!', '?', ':', ';'])
            || word.eq_ignore_ascii_case("please")
            || word.eq_ignore_ascii_case("and");
    }
    None
}

/// The words that the first occurrence of `phrase` that the user says covers in `lower`, a
/// normalized line, counted as the line's words.
pub fn phrase_words(lower: &str, phrase: &str) -> Option<Range<usize>> {
    said(lower, phrase).next().map(Said::words)
}

/// Replaces `buf` with the lowercase `text`, with whitespace runs collapsed to single spaces and
/// with curly apostrophes and double quotes made straight.
pub fn normalize_into(buf: &mut String, text: &str) {
    buf.clear();
    for (index, word) in text.split_whitespace().enumerate() {
        if index > 0 {
            buf.push(' ');
        }
        buf.extend(word.chars().flat_map(char::to_lowercase).map(|c| match c {
            '’' => '\'',
            '“' | '”' => '"',
            c => c,
        }));
    }
}

/// How many times `phrase` occurs in `lower` on word boundaries.
pub fn count_phrase(lower: &str, phrase: &str) -> usize {
    occurrences(lower, phrase).count()
}

/// The offsets at which `phrase` occurs in `lower` on word boundaries.
fn occurrences<'a>(lower: &'a str, phrase: &'a str) -> impl Iterator<Item = usize> + 'a {
    lower.match_indices(phrase).map(|(start, _)| start).filter(move |&start| {
        let before = lower[..start].chars().next_back();
        let after = lower[start + phrase.len()..].chars().next();
        !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char)
    })
}

/// Whether `c` can be part of a word, where hyphens join words such as "idiot-proof".
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-'
}

/// Words that turn around a phrase that comes shortly after them, along with every word that ends
/// in "n't".
const NEGATIONS: &[&str] = &["not", "never"];

/// How many words before a phrase can turn the phrase around.
const WORDS_BEFORE: usize = 3;

/// The marks that end a clause. Only the words in the clause of a phrase can turn the phrase
/// around.
const CLAUSE_ENDS: [char; 6] = [',', '.', '!', '?', ';', ':'];

/// An occurrence of a phrase that the user says in a normalized line.
#[derive(Debug, Clone, Copy)]
pub struct Said<'a> {
    lower: &'a str,
    start: usize,
    end: usize,
}

/// The occurrences of `phrase` that the user says in `lower`, which is a normalized line.
///
/// An occurrence counts only as whole words and outside quotes and inline code. Identifiers and
/// paths count as single words, so "thanks" doesn't occur in `thanks_controller.rb` or
/// `src/thanks.tsx`.
pub fn said<'a>(lower: &'a str, phrase: &'a str) -> impl Iterator<Item = Said<'a>> + 'a {
    lower.match_indices(phrase).filter_map(move |(start, _)| {
        let end = start + phrase.len();
        let (before, after) = (&lower[..start], &lower[end..]);
        let joined = joins_word(before.chars().next_back(), phrase.chars().next())
            || joins_word(after.chars().next(), after.chars().nth(1));
        (!joined && !is_quoted(before)).then_some(Said { lower, start, end })
    })
}

impl<'a> Said<'a> {
    /// Whether "not", "never" or a word that ends in "n't" comes shortly before the phrase, in the
    /// same clause.
    pub fn is_negated(self) -> bool {
        self.follows(|word| NEGATIONS.contains(&word) || word.ends_with("n't"))
    }

    /// Whether a word of `leads` comes within `within` words before the phrase, with no clause
    /// mark or word of `breaks` between the two.
    pub fn is_led_into_by(self, leads: &[&str], breaks: &[&str], within: usize) -> bool {
        for word in self.lower[..self.start].split_whitespace().rev().take(within) {
            let bare = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
            if word.ends_with(CLAUSE_ENDS) || word.ends_with('—') || breaks.contains(&bare) {
                return false;
            }
            if leads.contains(&bare) {
                return true;
            }
        }
        false
    }

    /// Whether "not", "no", "never" or a word that ends in "n't" comes within the two words before
    /// the phrase, in the same clause.
    pub fn is_denied_closely(self) -> bool {
        const DENIALS: &[&str] = &["not", "no", "never"];
        const CLOSE: usize = 2;

        for word in self.lower[..self.start].split_whitespace().rev().take(CLOSE) {
            if word.ends_with(CLAUSE_ENDS) {
                return false;
            }
            let bare = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
            if DENIALS.contains(&bare) || bare.ends_with("n't") {
                return true;
            }
        }
        false
    }

    /// Whether one of `words` comes shortly before the phrase, in the same clause.
    pub fn follows_one_of(self, words: &[&str]) -> bool {
        self.follows(|word| words.contains(&word))
    }

    /// The word right after the phrase, without its punctuation, or `None` if a mark or the end of
    /// the line comes first.
    pub fn next_word(self) -> Option<&'a str> {
        let rest = self.lower[self.end..].strip_prefix(' ')?;
        let word = rest.split(' ').next().unwrap_or(rest);
        Some(word.trim_end_matches(|c: char| !c.is_alphanumeric()))
    }

    /// The words that the phrase covers, counted as the whitespace-separated words of the line.
    pub fn words(self) -> Range<usize> {
        let first = self.lower[..self.start].matches(' ').count();
        first..first + self.lower[self.start..self.end].matches(' ').count() + 1
    }

    /// The word right before the phrase, without its punctuation, or `None` if a mark or the start
    /// of the line comes first.
    pub fn previous_word(self) -> Option<&'a str> {
        let before = self.lower[..self.start].strip_suffix(' ')?;
        let word = before.rsplit(' ').next().unwrap_or(before);
        (!word.ends_with(CLAUSE_ENDS)).then_some(word.trim_matches(|c: char| !c.is_alphanumeric()))
    }

    /// Whether the phrase lies inside a longer phrase that occurs at `outer`.
    pub const fn is_inside(self, outer: Self) -> bool {
        outer.start <= self.start
            && self.end <= outer.end
            && outer.end - outer.start > self.end - self.start
    }

    /// Whether a word of the few that come before the phrase, in the same clause, matches
    /// `matches`.
    fn follows(self, matches: impl Fn(&str) -> bool) -> bool {
        for word in self.lower[..self.start].split_whitespace().rev().take(WORDS_BEFORE) {
            if word.ends_with(CLAUSE_ENDS) {
                return false;
            }
            if matches(word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'')) {
                return true;
            }
        }
        false
    }
}

/// Whether `c`, which is next to a phrase, joins the phrase to a longer word, given `following`,
/// which is the character that follows `c`.
///
/// Underscores join identifiers, and dots and slashes join paths when a letter or digit follows
/// them.
fn joins_word(c: Option<char>, following: Option<char>) -> bool {
    match c {
        Some('.' | '/') => following.is_some_and(char::is_alphanumeric),
        Some(c) => is_word_char(c) || c == '_',
        None => false,
    }
}

/// Whether the text after `before` is inside double quotes or inline code.
fn is_quoted(before: &str) -> bool {
    before.matches('"').count() % 2 == 1 || before.matches('`').count() % 2 == 1
}
