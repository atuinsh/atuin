//! Picking the quotes from the lines of the prompts that the totals count.

use std::borrow::Cow;

use atuin_common::secrets::Redactor;
use jiff::Timestamp;

use super::Quote;
use super::excerpt::excerpt;
use super::lines::{Line, content_lines};
use super::prompts::CountedPrompt;
use super::strict::{BeratedRank, KindRank, KindWords, LineWords, MeanWords, NotKind, NotMean};
use super::wording::{normalize_into, phrase_words};

/// A quotable line of a prompt that the totals count, with what the strict rules make of it.
pub struct JudgedLine<'a> {
    pub line: Line<'a>,
    /// The text of `line`, normalized.
    pub lower: &'a str,
    /// When the user wrote the line.
    pub at: Timestamp,
    pub words: LineWords,
    /// The line's rank as the berated quote, or `None` if the totals don't count its prompt as
    /// berating.
    pub berated: Option<Result<BeratedRank, NotMean>>,
    /// The line's rank as the kind quote, or `None` if the totals don't count its prompt as kind.
    pub kind: Option<Result<KindRank, NotKind>>,
}

/// A quote that a line offers to a podium.
pub struct Offer<'a, Rank, Why> {
    pub rank: Rank,
    pub why: Why,
    /// The line, or an excerpt of the line.
    pub quote: Cow<'a, str>,
    pub line_graphemes: usize,
    /// When the user wrote the line.
    pub at: Timestamp,
}

impl JudgedLine<'_> {
    /// The offer of the line as a quote with `rank`, or if the line is too long, as an excerpt
    /// around `phrase`, which qualified the line.
    fn offer<Rank, Why>(&self, rank: Rank, why: Why, phrase: Option<&str>) -> Offer<'_, Rank, Why> {
        let words = phrase.and_then(|phrase| phrase_words(self.lower, &phrase.to_lowercase()));
        Offer {
            rank,
            why,
            quote: excerpt(&self.line.text, words),
            line_graphemes: self.line.graphemes,
            at: self.at,
        }
    }
}

/// Judges the quotable lines of prompts by the strict rules.
pub struct LineJudge<'r> {
    /// Redacts the text of every line.
    redactor: &'r Redactor,
    /// The normalized text of the line that is being judged.
    lower: String,
}

impl<'r> LineJudge<'r> {
    pub const fn new(redactor: &'r Redactor) -> Self {
        Self {
            redactor,
            lower: String::new(),
        }
    }

    /// Calls `each` with every quotable line of `prompt`, if the totals count `prompt`.
    ///
    /// A line is judged for each total that counts its prompt, so that a quote never comes from a
    /// prompt that the totals don't count.
    pub fn judge(&mut self, prompt: &CountedPrompt<'_>, mut each: impl FnMut(&JudgedLine<'_>)) {
        if !prompt.berated && !prompt.kind {
            return;
        }
        let lines = content_lines(prompt.text).map(|trimmed| Line::of(self.redactor, trimmed));
        for line in lines.filter(|line| line.quotable) {
            normalize_into(&mut self.lower, &line.text);
            let words = LineWords::find(&line.text, &self.lower);
            let berated =
                prompt.berated.then(|| words.berated(&line.text, line.graphemes, prompt.turn));
            let kind = prompt.kind.then(|| words.kind(&line.text, line.graphemes));
            each(&JudgedLine {
                line,
                lower: &self.lower,
                at: prompt.at,
                words,
                berated,
                kind,
            });
        }
    }
}

/// The highest-ranked lines that were offered as quotes, best first, up to a number of places.
///
/// Of two lines that rank the same, the one that was offered first places higher.
pub struct Podium<Rank, Why> {
    places: usize,
    placed: Vec<Placed<Rank, Why>>,
}

/// A quote on a podium, with its rank and what put it there.
pub struct Placed<Rank, Why> {
    pub rank: Rank,
    pub why: Why,
    pub quote: Quote,
    /// How many graphemes the line had, which is more than the quote's if the quote is an excerpt.
    pub line_graphemes: usize,
}

impl<Rank: Ord, Why> Podium<Rank, Why> {
    pub const fn new(places: usize) -> Self {
        Self {
            places,
            placed: Vec::new(),
        }
    }

    /// Offers a quote with its rank and what qualified it.
    pub fn offer(&mut self, offer: Offer<'_, Rank, Why>) {
        let Offer {
            rank,
            why,
            quote,
            line_graphemes,
            at,
        } = offer;
        let place = self.placed.partition_point(|placed| placed.rank >= rank);
        if place >= self.places {
            return;
        }
        self.placed.truncate(self.places - 1);
        self.placed.insert(place, Placed {
            rank,
            why,
            quote: Quote {
                text: quote.into_owned(),
                at,
            },
            line_graphemes,
        });
    }

    /// The quotes on the podium, best first.
    pub fn placed(&self) -> &[Placed<Rank, Why>] {
        &self.placed
    }

    /// The best quote, or `None` if no line was offered.
    pub fn into_best(self) -> Option<Quote> {
        self.placed.into_iter().next().map(|placed| placed.quote)
    }
}

/// The highest-ranked berated and kind quotes, with the phrases that qualified them.
pub struct QuotePicks {
    pub berated: Podium<BeratedRank, MeanWords>,
    pub kind: Podium<KindRank, KindWords>,
}

impl QuotePicks {
    /// Picks that keep up to `places` quotes of each kind.
    pub const fn new(places: usize) -> Self {
        Self {
            berated: Podium::new(places),
            kind: Podium::new(places),
        }
    }

    /// Offers `line` as each kind of quote that the strict rules allow.
    pub fn offer(&mut self, line: &JudgedLine<'_>) {
        if let Some(Ok(rank)) = line.berated {
            let why = line.words.mean;
            self.berated.offer(line.offer(rank, why, why.qualifying(rank.footing)));
        }
        if let Some(Ok(rank)) = line.kind {
            let why = line.words.kind;
            self.kind.offer(line.offer(rank, why, why.qualifying()));
        }
    }
}
