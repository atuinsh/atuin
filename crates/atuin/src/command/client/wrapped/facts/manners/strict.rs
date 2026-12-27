//! The strict rules, which pick the lines that are mean or kind enough to quote.
//!
//! A quote that isn't really mean or kind is worse than no quote, so these rules favor precision.
//! Only a phrase of the strict lists makes a line quotable, and only where the user says the
//! phrase to the agent. The profanity filter's rating, shouting, `!` marks and kind words such as
//! "perfect" only raise the rank of a line that already qualifies.

use std::borrow::Cow;
use std::cmp::Reverse;

use super::lines::Turn;
use super::wording::{
    FilterRating, Said, bangs, is_shouting, said, says_one_of, stern_order, word_count,
};
use crate::command::client::wrapped::content::phrases::{
    AIMED_INSULT_WORDS, CAUSATIVES, FIRST_PERSON, GRATITUDE, HARSH_VERDICT_NOUNS, HARSH_VERDICTS,
    HOLY_EXCLAMATIONS, IDIOMS_WITH_YOU, INSULT_POINTERS, INSULT_WORDS, KIND_WORDS,
    NOT_REQUEST_PREVIOUS_WORDS, NOT_VERDICT_NEXT_WORDS, POLITE_REQUESTS, POSITIVE_REACTION_WORDS,
    PRAISE, PROFANITY, QUOTABLE_INSULTS, QUOTABLE_PUSHBACK, REACTION_POINTERS, SECOND_PERSON,
    SELF_WORDS, THING_NOUNS, UNKIND_THANKS, VERDICT_BREAKS, VERDICT_LEADS,
};

/// How many words before a harsh verdict can hold the second-person word that aims the verdict.
const VERDICT_REACH: usize = 4;

/// The lists of kind phrases, which count together toward the rank of a kind line.
const KIND_LISTS: [&[&str]; 3] = [GRATITUDE, PRAISE, KIND_WORDS];

/// The phrases of the strict lists in a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineWords {
    pub mean: MeanWords,
    pub kind: KindWords,
}

/// The phrases in a line that make it mean, with the first match from each list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeanWords {
    pub insult: Option<&'static str>,
    pub profanity: Option<Swearing>,
    pub pushback: Option<&'static str>,
    /// A harsh verdict on the agent's work, such as "terrible".
    pub harsh: Option<&'static str>,
    /// A stern order with an uppercase prohibition, such as "do NOT".
    pub stern: Option<&'static str>,
    /// A reaction, which counts only in a prompt that follows a turn of the agent.
    pub reaction: Option<Reaction>,
}

/// A swear word in a line, and whom the line aims the swear word at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Swearing {
    pub phrase: &'static str,
    pub aim: Aim,
}

/// Whom a line aims its profanity at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aim {
    Agent,
    Elsewhere(Unaimed),
}

/// Why a line's profanity isn't aimed at the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unaimed {
    /// The line doesn't say "you".
    NoYou,
    /// The line says "I", so the profanity may be aimed at the user.
    SaysI,
    /// The line is also kind, with this phrase.
    Kind(&'static str),
    /// The line's "you" is part of this idiom, in which "you" means anyone.
    Idiom(&'static str),
}

/// The meanest kind of phrase in a line, from least to most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Meanness {
    #[display("stern order")]
    Stern,
    #[display("pushback")]
    Pushback,
    #[display("harsh verdict")]
    Harsh,
    #[display("profanity")]
    Profanity,
    #[display("insult")]
    Insult,
}

/// The phrases in a line that make it kind, with the first match from each list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KindWords {
    pub gratitude: Option<&'static str>,
    pub praise: Option<&'static str>,
    /// A phrase of [`KIND_WORDS`], which only raises the rank.
    pub kind_word: Option<&'static str>,
    /// A phrase that turns the thanks or praise around, such as "no thanks".
    pub unkind: Option<&'static str>,
    /// A request of the agent with "please".
    pub polite: Option<&'static str>,
    /// How many phrases of the gratitude, praise and kind word lists the line has.
    pub phrases: usize,
}

/// How a line appreciates the agent, from least to most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Appreciation {
    #[display("polite request")]
    PoliteRequest,
    #[display("thanks or praise")]
    ThanksOrPraise,
    #[display("thanks and praise")]
    ThanksAndPraise,
}

/// Whether a line shouts, from least to most quotable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Voice {
    #[display("calm")]
    Calm,
    #[display("shouting")]
    Shouting,
}

/// Whether a line is clear-cut berating or only a reaction to the work of the agent, from least to
/// most quotable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Footing {
    /// A harsh verdict or a swear word that the line doesn't aim at the agent, in a prompt that
    /// follows a turn of the agent.
    #[display("reaction")]
    Reaction,
    /// A phrase that the line aims at the agent.
    #[display("clear")]
    Clear,
}

/// A harsh verdict or a swear word that the line doesn't aim at the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reaction {
    pub meanness: Meanness,
    pub phrase: &'static str,
}

/// Orders the lines that are mean enough to quote, from least to most quotable.
///
/// A clear-cut line counts before a reaction. Then the meanest kind of phrase counts, then shouting, then the most `!` marks, then the
/// profanity filter's rating, and then the shortest line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BeratedRank {
    pub footing: Footing,
    pub meanness: Meanness,
    pub voice: Voice,
    pub bangs: usize,
    pub filter: FilterRating,
    pub brevity: Reverse<usize>,
}

/// Orders the lines that are kind enough to quote, from least to most quotable.
///
/// Thanks together with praise counts first, then the most kind phrases, then the most `!`
/// marks, and then the shortest line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct KindRank {
    pub appreciation: Appreciation,
    pub phrases: usize,
    pub bangs: usize,
    pub brevity: Reverse<usize>,
}

/// Why the strict rules don't quote a line as berating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotMean {
    /// The line doesn't have a phrase of the strict lists.
    NoMeanPhrase,
    /// The line only pushes back, and it also thanks or praises the agent with this phrase.
    Polite(&'static str),
    /// The line's only mean phrase is this profanity, which the line doesn't aim at the agent.
    Unaimed {
        profanity: &'static str,
        why: Unaimed,
    },
}

/// Why the strict rules don't quote a line as kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotKind {
    /// The line doesn't thank, praise or politely ask the agent.
    NoThanksOrPraise,
    /// This phrase turns the line's thanks or praise around.
    TurnedAround(&'static str),
    /// The line is also mean, with this phrase.
    AlsoMean(&'static str),
}

/// Which occurrences of the phrases of a strict list count.
#[derive(Debug, Clone, Copy)]
enum Reading {
    /// Every occurrence that the user says.
    Said,
    /// Every occurrence that the user says without a negation shortly before it.
    Affirmed,
    /// Every affirmed occurrence that doesn't come shortly after a word of [`CAUSATIVES`], which
    /// would aim it at someone or something else.
    Insult,
    /// Every affirmed occurrence that doesn't name a thing, such as "a thank you page".
    Kind,
    /// Every occurrence that the user says, unless a word shortly before it or after it means that
    /// the line only mentions "please".
    Request,
    /// Every affirmed occurrence that isn't part of a technical term, such as "garbage collector",
    /// and that a second-person word leads into.
    Verdict,
    /// Every affirmed occurrence that isn't part of a technical term, whom the occurrence aims at.
    Unaimed,
    /// Every occurrence that a denial doesn't come right before. For example, "not working" isn't
    /// happy.
    Happy,
}

impl LineWords {
    /// The phrases of the strict lists in `text`, a line, and in `lower`, which is `text`
    /// normalized.
    pub fn find(text: &str, lower: &str) -> Self {
        let kind = KindWords {
            gratitude: Reading::Kind.first(lower, GRATITUDE),
            praise: Reading::Kind.first(lower, PRAISE),
            kind_word: Reading::Kind.first(lower, KIND_WORDS),
            unkind: first_unkind(lower),
            polite: Reading::Request.first(lower, POLITE_REQUESTS),
            phrases: count_kind_phrases(lower),
        };
        let swearing = without_holy_exclamations(lower);
        let profanity = Reading::Said.first(&swearing, PROFANITY).map(|phrase| Swearing {
            phrase,
            aim: Aim::of(lower, kind),
        });
        let mean = MeanWords {
            insult: Reading::Insult.first(lower, QUOTABLE_INSULTS).or_else(|| insult_word(lower)),
            profanity,
            pushback: Reading::Affirmed.first(lower, QUOTABLE_PUSHBACK),
            harsh: harsh_verdict(lower),
            stern: stern_order(text),
            reaction: reaction_in(lower, profanity, kind),
        };
        Self { mean, kind }
    }

    /// The rank of the line `text` as the berated quote, or why it isn't mean enough to quote.
    ///
    /// `self` holds the phrases of the strict lists in `text`, and `graphemes` is the length of
    /// `text`.
    pub fn berated(self, text: &str, graphemes: usize, turn: Turn) -> Result<BeratedRank, NotMean> {
        let reaction = self.mean.reaction.filter(|_| turn == Turn::Later);
        let Some((meanness, footing)) = self
            .mean
            .meanness()
            .map(|meanness| (meanness, Footing::Clear))
            .or_else(|| reaction.map(|reaction| (reaction.meanness, Footing::Reaction)))
        else {
            return Err(match self.mean.profanity {
                Some(Swearing {
                    phrase,
                    aim: Aim::Elsewhere(why),
                }) => NotMean::Unaimed {
                    profanity: phrase,
                    why,
                },
                Some(Swearing {
                    aim: Aim::Agent, ..
                })
                | None => NotMean::NoMeanPhrase,
            });
        };
        if meanness <= Meanness::Harsh
            && let Some(kind) = self.kind.thanks_or_praise()
        {
            return Err(NotMean::Polite(kind));
        }
        Ok(BeratedRank {
            footing,
            meanness,
            voice: if is_shouting(text) {
                Voice::Shouting
            } else {
                Voice::Calm
            },
            bangs: bangs(text),
            filter: FilterRating::of(text),
            brevity: Reverse(graphemes),
        })
    }

    /// The rank of the line `text` as the kind quote, or why it isn't kind enough to quote.
    ///
    /// `self` holds the phrases of the strict lists in `text`, and `graphemes` is the length of
    /// `text`.
    pub fn kind(self, text: &str, graphemes: usize) -> Result<KindRank, NotKind> {
        let appreciation = self.kind.appreciation().ok_or(NotKind::NoThanksOrPraise)?;
        if let Some(unkind) = self.kind.unkind {
            return Err(NotKind::TurnedAround(unkind));
        }
        if let Some(mean) = self.mean.meanest() {
            return Err(NotKind::AlsoMean(mean));
        }
        Ok(KindRank {
            appreciation,
            phrases: self.kind.phrases,
            bangs: bangs(text),
            brevity: Reverse(graphemes),
        })
    }
}

impl MeanWords {
    /// The meanest kind of phrase in the line, or `None` without a mean phrase.
    pub const fn meanness(self) -> Option<Meanness> {
        if self.insult.is_some() {
            Some(Meanness::Insult)
        } else if self.aimed_profanity().is_some() {
            Some(Meanness::Profanity)
        } else if self.harsh.is_some() {
            Some(Meanness::Harsh)
        } else if self.pushback.is_some() {
            Some(Meanness::Pushback)
        } else if self.stern.is_some() {
            Some(Meanness::Stern)
        } else {
            None
        }
    }

    /// The line's swear word, or `None` if the line doesn't aim a swear word at the agent.
    pub const fn aimed_profanity(self) -> Option<&'static str> {
        match self.profanity {
            Some(Swearing {
                phrase,
                aim: Aim::Agent,
            }) => Some(phrase),
            _ => None,
        }
    }

    /// The phrase that makes the line mean enough to quote, or `None` without such a phrase.
    pub fn qualifying(self, footing: Footing) -> Option<&'static str> {
        if footing == Footing::Reaction {
            return self.reaction.map(|reaction| reaction.phrase);
        }
        match self.meanness()? {
            Meanness::Insult => self.insult,
            Meanness::Profanity => self.aimed_profanity(),
            Meanness::Harsh => self.harsh,
            Meanness::Pushback => self.pushback,
            Meanness::Stern => self.stern,
        }
    }

    /// The meanest phrase in the line, or `None` without a mean phrase.
    fn meanest(self) -> Option<&'static str> {
        let profanity = self.profanity.map(|swearing| swearing.phrase);
        self.insult.or(profanity).or(self.harsh).or(self.pushback).or(self.stern)
    }
}

impl Aim {
    /// Whom the line `lower`, with the kind phrases `kind`, aims its profanity at.
    fn of(lower: &str, kind: KindWords) -> Self {
        let unaimed = if Reading::Said.first(lower, SECOND_PERSON).is_none() {
            Unaimed::NoYou
        } else if Reading::Said.first(lower, FIRST_PERSON).is_some() {
            Unaimed::SaysI
        } else if let Some(phrase) = kind.kind_phrase() {
            Unaimed::Kind(phrase)
        } else if let Some(idiom) = Reading::Said.first(lower, IDIOMS_WITH_YOU) {
            Unaimed::Idiom(idiom)
        } else {
            return Self::Agent;
        };
        Self::Elsewhere(unaimed)
    }
}

impl KindWords {
    /// The phrase that makes the line kind enough to quote, or `None` without such a phrase.
    pub fn qualifying(self) -> Option<&'static str> {
        self.gratitude.or(self.praise).or(self.polite)
    }

    /// How the line appreciates the agent, or `None` if it doesn't thank or praise the agent.
    const fn appreciation(self) -> Option<Appreciation> {
        match self {
            Self {
                gratitude: Some(_),
                praise: Some(_),
                ..
            } => Some(Appreciation::ThanksAndPraise),
            Self {
                gratitude: None,
                praise: None,
                polite: None,
                ..
            } => None,
            Self {
                gratitude: None,
                praise: None,
                ..
            } => Some(Appreciation::PoliteRequest),
            _ => Some(Appreciation::ThanksOrPraise),
        }
    }

    /// The line's phrase that thanks or praises the agent, unless another phrase turns it around.
    fn thanks_or_praise(self) -> Option<&'static str> {
        if self.unkind.is_some() {
            return None;
        }
        self.gratitude.or(self.praise)
    }

    /// The line's first phrase of any kind list, unless another phrase turns it around.
    fn kind_phrase(self) -> Option<&'static str> {
        if self.unkind.is_some() {
            return None;
        }
        self.gratitude.or(self.praise).or(self.kind_word)
    }
}

impl Reading {
    /// Whether `said` counts by this reading.
    fn counts(self, said: Said<'_>) -> bool {
        match self {
            Self::Said => true,
            Self::Affirmed => !said.is_negated(),
            Self::Insult => !said.is_negated() && !said.follows_one_of(CAUSATIVES),
            Self::Kind => {
                !said.is_negated()
                    && !said.next_word().is_some_and(|word| THING_NOUNS.contains(&word))
            }
            Self::Request => {
                !said.previous_word().is_some_and(|word| NOT_REQUEST_PREVIOUS_WORDS.contains(&word))
                    && !said.next_word().is_some_and(|word| THING_NOUNS.contains(&word))
            }
            Self::Happy => !said.is_denied_closely(),
            Self::Unaimed => {
                !said.is_negated()
                    && !said.next_word().is_some_and(|word| NOT_VERDICT_NEXT_WORDS.contains(&word))
            }
            Self::Verdict => {
                !said.is_negated()
                    && !said.next_word().is_some_and(|word| NOT_VERDICT_NEXT_WORDS.contains(&word))
                    && said.is_led_into_by(VERDICT_LEADS, VERDICT_BREAKS, VERDICT_REACH)
            }
        }
    }

    /// The occurrences of `phrase` in `lower`, a normalized line, that count by this reading.
    fn occurrences<'a>(
        self,
        lower: &'a str,
        phrase: &'a str,
    ) -> impl Iterator<Item = Said<'a>> + 'a {
        said(lower, phrase).filter(move |&said| self.counts(said))
    }

    /// The first of `phrases` that occurs in `lower`, a normalized line, by this reading.
    fn first(self, lower: &str, phrases: &[&'static str]) -> Option<&'static str> {
        phrases.iter().copied().find(|phrase| self.occurrences(lower, phrase).next().is_some())
    }
}

/// The insult word that `lower`, a normalized line, aims at the agent.
///
/// A line aims an insult at the agent if the line says a word of [`INSULT_POINTERS`]. A line of at
/// most two words that doesn't speak of the user also aims a word of [`INSULT_WORDS`] at the
/// agent.
fn insult_word(lower: &str) -> Option<&'static str> {
    /// The most words of a line that stands alone as an insult.
    const ALONE_MAX: usize = 2;

    let pointed = says_one_of(lower, INSULT_POINTERS);
    let alone = word_count(lower) <= ALONE_MAX && !says_one_of(lower, SELF_WORDS);
    Reading::Insult
        .first(lower, INSULT_WORDS)
        .filter(|_| pointed || alone)
        .or_else(|| Reading::Insult.first(lower, AIMED_INSULT_WORDS).filter(|_| pointed))
}

/// `lower`, a normalized line, without the exclamations of surprise such as "holy shit".
fn without_holy_exclamations(lower: &str) -> Cow<'_, str> {
    if !lower.contains("holy ") {
        return Cow::Borrowed(lower);
    }
    let mut words = lower.split(' ').peekable();
    let mut kept = Vec::new();
    while let Some(word) = words.next() {
        if word.trim_matches(|c: char| !c.is_alphanumeric()) == "holy" {
            if !ends_clause(word) {
                while let Some(next) = words.next_if(|next| exclamation(next)) {
                    if ends_clause(next) {
                        break;
                    }
                }
            }
        } else {
            kept.push(word);
        }
    }
    Cow::Owned(kept.join(" "))
}

/// Whether `word` ends with punctuation, which starts a new clause.
fn ends_clause(word: &str) -> bool {
    word.chars().next_back().is_some_and(|c| !c.is_alphanumeric())
}

/// Whether `word` is a word that "holy" turns into an exclamation of surprise.
fn exclamation(word: &str) -> bool {
    HOLY_EXCLAMATIONS.contains(&word.trim_matches(|c: char| !c.is_alphanumeric()))
}

/// The reaction in `lower`, a normalized line: a swear word that fails only the aim check, or a
/// harsh verdict that a pointer reaches or that stands alone.
///
/// A line that says "I" isn't a reaction. A swear word in a line that is also kind, or that says
/// a positive word, isn't a reaction either.
fn reaction_in(lower: &str, profanity: Option<Swearing>, kind: KindWords) -> Option<Reaction> {
    /// The most words of a line that stands alone as a reaction.
    const ALONE_MAX: usize = 3;

    if let Some(Swearing {
        phrase,
        aim: Aim::Elsewhere(Unaimed::NoYou),
    }) = profanity
        && kind.kind_phrase().is_none()
        && !says_one_of(lower, SELF_WORDS)
        && Reading::Happy.first(lower, POSITIVE_REACTION_WORDS).is_none()
    {
        return Some(Reaction {
            meanness: Meanness::Profanity,
            phrase,
        });
    }
    if says_one_of(lower, SELF_WORDS) {
        return None;
    }
    let pointed = says_one_of(lower, REACTION_POINTERS);
    let alone = word_count(lower) <= ALONE_MAX;
    let adjective = Reading::Unaimed.first(lower, HARSH_VERDICTS).filter(|_| pointed || alone);
    let noun = || Reading::Unaimed.first(lower, HARSH_VERDICT_NOUNS).filter(|_| pointed);
    adjective.or_else(noun).map(|phrase| Reaction {
        meanness: Meanness::Harsh,
        phrase,
    })
}

/// The harsh verdict that `lower`, a normalized line, passes on the agent or its work.
///
/// A second-person word needs to lead into the verdict in the same clause. For example, "your fix is
/// garbage" qualifies, but "this looks terrible" doesn't, because the verdict could be about
/// existing code.
fn harsh_verdict(lower: &str) -> Option<&'static str> {
    Reading::Verdict
        .first(lower, HARSH_VERDICTS)
        .or_else(|| Reading::Verdict.first(lower, HARSH_VERDICT_NOUNS))
}

/// How many kind phrases `lower`, a normalized line, has, where a phrase inside a longer one
/// doesn't count.
///
/// For example, "you're awesome" counts once, even though "awesome" is a kind word.
fn count_kind_phrases(lower: &str) -> usize {
    kind_occurrences(lower)
        .filter(|&inner| !kind_occurrences(lower).any(|outer| inner.is_inside(outer)))
        .count()
}

/// The first phrase of [`UNKIND_THANKS`] that `lower`, a normalized line, says outside a longer
/// kind phrase.
///
/// For example, "thanks to" doesn't turn around "thanks to you".
fn first_unkind(lower: &str) -> Option<&'static str> {
    UNKIND_THANKS.iter().copied().find(|phrase| {
        said(lower, phrase)
            .any(|unkind| !kind_occurrences(lower).any(|kind| unkind.is_inside(kind)))
    })
}

/// The occurrences of the kind phrases in `lower`, a normalized line, that count.
fn kind_occurrences(lower: &str) -> impl Iterator<Item = Said<'_>> {
    KIND_LISTS.into_iter().flatten().flat_map(|phrase| Reading::Kind.occurrences(lower, phrase))
}
