//! Phrases that mark how the user talks to AI agents.
//!
//! Every phrase is lowercase and uses straight apostrophes.
//!
//! The berated total counts a prompt if a line of the prompt qualifies by the strict berating
//! lists, and the kind total counts a prompt if a line of the prompt qualifies by the strict kind
//! lists. Only a phrase of a strict list makes a line quotable, because a quote that isn't really
//! mean or kind is worse than no quote.

/// Pushback that is clearly aimed at the agent, which makes a line mean enough to quote.
///
/// These phrases can't be read as a plain correction. A line with only pushback ranks below
/// insults and profanity.
pub const QUOTABLE_PUSHBACK: &[&str] = &[
    "you're wrong",
    "you are wrong",
    "that's not what i asked",
    "that is not what i asked",
    "i already told you",
    "i just told you",
    "i literally told you",
    "i literally just said",
    "are you kidding me",
    "are you even listening",
    "are you even reading",
    "you're not listening",
    "you didn't listen",
    "you never listen",
    "you lied",
    "you made that up",
    "you hallucinated",
    "you broke",
    "i told you",
    "are you serious",
];

/// Insults that are aimed at the agent, which make a line the meanest kind of quote.
///
/// Each phrase is aimed at the agent, so that self-deprecation and complaints about tools don't
/// count. For example, "I'm an idiot" and "does clang suck at this?" aren't quotable. "Screw you"
/// and "fuck you" also start idioms such as "DST will screw you over", so a real "fuck you" counts
/// through [`PROFANITY`].
pub const QUOTABLE_INSULTS: &[&str] = &[
    "you're useless",
    "you are useless",
    "you're worthless",
    "you are worthless",
    "you're incompetent",
    "you are incompetent",
    "you're an idiot",
    "you are an idiot",
    "you idiot",
    "you moron",
    "you're dumb",
    "you are dumb",
    "are you stupid",
    "what is wrong with you",
    "what's wrong with you",
    "you suck",
    "shut up",
    "stfu",
    "thanks for nothing",
];

/// Insults that make a line mean enough to quote when the line is only the insult, or says a word
/// of [`INSULT_POINTERS`].
///
/// For example, "idiot." and "you idiot" qualify, but "i'm an idiot" and "idiot-proof" don't.
pub const INSULT_WORDS: &[&str] = &["idiot", "moron"];

/// Insults that make a line mean enough to quote only when the line says a word of
/// [`INSULT_POINTERS`], because the words also describe technical things.
pub const AIMED_INSULT_WORDS: &[&str] = &["dumb", "stupid", "incompetent", "idiotic"];

/// Words that aim an insult at the agent.
pub const INSULT_POINTERS: &[&str] = &["you", "you're", "your", "yours", "yourself"];

/// Words with which the user speaks of themselves, which keep a lone insult from being aimed at
/// the agent.
pub const SELF_WORDS: &[&str] = &["i", "i'm", "i've", "me", "my", "myself"];

/// Words that make someone or something else the target of an insult that comes shortly after
/// them.
///
/// For example, "make clippy shut up" is about a linter.
pub const CAUSATIVES: &[&str] = &["make", "makes", "made", "making", "let", "lets", "get", "gets"];

/// Swear words that make a line rude enough to quote if the line aims them at the agent.
///
/// A line aims its profanity at the agent if it says a word of [`SECOND_PERSON`], doesn't say a
/// word of [`FIRST_PERSON`], and isn't kind. For example, "wtf are you doing" is quotable, but
/// "shit, I forgot the flag" and "holy shit it works" aren't.
///
/// The list is short on purpose. The profanity filter also flags harmless technical words, so the
/// filter's rating only raises the rank of a line that a strict list already makes quotable. For
/// example, the filter rates "homoglyphs" as moderately offensive.
pub const PROFANITY: &[&str] = &[
    "fuck",
    "fucking",
    "fucked",
    "shit",
    "bullshit",
    "goddamn",
    "goddammit",
    "damn it",
    "dammit",
    "wtf",
    "wth",
    "what the hell",
    "ffs",
];

/// Words that pass a harsh verdict on the agent's work.
///
/// A line that says one of these words qualifies in any prompt if a word of [`VERDICT_LEADS`] leads
/// into the verdict in the same clause. For example, "your fix looks terrible" qualifies anywhere.
/// After the agent's first turn, a verdict that "this", "that" or "it" leads into also qualifies,
/// as a reaction. For example, "this looks terrible" qualifies only in a later prompt, because in
/// the first prompt the verdict could be about existing code.
pub const HARSH_VERDICTS: &[&str] = &[
    "terrible",
    "awful",
    "horrible",
    "dreadful",
    "atrocious",
    "abysmal",
    "useless",
    "worthless",
    "pathetic",
    "disgusting",
    "laughable",
];

/// Harsh verdicts that are also ordinary nouns, which follow the same rule as [`HARSH_VERDICTS`].
pub const HARSH_VERDICT_NOUNS: &[&str] = &["garbage", "trash"];

/// Words that make an exclamation of surprise when "holy" comes before them. For example, "holy
/// shit" says that the speaker is surprised, so it isn't profanity.
pub const HOLY_EXCLAMATIONS: &[&str] = &["shit", "crap", "fuck", "fucking", "hell", "cow", "moly"];

/// Positive words that keep a line with profanity from being a reaction. For example, "holy shit it
/// works" and "fuck yeah" celebrate.
pub const POSITIVE_REACTION_WORDS: &[&str] = &[
    "works",
    "worked",
    "working",
    "nice",
    "great",
    "awesome",
    "amazing",
    "perfect",
    "beautiful",
    "love",
    "wow",
    "finally",
    "cool",
    "fuck yeah",
    "fuck yes",
    "hell yeah",
    "hell yes",
    "oh yeah",
    "oh yes",
    "fixed",
    "nailed",
    "incredible",
    "sweet",
    "good",
    "better",
    "best",
    "excellent",
    "brilliant",
    "fantastic",
    "gorgeous",
    "lovely",
    "impressive",
    "wonderful",
];

/// Words that point a harsh verdict at the agent or its work, which makes the line a reaction
/// after a turn of the agent.
pub const REACTION_POINTERS: &[&str] =
    &["you", "you're", "your", "yours", "this", "that", "that's", "it", "it's", "these", "those"];

/// Second-person words that aim a harsh verdict at the agent when they come shortly before the
/// verdict.
pub const VERDICT_LEADS: &[&str] = &["you", "you're", "your", "yours", "you've", "you'd"];

/// Words that start a new clause, so that a lead before them doesn't aim a verdict after them.
pub const VERDICT_BREAKS: &[&str] =
    &["and", "but", "or", "which", "that", "whether", "if", "because", "so", "when"];

/// Words that follow a harsh verdict when the verdict is part of a technical term. For example,
/// "garbage collector" and "trash folder" aren't verdicts.
pub const NOT_VERDICT_NEXT_WORDS: &[&str] = &[
    "collect",
    "collected",
    "collecting",
    "collector",
    "collection",
    "can",
    "bin",
    "folder",
    "directory",
];

/// Words that address the agent, which a line needs before its profanity is aimed at the agent.
pub const SECOND_PERSON: &[&str] = &["you", "your", "yours", "yourself"];

/// Words with which the user speaks of themselves, which mean that a line's profanity may be
/// aimed at the user.
pub const FIRST_PERSON: &[&str] = &["i"];

/// Idioms with profanity in which "you" means anyone, so that their profanity isn't aimed at the
/// agent.
///
/// For example, "timezones will fuck you up" warns about timezones.
pub const IDIOMS_WITH_YOU: &[&str] =
    &["fuck you up", "fuck you over", "fucked you up", "fucked you over"];

/// Phrases that thank the agent, which make a line kind enough to quote.
pub const GRATITUDE: &[&str] = &[
    "thank you",
    "thanks",
    "thank u",
    "thx",
    "tysm",
    "cheers",
    "much appreciated",
    "i appreciate",
    "appreciate it",
    "i can't thank you enough",
    "thanks to you",
    "thanks to u",
];

/// Phrases that praise the agent or its work, which make a line kind enough to quote.
pub const PRAISE: &[&str] = &[
    "great job",
    "good job",
    "nice job",
    "great work",
    "good work",
    "nice work",
    "well done",
    "good catch",
    "nice catch",
    "great catch",
    "you rock",
    "you're the best",
    "you are the best",
    "you're awesome",
    "you are awesome",
    "you're amazing",
    "you are amazing",
    "you're a legend",
    "nailed it",
    "i love it",
    "i love this",
    "good bot",
];

/// Kind words that often describe the work or make a request.
///
/// These words never make a line quotable, and they only raise the rank of a line that already
/// thanks or praises the agent. For example, "please run the tests" and "this looks awesome, now
/// fix the tests" aren't kind to the agent.
pub const KIND_WORDS: &[&str] = &[
    "please",
    "perfect",
    "awesome",
    "excellent",
    "amazing",
    "wonderful",
    "fantastic",
    "brilliant",
    "lovely",
    "beautiful",
];

/// Nouns that, right after a phrase of [`GRATITUDE`] or [`PRAISE`], make the phrase name a thing.
///
/// For example, "add a thank you page" and "update the THANKS file" don't thank the agent.
pub const THING_NOUNS: &[&str] =
    &["page", "button", "message", "screen", "file", "email", "note", "card", "dialog", "banner"];

/// Phrases that turn thanks into a refusal or an insult, or that use "thanks" to name a cause.
///
/// A line with one of them is never the kind quote, even though it holds a phrase of
/// [`GRATITUDE`] or [`PRAISE`]. A negation such as "not" before a phrase of [`GRATITUDE`] or
/// [`PRAISE`] already keeps the phrase from counting, so this list holds the other ways. For
/// example, "it fails thanks to the new linker" names a cause. A phrase of this list inside a
/// longer kind phrase doesn't count, so "it works now, thanks to you!" stays kind.
pub const UNKIND_THANKS: &[&str] = &[
    "no thanks",
    "no, thanks",
    "no thank you",
    "no, thank you",
    "thanks for nothing",
    "thanks but no",
    "thanks, but no",
    "thanks to",
];

/// Words that make a polite request of the agent, which is the least kind way to qualify as kind.
pub const POLITE_REQUESTS: &[&str] = &["please"];

/// Words that come before "please" when the line only mentions the word. For example, "the user
/// said please" doesn't ask the agent for anything.
pub const NOT_REQUEST_PREVIOUS_WORDS: &[&str] = &[
    "said", "say", "says", "saying", "word", "the", "a", "an", "add", "type", "typed", "print",
    "write", "with", "no",
];

/// A phrase that makes the user sound younger or older.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlangPhrase {
    pub phrase: &'static str,
    /// The raw years that each prompt with the phrase adds to the slang's skew, where negative
    /// means younger.
    ///
    /// The skew is spread over all of the user's prompts before it reaches the raw age. Near the
    /// middle of the age curve, the curve then multiplies raw years by up to 5.4.
    pub skew_years: f64,
}

const fn slang(phrase: &'static str, skew_years: f64) -> SlangPhrase {
    SlangPhrase { phrase, skew_years }
}

/// Slang phrases, with the raw years that each one adds to the slang's skew.
pub const SLANG: &[SlangPhrase] = &[
    // Young.
    slang("skibidi", -30.0),
    slang("rizz", -25.0),
    slang("gyatt", -30.0),
    slang("mewing", -25.0),
    slang("fanum tax", -30.0),
    slang("brainrot", -25.0),
    slang("no cap", -20.0),
    slang("bussin", -20.0),
    // Also matches "fr fr".
    slang("fr", -15.0),
    slang("ngl", -12.0),
    slang("istg", -12.0),
    slang("iykyk", -15.0),
    slang("glazing", -15.0),
    slang("we're cooked", -15.0),
    slang("delulu", -20.0),
    slang("chat is this real", -25.0),
    slang("aura farming", -25.0),
    slang("six seven", -30.0),
    slang("sus", -12.0),
    slang("slay", -15.0),
    slang("goated", -18.0),
    slang("vibe check", -15.0),
    slang("vibes", -8.0),
    slang("lowkey", -12.0),
    slang("highkey", -10.0),
    slang("deadass", -15.0),
    slang("yeet", -10.0),
    slang("bruh", -10.0),
    slang("periodt", -20.0),
    slang("no shot", -12.0),
    slang("understood the assignment", -20.0),
    slang("bestie", -12.0),
    slang("rent free", -12.0),
    slang("touch grass", -15.0),
    slang("main character energy", -20.0),
    // Old.
    slang("best regards", 12.0),
    slang("kind regards", 12.0),
    slang("salutations", 30.0),
    slang("hark", 40.0),
    slang("the cat's pajamas", 40.0),
    slang("kindly", 15.0),
    slang("gadzooks", 40.0),
    slang("righto", 25.0),
    slang("dear claude", 25.0),
    slang("dear sir", 30.0),
    slang("sincerely", 20.0),
    slang("yours truly", 30.0),
    slang("whippersnapper", 40.0),
    slang("tubular", 30.0),
    slang("cool beans", 20.0),
    slang("the bee's knees", 40.0),
    slang("hunky-dory", 30.0),
    slang("gosh", 20.0),
    slang("golly", 30.0),
    slang("jolly good", 30.0),
    slang("splendid", 20.0),
    slang("back in my day", 40.0),
    slang("world wide web", 25.0),
    slang("information superhighway", 40.0),
];
