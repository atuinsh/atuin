//! Cutting a long line down to the part that qualified it.

use std::borrow::Cow;
use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation as _;

use super::QUOTE_MAX;

/// The mark at a cut end of an excerpt.
const CUT: char = '…';

/// `text`, or if `text` is longer than [`QUOTE_MAX`] graphemes, a window of at most [`QUOTE_MAX`]
/// graphemes that keeps the words `phrase` whole.
///
/// The window cuts at word boundaries, puts [`CUT`] at each cut end, and balances the words on both
/// sides of the phrase. `phrase` counts the whitespace-separated words of `text`. The excerpt
/// collapses whitespace runs to single spaces.
pub fn excerpt(text: &str, phrase: Option<Range<usize>>) -> Cow<'_, str> {
    if text.graphemes(true).count() <= QUOTE_MAX {
        return Cow::Borrowed(text);
    }
    let words: Vec<Word<'_>> = text
        .split_whitespace()
        .map(|text| Word {
            text,
            graphemes: text.graphemes(true).count(),
        })
        .collect();
    let phrase = phrase.filter(|range| range.start < range.end && range.end <= words.len());
    let Range { start, end } = phrase.unwrap_or_else(|| 0..1.min(words.len()));
    let window = Window::new(&words, start, end);
    Cow::Owned(window.grow().show())
}

struct Word<'a> {
    text: &'a str,
    graphemes: usize,
}

/// A range of the words of a line, which may include [`CUT`] marks.
struct Window<'a, 'w> {
    words: &'w [Word<'a>],
    start: usize,
    end: usize,
}

impl<'a, 'w> Window<'a, 'w> {
    const fn new(words: &'w [Word<'a>], start: usize, end: usize) -> Self {
        Self { words, start, end }
    }

    /// How many graphemes the window takes, with its [`CUT`] marks.
    fn graphemes(&self, start: usize, end: usize) -> usize {
        let letters: usize = self.words[start..end].iter().map(|word| word.graphemes).sum();
        let spaces = (end - start).saturating_sub(1);
        letters + spaces + usize::from(start > 0) + usize::from(end < self.words.len())
    }

    /// Adds words on both sides, one at a time on the side that has fewer graphemes, until no
    /// word fits.
    fn grow(mut self) -> Self {
        let (mut before, mut after) = (0, 0);
        loop {
            let left = (self.start > 0 && self.graphemes(self.start - 1, self.end) <= QUOTE_MAX)
                .then(|| self.words[self.start - 1].graphemes);
            let right = (self.end < self.words.len()
                && self.graphemes(self.start, self.end + 1) <= QUOTE_MAX)
                .then(|| self.words[self.end].graphemes);
            match (left, right) {
                (Some(size), Some(_)) if before <= after => {
                    self.start -= 1;
                    before += size + 1;
                }
                (Some(_) | None, Some(size)) => {
                    self.end += 1;
                    after += size + 1;
                }
                (Some(size), None) => {
                    self.start -= 1;
                    before += size + 1;
                }
                (None, None) => return self,
            }
        }
    }

    fn show(&self) -> String {
        let mut shown = String::new();
        if self.start > 0 {
            shown.push(CUT);
        }
        for (index, word) in self.words[self.start..self.end].iter().enumerate() {
            if index > 0 {
                shown.push(' ');
            }
            shown.push_str(word.text);
        }
        if self.graphemes(self.start, self.end) > QUOTE_MAX {
            // A single phrase that is wider than the window can't stay whole.
            let kept = shown.graphemes(true).take(QUOTE_MAX - 1).collect::<String>();
            return kept + &CUT.to_string();
        }
        if self.end < self.words.len() {
            shown.push(CUT);
        }
        shown
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    fn words(count: usize) -> String {
        (0..count).map(|index| format!("w{index}")).collect::<Vec<_>>().join(" ")
    }

    #[rstest]
    fn short_text_is_kept() {
        assert_eq!(excerpt("this looks terrible", Some(2..3)), "this looks terrible");
    }

    #[rstest]
    #[case::middle(100, 50..51)]
    #[case::start(100, 0..1)]
    #[case::end(100, 99..100)]
    fn excerpt_keeps_the_phrase_within_the_width(
        #[case] count: usize,
        #[case] phrase: Range<usize>,
    ) {
        let text = words(count);
        let shown = excerpt(&text, Some(phrase.clone()));
        assert!(shown.graphemes(true).count() <= QUOTE_MAX, "{shown:?}");
        let phrase_text = text.split(' ').nth(phrase.start).unwrap();
        assert!(
            shown.contains(&format!(" {phrase_text} "))
                || shown.starts_with(phrase_text)
                || shown.ends_with(phrase_text),
            "{shown:?}"
        );
    }

    #[rstest]
    fn the_phrase_is_roughly_centered() {
        let text = words(100);
        let shown = excerpt(&text, Some(50..51));
        let at = shown.find("w50").unwrap();
        let after = shown.len() - at;
        assert!(at.abs_diff(after) < 12, "{shown:?}");
    }

    proptest! {
        #[test]
        fn excerpts_fit_and_keep_the_phrase(
            texts in prop::collection::vec("[a-z日👨‍👩‍👧]{1,12}", 1..80),
            at in 0_usize..80,
        ) {
            let text = texts.join(" ");
            let at = at % texts.len();
            let shown = excerpt(&text, Some(at..at + 1));
            prop_assert!(shown.graphemes(true).count() <= QUOTE_MAX);
            prop_assert!(shown.contains(texts[at].as_str()));
        }
    }
}
