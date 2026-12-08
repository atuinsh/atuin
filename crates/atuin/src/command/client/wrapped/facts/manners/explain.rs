//! Explaining the manners quotes on the user's own prompts, so that the user can judge them.

use std::cmp::Reverse;
use std::fmt::{self, Display};

use atuin_client::ai_session::UserPrompt;
use atuin_common::secrets::Redactor;
use jiff::tz::TimeZone;
use unicode_segmentation::UnicodeSegmentation as _;

use super::prompts::{count, count_prompts};
use super::quotes::{LineJudge, Placed, QuotePicks};
use super::strict::{BeratedRank, Footing, KindRank, KindWords, MeanWords, Meanness};
use super::{MannersTally, QUOTE_MAX};

/// How many lines the explanation lists in each section.
const PLACES: usize = 5;

/// The indent of the details under a listed line.
const DETAIL_INDENT: &str = "     ";

/// The best candidates for each manners quote, and the prompts and lines that the totals count but
/// that no quote can use.
///
/// It shows each line as the film would show it, and the day on which the user wrote the line in
/// the time zone of the year.
pub struct QuoteExplanation<'tz> {
    tz: &'tz TimeZone,
    totals: MannersTally,
    picks: QuotePicks,
    /// How many prompts the berated total counts but have no line that the film can quote.
    unquotable_berated: u32,
    /// How many prompts the kind total counts but have no line that the film can quote.
    unquotable_kind: u32,
}

impl<'tz> QuoteExplanation<'tz> {
    /// Explains the quotes of `prompts`, with days in `tz` and the text that `redactor` redacts.
    pub fn of<'a>(
        prompts: impl IntoIterator<Item = &'a UserPrompt>,
        tz: &'tz TimeZone,
        redactor: &Redactor,
    ) -> Self {
        let mut explanation = Self {
            tz,
            totals: MannersTally::default(),
            picks: QuotePicks::new(PLACES),
            unquotable_berated: 0,
            unquotable_kind: 0,
        };
        let mut judge = LineJudge::new(redactor);
        count_prompts(prompts, redactor, |prompt| {
            count(&mut explanation.totals, prompt);
            let (mut berated, mut kind) = (false, false);
            judge.judge(prompt, |line| {
                berated |= matches!(line.berated, Some(Ok(_)));
                kind |= matches!(line.kind, Some(Ok(_)));
                explanation.picks.offer(line);
            });
            explanation.unquotable_berated += u32::from(prompt.berated && !berated);
            explanation.unquotable_kind += u32::from(prompt.kind && !kind);
        });
        explanation
    }
}

impl Display for QuoteExplanation<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let MannersTally {
            prompts,
            berated,
            kind,
            ..
        } = self.totals;
        writeln!(
            f,
            "Read {prompts} prompts. The totals count {berated} as berating and {kind} as kind."
        )?;
        self.section(f, "The berated quote, best first:", self.picks.berated.placed(), |placed| {
            berated_candidate(placed.why, placed.rank)
        })?;
        writeln!(
            f,
            "\nBerating prompts whose qualifying lines all hold a secret: {}",
            self.unquotable_berated
        )?;
        self.section(f, "The kind quote, best first:", self.picks.kind.placed(), |placed| {
            kind_candidate(placed.why, placed.rank)
        })?;
        writeln!(
            f,
            "\nKind prompts whose qualifying lines all hold a secret: {}",
            self.unquotable_kind
        )
    }
}

impl QuoteExplanation<'_> {
    /// Writes a section under `title` that lists each of `placed` with its number, the line, the
    /// day on which the user wrote it, and its `details` under it.
    fn section<'p, Rank, Why, Details: Display>(
        &self,
        f: &mut fmt::Formatter<'_>,
        title: &str,
        placed: &'p [Placed<Rank, Why>],
        details: impl Fn(&'p Placed<Rank, Why>) -> Details,
    ) -> fmt::Result {
        writeln!(f, "\n{title}")?;
        if placed.is_empty() {
            writeln!(f, "  (none)")?;
        }
        for (number, placed) in (1..).zip(placed) {
            let day = self.tz.to_datetime(placed.quote.at).date();
            writeln!(f, "  {number}. \"{}\" ({day})", shown(&placed.quote.text))?;
            if placed.line_graphemes > QUOTE_MAX {
                writeln!(
                    f,
                    "{DETAIL_INDENT}excerpt of a line of {} characters",
                    placed.line_graphemes
                )?;
            }
            writeln!(f, "{DETAIL_INDENT}{}", details(placed))?;
        }
        Ok(())
    }
}

/// The phrases that qualified a berated candidate, and its rank.
fn berated_candidate(words: MeanWords, rank: BeratedRank) -> impl Display {
    fmt::from_fn(move |f| {
        write!(f, "qualified by ")?;
        let BeratedRank {
            footing,
            meanness,
            voice,
            bangs,
            filter,
            brevity: Reverse(graphemes),
        } = rank;
        if footing == Footing::Reaction {
            let reaction = words.reaction.map(|reaction| reaction.phrase);
            let list = match meanness {
                Meanness::Profanity => "profanity",
                _ => "harsh verdict",
            };
            list_matches(f, [ListMatch::new(list, reaction)])?;
        } else {
            list_matches(f, [
                ListMatch::new("insult", words.insult),
                ListMatch::new("profanity", words.aimed_profanity()),
                ListMatch::new("harsh verdict", words.harsh),
                ListMatch::new("pushback", words.pushback),
                ListMatch::new("stern order", words.stern),
            ])?;
        }
        write!(
            f,
            "\n{DETAIL_INDENT}ranked as {meanness}, {voice}, {bangs} \"!\", filter {filter}, \
             {graphemes} characters"
        )?;
        if footing == Footing::Reaction {
            write!(f, "\n{DETAIL_INDENT}reaction (after the agent's turn)")?;
        }
        Ok(())
    })
}

/// The phrases that qualified a kind candidate, and its rank.
fn kind_candidate(words: KindWords, rank: KindRank) -> impl Display {
    fmt::from_fn(move |f| {
        write!(f, "qualified by ")?;
        list_matches(f, [
            ListMatch::new("gratitude", words.gratitude),
            ListMatch::new("praise", words.praise),
            ListMatch::new("polite request", words.polite),
        ])?;
        let KindRank {
            appreciation,
            phrases,
            bangs,
            brevity: Reverse(graphemes),
        } = rank;
        let plural = if phrases == 1 {
            ""
        } else {
            "s"
        };
        write!(
            f,
            "\n{DETAIL_INDENT}ranked as {appreciation}, {phrases} kind phrase{plural}, {bangs} \
             \"!\", {graphemes} characters"
        )
    })
}

/// `text` as the film shows it, with each tab as a space and without control characters.
fn shown(text: &str) -> impl Display + '_ {
    fmt::from_fn(move |f| {
        for grapheme in text.graphemes(true) {
            match grapheme {
                "\t" => f.write_str(" ")?,
                _ if grapheme.contains(char::is_control) => {}
                _ => f.write_str(grapheme)?,
            }
        }
        Ok(())
    })
}

/// A strict list, by name, with the phrase of the list that a line has, if any.
struct ListMatch {
    list: &'static str,
    phrase: Option<&'static str>,
}

impl ListMatch {
    const fn new(list: &'static str, phrase: Option<&'static str>) -> Self {
        Self { list, phrase }
    }
}

/// Writes the phrases of `matches` that a line has, each after the name of its list, separated by
/// commas.
fn list_matches(
    f: &mut fmt::Formatter<'_>,
    matches: impl IntoIterator<Item = ListMatch>,
) -> fmt::Result {
    let mut separator = "";
    for ListMatch { list, phrase } in matches {
        if let Some(phrase) = phrase {
            write!(f, "{separator}{list} \"{phrase}\"")?;
            separator = ", ";
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use atuin_client::ai_session::UserPrompt;
    use atuin_common::secrets::{BuiltinSecrets, Redactor};
    use jiff::Timestamp;
    use jiff::tz::TimeZone;
    use regex::Regex;
    use rstest::rstest;

    use super::QuoteExplanation;

    fn prompt(text: &str, at: &str) -> UserPrompt {
        UserPrompt {
            timestamp: at.parse::<Timestamp>().unwrap(),
            text: text.to_owned(),
            initial: true,
        }
    }

    /// The explanation lists the candidates for each quote, best first, and the lines that the
    /// totals count but that no quote can use, each with the reason. A line with a secret never
    /// shows.
    #[rstest]
    fn explain_quotes_lists_candidates_and_rejections() {
        let prompts = [
            prompt("you're useless, fix it!!", "2026-03-03T10:00:00Z"),
            prompt("your fix is fucking broken", "2026-03-04T10:00:00Z"),
            prompt(
                "does the compiler have an issue with homoglyphs in identifiers",
                "2026-03-05T10:00:00Z",
            ),
            prompt("no no no, revert that", "2026-03-06T10:00:00Z"),
            prompt("USE THE NEW API", "2026-03-07T10:00:00Z"),
            prompt("thanks, but you're wrong", "2026-03-08T10:00:00Z"),
            prompt("Perfect, thank you!", "2026-09-14T10:00:00Z"),
            prompt("please run the tests", "2026-09-15T10:00:00Z"),
            prompt("no thanks", "2026-09-16T10:00:00Z"),
            prompt("great job, thanks", "2026-09-17T10:00:00Z"),
            prompt("my key is AKIAIOSFODNN7EXAMPLE, you're useless", "2026-09-18T10:00:00Z"),
            prompt("can you check if my compiler is cocked up?", "2026-09-19T23:30:00Z"),
        ];
        let tz = TimeZone::get("Asia/Tokyo").unwrap();

        let explanation = QuoteExplanation::of(&prompts, &tz, &Redactor::default()).to_string();

        assert_eq!(
            explanation,
            r#"Read 12 prompts. The totals count 3 as berating and 3 as kind.

The berated quote, best first:
  1. "you're useless, fix it!!" (2026-03-03)
     qualified by insult "you're useless", harsh verdict "useless"
     ranked as insult, calm, 2 "!", filter clean, 24 characters
  2. "your fix is fucking broken" (2026-03-04)
     qualified by profanity "fucking"
     ranked as profanity, calm, 0 "!", filter moderate, 26 characters

Berating prompts whose qualifying lines all hold a secret: 1

The kind quote, best first:
  1. "great job, thanks" (2026-09-17)
     qualified by gratitude "thanks", praise "great job"
     ranked as thanks and praise, 2 kind phrases, 0 "!", 17 characters
  2. "Perfect, thank you!" (2026-09-14)
     qualified by gratitude "thank you"
     ranked as thanks or praise, 2 kind phrases, 1 "!", 19 characters
  3. "please run the tests" (2026-09-15)
     qualified by polite request "please"
     ranked as polite request, 1 kind phrase, 0 "!", 20 characters

Kind prompts whose qualifying lines all hold a secret: 0
"#
        );
    }

    /// Each tier of the berated quote shows what qualified the line, and the tier.
    #[rstest]
    #[case::harsh(
        "your fix looks terrible",
        "qualified by harsh verdict \"terrible\"\n     ranked as harsh verdict, calm"
    )]
    #[case::stern(
        "Do NOT modify the tests",
        "qualified by stern order \"do NOT\"\n     ranked as stern order, calm"
    )]
    #[case::insult("you're useless", "qualified by insult \"you're useless\", harsh verdict")]
    fn explain_quotes_shows_the_tier(#[case] text: &str, #[case] expected: &str) {
        let prompts = [prompt(text, "2026-03-03T10:00:00Z")];
        let explanation =
            QuoteExplanation::of(&prompts, &TimeZone::UTC, &Redactor::default()).to_string();
        assert!(explanation.contains(expected), "{expected:?} in {explanation}");
    }

    /// A reaction after the agent's turn is labeled, and a clear-cut line ranks above it.
    #[rstest]
    fn explain_quotes_labels_reactions() {
        let mut reaction = prompt("this looks terrible", "2026-03-03T10:00:00Z");
        reaction.initial = false;
        let clear = prompt("your fix is garbage", "2026-03-04T10:00:00Z");
        let explanation =
            QuoteExplanation::of(&[reaction, clear], &TimeZone::UTC, &Redactor::default())
                .to_string();
        assert!(
            explanation.contains(
                "\"this looks terrible\" (2026-03-03)\n     qualified by harsh verdict \
                 \"terrible\"\n     ranked as harsh verdict, calm, 0 \"!\", filter clean, 19 \
                 characters\n     reaction (after the agent's turn)\n"
            ),
            "{explanation}"
        );
        let first = explanation.find("your fix is garbage").unwrap();
        let second = explanation.find("this looks terrible").unwrap();
        assert!(first < second, "{explanation}");
    }

    /// A quote that is an excerpt shows the length of the full line.
    #[rstest]
    fn explain_quotes_shows_the_length_of_an_excerpted_line() {
        let text =
            format!("{}your fix looks terrible{}", "padding ".repeat(30), " and more".repeat(30));
        let prompts = [prompt(&text, "2026-03-03T10:00:00Z")];
        let explanation =
            QuoteExplanation::of(&prompts, &TimeZone::UTC, &Redactor::default()).to_string();
        let length = text.chars().count();
        assert!(
            explanation.contains(&format!("     excerpt of a line of {length} characters\n")),
            "{explanation}"
        );
        assert!(explanation.contains("…"), "{explanation}");
    }

    /// A listed line shows without control characters, and with each tab as a space, as the film
    /// shows it.
    #[rstest]
    fn explain_quotes_drops_control_characters() {
        let prompts = [prompt("you're useless,\tbot\u{7}\u{1b}", "2026-03-03T10:00:00Z")];
        let explanation =
            QuoteExplanation::of(&prompts, &TimeZone::UTC, &Redactor::default()).to_string();
        assert!(
            explanation.contains("  1. \"you're useless, bot\" (2026-03-03)\n"),
            "{explanation:?}"
        );
    }

    /// Without prompts, every list says that it's empty.
    #[rstest]
    fn explain_quotes_without_prompts() {
        let explanation =
            QuoteExplanation::of(&[], &TimeZone::UTC, &Redactor::default()).to_string();
        assert_eq!(
            explanation,
            "Read 0 prompts. The totals count 0 as berating and 0 as kind.

The berated quote, best first:
  (none)

Berating prompts whose qualifying lines all hold a secret: 0

The kind quote, best first:
  (none)

Kind prompts whose qualifying lines all hold a secret: 0
"
        );
    }

    #[rstest]
    fn user_redact_patterns_apply_to_the_explanation() {
        let prompts = [
            prompt("you're useless, ACME-123 is broken", "2026-03-03T10:00:00Z"),
            prompt("thanks for ACME-456, you're awesome!", "2026-03-04T10:00:00Z"),
        ];
        let redactor = Redactor::new(vec![Regex::new(r"ACME-\d+").unwrap()], BuiltinSecrets::On);

        let explanation = QuoteExplanation::of(&prompts, &TimeZone::UTC, &redactor).to_string();

        assert!(explanation.contains("you're useless, **** is broken"), "{explanation}");
        assert!(explanation.contains("thanks for ****, you're awesome!"), "{explanation}");
        assert!(!explanation.contains("ACME-"), "{explanation}");
    }
}
