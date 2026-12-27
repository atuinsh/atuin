//! Counting how often the user berated and thanked their AI agents, and which slang they used.
//!
//! Strict rules count the berated prompts and the kind prompts, and pick the quotes from the same
//! lines, so that a count above zero comes with a quote unless every qualifying line holds a secret.
//! A long qualifying line is quoted as an excerpt.

#[cfg(feature = "ai")]
mod excerpt;
#[cfg(feature = "ai")]
mod explain;
#[cfg(feature = "ai")]
mod lines;
#[cfg(feature = "ai")]
mod prompts;
#[cfg(feature = "ai")]
mod quotes;
#[cfg(feature = "ai")]
mod strict;
#[cfg(feature = "ai")]
mod tally;
#[cfg(feature = "ai")]
mod wording;

use jiff::Timestamp;

#[cfg(feature = "ai")]
pub use self::explain::QuoteExplanation;
#[cfg(feature = "ai")]
pub use self::tally::tally_prompts;
use crate::command::client::wrapped::content::phrases::SlangPhrase;

/// The longest quote, in graphemes.
#[cfg_attr(not(feature = "ai"), allow(dead_code, reason = "only the thread facts use it"))]
pub const QUOTE_MAX: usize = 80;

/// A line that the user wrote, safe to show on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    pub text: String,
    pub at: Timestamp,
}

/// How often the user berated and thanked their agents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MannersTally {
    /// The prompts that were tallied.
    pub prompts: u32,
    pub berated: u32,
    pub kind: u32,
    pub berated_quote: Option<Quote>,
    pub kind_quote: Option<Quote>,
}

/// The slang that the user used.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SlangTally {
    /// The prompts that contained slang.
    pub prompts: u32,
    /// All of the prompts that were tallied, with or without slang.
    pub all_prompts: u32,
    /// The sum of the matched phrases' skews, where negative means younger.
    pub skew_years: f64,
    /// Each phrase that matched, in the order of its first match.
    pub phrases: Vec<PhraseCount>,
}

/// A slang phrase, and the number of prompts that contained it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhraseCount {
    pub phrase: SlangPhrase,
    pub prompts: u32,
}

/// What the wording of the user's prompts says about them.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(not(feature = "ai"), allow(dead_code, reason = "only the thread facts use it"))]
pub struct PromptTallies {
    pub manners: MannersTally,
    pub slang: SlangTally,
}
