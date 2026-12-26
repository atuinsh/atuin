//! Counting the prompts in which the user berated or was kind to an agent.
//!
//! A prompt counts toward a total if one of its lines qualifies by the strict rules, so that every
//! counted prompt has a line that could be the quote.

use atuin_client::ai_session::UserPrompt;
use atuin_common::secrets::Redactor;
use jiff::Timestamp;

use super::MannersTally;
use super::lines::{Qualified, Turn, qualified};
use super::wording::normalize_into;
use crate::command::client::wrapped::facts::prompt_text::conversational_text;

/// A prompt that the user wrote in conversation, as the totals count it.
pub struct CountedPrompt<'a> {
    /// The conversational text of the prompt.
    pub text: &'a str,
    /// `text`, normalized.
    pub lower: &'a str,
    pub at: Timestamp,
    /// Whether a line of the prompt qualifies as berating by the strict rules.
    pub berated: bool,
    /// Whether a line of the prompt qualifies as kind by the strict rules.
    pub kind: bool,
    /// Whether the prompt follows a turn of the agent.
    pub turn: Turn,
}

/// Calls `each` with every prompt that the user wrote in conversation, in order.
///
/// Prompts that are pastes are skipped. `redactor` redacts the lines that the strict rules read.
pub fn count_prompts<'a>(
    prompts: impl IntoIterator<Item = &'a UserPrompt>,
    redactor: &Redactor,
    mut each: impl FnMut(&CountedPrompt<'_>),
) {
    let mut lower = String::new();
    let mut scratch = String::new();
    for prompt in prompts {
        let Some(text) = conversational_text(&prompt.text) else {
            continue;
        };
        normalize_into(&mut lower, &text);
        let turn = if prompt.initial {
            Turn::Initial
        } else {
            Turn::Later
        };
        let Qualified { berated, kind } = qualified(redactor, &text, &mut scratch, turn);
        each(&CountedPrompt {
            text: &text,
            lower: &lower,
            at: prompt.timestamp,
            berated,
            kind,
            turn,
        });
    }
}

/// Adds `prompt` to the counts of `tally`.
pub fn count(tally: &mut MannersTally, prompt: &CountedPrompt<'_>) {
    tally.prompts += 1;
    tally.berated += u32::from(prompt.berated);
    tally.kind += u32::from(prompt.kind);
}
