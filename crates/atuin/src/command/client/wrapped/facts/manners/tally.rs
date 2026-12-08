//! Tallying the manners and the slang of the user's prompts.

use atuin_client::ai_session::UserPrompt;
use atuin_common::secrets::Redactor;

use super::prompts::{count, count_prompts};
use super::quotes::{LineJudge, QuotePicks};
use super::wording::count_phrase;
use super::{PhraseCount, PromptTallies, SlangTally};
use crate::command::client::wrapped::content::phrases::{SLANG, SlangPhrase};

/// Tallies the manners and slang of the prompts.
///
/// Prompts that are pastes are skipped.
pub fn tally_prompts<'a>(
    prompts: impl IntoIterator<Item = &'a UserPrompt>,
    redactor: &Redactor,
) -> PromptTallies {
    let mut tallies = PromptTallies::default();
    let mut judge = LineJudge::new(redactor);
    let mut picks = QuotePicks::new(1);
    count_prompts(prompts, redactor, |prompt| {
        count(&mut tallies.manners, prompt);
        judge.judge(prompt, |line| picks.offer(line));
        tally_slang(&mut tallies.slang, prompt.lower);
    });
    tallies.manners.berated_quote = picks.berated.into_best();
    tallies.manners.kind_quote = picks.kind.into_best();
    tallies
}

/// Adds the slang of `lower`, which is a normalized prompt, to `slang`.
fn tally_slang(slang: &mut SlangTally, lower: &str) {
    slang.all_prompts += 1;
    let mut matched = 0_u32;
    let mut skew = 0.0;
    for phrase in SLANG.iter().filter(|phrase| count_phrase(lower, phrase.phrase) > 0) {
        matched += 1;
        skew += phrase.skew_years;
        count_slang(&mut slang.phrases, *phrase);
    }
    if matched > 0 {
        slang.prompts += 1;
        slang.skew_years += skew;
    }
}

/// Counts one more prompt that contained `phrase`.
fn count_slang(phrases: &mut Vec<PhraseCount>, phrase: SlangPhrase) {
    match phrases.iter_mut().find(|count| count.phrase.phrase == phrase.phrase) {
        Some(count) => count.prompts += 1,
        None => phrases.push(PhraseCount { phrase, prompts: 1 }),
    }
}

#[cfg(test)]
mod tests {
    use atuin_client::ai_session::UserPrompt;
    use atuin_common::secrets::{BuiltinSecrets, Redactor, contains_secret};
    use clap::ValueEnum as _;
    use jiff::Timestamp;
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use proptest::prelude::*;
    use rstest::{fixture, rstest};
    use unicode_segmentation::UnicodeSegmentation as _;

    use super::super::lines::Turn;
    use super::super::strict::LineWords;
    use super::super::wording::normalize_into;
    use super::super::{PromptTallies, QUOTE_MAX};
    use super::{SLANG, count_phrase, tally_prompts};
    use crate::command::client::wrapped::content::phrases::{
        AIMED_INSULT_WORDS, CAUSATIVES, FIRST_PERSON, GRATITUDE, HARSH_VERDICT_NOUNS,
        HARSH_VERDICTS, HOLY_EXCLAMATIONS, IDIOMS_WITH_YOU, INSULT_POINTERS, INSULT_WORDS,
        KIND_WORDS, NOT_REQUEST_PREVIOUS_WORDS, NOT_VERDICT_NEXT_WORDS, POLITE_REQUESTS,
        POSITIVE_REACTION_WORDS, PRAISE, PROFANITY, QUOTABLE_INSULTS, QUOTABLE_PUSHBACK,
        REACTION_POINTERS, SECOND_PERSON, SELF_WORDS, THING_NOUNS, UNKIND_THANKS, VERDICT_BREAKS,
        VERDICT_LEADS,
    };
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::period::WrappedYear;

    fn tally(prompts: &[UserPrompt]) -> PromptTallies {
        tally_prompts(prompts, &Redactor::default())
    }

    /// A redactor with a pattern of the user's own, as `[security] redact_patterns` configures.
    #[fixture]
    fn acme() -> Redactor {
        Redactor::new(vec![regex::Regex::new(r"ACME-\d+").unwrap()], BuiltinSecrets::On)
    }

    fn prompts<'a>(texts: impl IntoIterator<Item = &'a str>) -> Vec<UserPrompt> {
        texts
            .into_iter()
            .enumerate()
            .map(|(index, text)| UserPrompt {
                timestamp: Timestamp::from_second(1_000 + i64::try_from(index).unwrap()).unwrap(),
                text: text.to_owned(),
                initial: true,
            })
            .collect()
    }

    /// Prompts that follow a turn of the agent, so that none is initial.
    fn later<'a>(texts: impl IntoIterator<Item = &'a str>) -> Vec<UserPrompt> {
        let mut prompts = prompts(texts);
        for prompt in &mut prompts {
            prompt.initial = false;
        }
        prompts
    }

    /// A harsh reaction or a swear word at nothing in particular counts as berating only in a prompt
    /// that follows a turn of the agent.
    #[rstest]
    #[case::terrible_initial("this looks terrible", true, 0)]
    #[case::terrible_later("this looks terrible", false, 1)]
    #[case::garbage_later("well, it's printing a bunch of garbage to the terminal", false, 1)]
    #[case::terrible_alone_later("terrible.", false, 1)]
    #[case::terrible_alone_initial("terrible.", true, 0)]
    #[case::stern_initial("Do NOT push to github", true, 1)]
    #[case::stern_later("Do NOT push to github", false, 1)]
    #[case::aimed_initial("your fix is garbage", true, 1)]
    #[case::wtf_later("wtf is this", false, 1)]
    #[case::wtf_initial("wtf is this", true, 0)]
    #[case::what_the_hell_later("what the hell is this", false, 1)]
    #[case::what_the_hell_initial("what the hell is this", true, 0)]
    #[case::wth_later("wth is this", false, 1)]
    #[case::wth_initial("wth is this", true, 0)]
    #[case::forgot_the_flag_later("shit, I forgot the flag", false, 0)]
    #[case::happy_swearing_later("holy shit it works", false, 0)]
    #[case::not_working_later("fuck, it's not working", false, 1)]
    #[case::still_not_fixed_later("wtf, still isn't fixed", false, 1)]
    #[case::no_longer_works_later("shit, it no longer works", false, 1)]
    #[case::working_later("fuck yeah it's working", false, 0)]
    #[case::holy_shit_fast_later("holy shit you're fast", false, 0)]
    #[case::holy_shit_fast_initial("holy shit you're fast", true, 0)]
    #[case::holy_fuck_initial("holy fucking shit, you did it", true, 0)]
    #[case::holy_shit_garbage_later("holy shit, this is garbage", false, 1)]
    #[case::holy_shit_garbage_initial("holy shit, this is garbage", true, 0)]
    #[case::fuck_yeah_later("fuck yeah", false, 0)]
    #[case::hell_yeah_later("hell yeah, damn it", false, 0)]
    #[case::broken_later("this is fucking broken", false, 1)]
    #[case::kind_profanity_later("holy shit, that's amazing, thanks!", false, 0)]
    #[case::negated_later("the build is not terrible", false, 0)]
    #[case::compiler_error_later("why does the compiler throw this error?", false, 0)]
    #[case::idiom_later("timezones will fuck you up", false, 0)]
    #[case::fucking_good_later("that's fucking good", false, 0)]
    #[case::good_shit_later("good shit", false, 0)]
    #[case::much_better_later("shit, that's so much better", false, 0)]
    #[case::own_terrible_prompt_later("I wrote a terrible prompt, let me rephrase it", false, 0)]
    #[case::own_terrible_explanation_later(
        "sorry, that was a terrible explanation on my part",
        false,
        0
    )]
    #[case::yeah_broken_later("yeah this is fucking broken", false, 1)]
    #[case::yes_broken_later("yes, this is fucking broken", false, 1)]
    #[case::oh_yeah_later("oh yeah, shit", false, 0)]
    #[case::hell_yes_later("hell yes", false, 0)]
    #[case::holy_comma_fuck_you_later("holy shit, fuck you", false, 1)]
    #[case::holy_crap_fuck_this_later("holy crap, fuck this", false, 1)]
    fn reactions_count_after_the_agents_turn(
        #[case] text: &str,
        #[case] initial: bool,
        #[case] berated: u32,
    ) {
        let mut prompts = prompts([text]);
        prompts[0].initial = initial;
        let tallies = tally(&prompts);
        assert_eq!(tallies.manners.berated, berated, "{text:?}");
        assert_eq!(tallies.manners.berated_quote.is_some(), berated > 0, "{text:?}");
    }

    /// A line that its own words aim as clear-cut outranks a reaction for the quote, whatever the
    /// meanness of each.
    #[rstest]
    #[case::same_meanness(&["THIS LOOKS TERRIBLE!!!", "your fix is garbage"], "your fix is garbage")]
    #[case::lower_meanness(&["THIS LOOKS TERRIBLE!!!", "Do NOT push to github"], "Do NOT push to github")]
    #[case::profanity_reaction(&["wtf is this!!!", "you're wrong"], "you're wrong")]
    #[case::two_reactions(&["terrible.", "wtf is this"], "wtf is this")]
    fn a_clear_line_outranks_a_reaction(#[case] texts: &[&str], #[case] expected: &str) {
        let tallies = tally(&later(texts.iter().copied()));
        assert_eq!(tallies.manners.berated_quote.unwrap().text, expected);
    }

    #[fixture]
    fn secret_line() -> String {
        "you're wrong, my key is AKIAIOSFODNN7EXAMPLE".to_owned()
    }

    /// The berated total counts a prompt if one of its lines qualifies as berating by the strict
    /// rules.
    #[rstest]
    #[case::pushback("you're wrong again", true)]
    #[case::curly_apostrophe("you’re   wrong again", true)]
    #[case::profanity("why is this fucking broken, you bot", true)]
    #[case::profanity_at_nobody("this is fucking broken", false)]
    #[case::shouting("WHY WOULD YOU DO THAT", false)]
    #[case::shouting_without_phrase("RENAME THE VARIABLES NOW", false)]
    #[case::shouting_cyrillic("ПОЧЕМУ ТЫ ЭТО СДЕЛАЛ", false)]
    #[case::uncased_script("你为什么要这样做这个事情啊啊啊", false)]
    #[case::constant("DATABASE_URL_NOT_SET", false)]
    #[case::constants_in_prose("the DATABASE_URL_NOT_SET and API_KEY_2 values are unset", false)]
    #[case::short_shouting("NO WAY", false)]
    #[case::polite("please fix the test", false)]
    #[case::kill("kill the process", false)]
    #[case::stop_the_server("please stop the server", false)]
    #[case::try_again("try again after the build, it is garbage collected", false)]
    #[case::broken_test("this test is broken and I said it should pass", false)]
    #[case::inside_word("the stopwatch works", false)]
    #[case::in_code("```\nthis is fucking broken\n```\nok", false)]
    #[case::accusation("you're useless", true)]
    #[case::idiot("you idiot", true)]
    #[case::idiot_proof("make the config parser idiot-proof", false)]
    #[case::stop_it_from("stop it from crashing", false)]
    #[case::just_stop("just stop the server", false)]
    #[case::last_time("for the last time it ran fine", false)]
    #[case::stop_doing_that("stop doing that", false)]
    #[case::homoglyphs("does the compiler have an issue with homoglyphs in identifiers", false)]
    #[case::looks_terrible("your fix looks terrible", true)]
    #[case::made_it_terrible("you made it terrible", true)]
    #[case::your_code_horrible("your code looks horrible", true)]
    #[case::your_fix_is_garbage("your fix is garbage", true)]
    #[case::this_looks_terrible("this looks terrible", false)]
    #[case::terrible_alone("terrible.", false)]
    #[case::garbage_in_output("well, it's printing a bunch of garbage to the terminal", false)]
    #[case::about_a_website("it looks horrible and i've never seen another site do it", false)]
    #[case::about_a_name("FOO_BAR_BAZ is a terrible name", false)]
    #[case::about_existing_code("remove the memberships you had, which is terrible", false)]
    #[case::question_about_this("can you check whether this looks terrible", false)]
    #[case::you_then_a_comma("you, terrible", false)]
    #[case::you_far_before("you did the thing and the other thing and it is terrible", false)]
    #[case::stern_in_review("address the review comments. do NOT push to github", true)]
    #[case::build_not_terrible("the build is not terrible", false)]
    #[case::isnt_that_bad("it isn't that bad", false)]
    #[case::compiler_error("why does the compiler throw this error?", false)]
    #[case::garbage_collected("the garbage collected heap is terrible to debug", false)]
    #[case::harsh_without_pointer("the build is terrible", false)]
    #[case::harsh_at_you("your last answer was awful", true)]
    #[case::harsh_on_a_later_line("hello\nyour answer is complete garbage", true)]
    #[case::that_is_garbage("hello\nthat is complete garbage", false)]
    #[case::trash_folder("empty the trash folder", false)]
    #[case::you_idiot_again("you idiot", true)]
    #[case::youre_an_idiot("you're an idiot", true)]
    #[case::idiot_alone("idiot.", true)]
    #[case::not_an_idiot("not an idiot", false)]
    #[case::not_an_idiot_you("you're not an idiot", false)]
    #[case::i_am_an_idiot("i'm an idiot", false)]
    #[case::you_are_stupid_enough("you are being stupid", true)]
    #[case::stupid_question("is this a stupid question?", false)]
    #[case::stern("Do NOT modify the tests", true)]
    #[case::stern_upper("DO NOT modify the tests", true)]
    #[case::stern_dont("DON'T touch the tests", true)]
    #[case::stern_never_after_please("please NEVER push to main", true)]
    #[case::stern_stop("STOP adding comments", true)]
    #[case::stern_second_sentence("fix the build. Do NOT modify the tests", true)]
    #[case::lowercase_do_not("do not modify the tests", false)]
    #[case::lowercase_never("never push to main", false)]
    #[case::not_working("it's NOT working", false)]
    #[case::not_operator("the NOT operator is missing", false)]
    #[case::not_null("add a NOT NULL constraint", false)]
    #[case::stern_in_code("run `Do NOT panic` again", false)]
    #[case::stop_signal("the STOP signal is ignored", false)]
    #[case::quotable_insult("thanks for nothing", true)]
    #[case::profanity_without_you("goddamn it", false)]
    #[case::you_broke("you broke the build", true)]
    #[case::i_told_you("i told you to keep the tests", true)]
    #[case::are_you_serious("are you serious", true)]
    #[case::what_the_hell_aimed("what the hell are you doing", true)]
    fn berated_cases(#[case] text: &str, #[case] berated: bool) {
        let tallies = tally(&prompts([text]));
        assert_eq!(tallies.manners.berated, u32::from(berated), "{text:?}");
    }

    /// The kind total counts a prompt if one of its lines qualifies as kind by the strict rules.
    #[rstest]
    #[case::please("please fix the test", true)]
    #[case::thanks("Thanks!", true)]
    #[case::good_catch("good catch on that", true)]
    #[case::rustc_type("the ty crate resolves types", false)]
    #[case::rude("fix the test", false)]
    #[case::inside_word("the pleasure is mine", false)]
    #[case::no_thanks("no thanks", false)]
    #[case::quotable_praise("nailed it", true)]
    #[case::kind_word_only("perfect", false)]
    #[case::my_bad("my bad", false)]
    #[case::request_after("fix the import, please", true)]
    #[case::can_you_please("can you please rerun it", true)]
    #[case::said_please("the user said please", false)]
    #[case::please_in_code("run `please` again", false)]
    #[case::please_in_quotes("the button says \"please\"", false)]
    #[case::kind_on_a_later_line("hello\nplease fix it", true)]
    fn kind_cases(#[case] text: &str, #[case] kind: bool) {
        let tallies = tally(&prompts([text]));
        assert_eq!(tallies.manners.kind, u32::from(kind), "{text:?}");
    }

    #[rstest]
    fn both_counts_twice() {
        let tallies = tally(&prompts(["thanks!\nyou idiot"]));
        assert_eq!(tallies.manners.prompts, 1);
        assert_eq!(tallies.manners.berated, 1);
        assert_eq!(tallies.manners.kind, 1);
    }

    #[rstest]
    fn quote_skips_secrets(secret_line: String) {
        let tallies = tally(&prompts([secret_line.as_str()]));
        assert_eq!(tallies.manners.berated, 1);
        assert_eq!(tallies.manners.berated_quote, None);
    }

    /// A long line is quoted as an excerpt of at most `QUOTE_MAX` graphemes around the phrase that
    /// qualified the line, with `…` at each end that was cut.
    #[rstest]
    #[case::middle(
        format!("{}your fix looks terrible{}", "padding ".repeat(30), " and more".repeat(30)),
        "terrible",
        Cut::Both
    )]
    #[case::start(
        format!("your fix looks terrible{}", " padding".repeat(40)),
        "your fix looks terrible",
        Cut::End
    )]
    #[case::end(
        format!("{}your fix looks terrible", "padding ".repeat(40)),
        "your fix looks terrible",
        Cut::Start
    )]
    #[case::cjk(format!("{}your fix looks terrible{}", "日本語 ".repeat(40), " 日本語".repeat(40)), "terrible", Cut::Both)]
    #[case::emoji(
        format!("{}your fix looks terrible{}", "👨‍👩‍👧 ".repeat(40), " 🎉🎉".repeat(40)),
        "terrible",
        Cut::Both
    )]
    fn long_lines_are_quoted_as_excerpts(
        #[case] text: String,
        #[case] phrase: &str,
        #[case] cut: Cut,
    ) {
        let tallies = tally(&prompts([text.as_str()]));
        let quote = tallies.manners.berated_quote.unwrap().text;
        assert_eq!(tallies.manners.berated, 1);
        assert!(quote.graphemes(true).count() <= QUOTE_MAX, "{quote:?}");
        assert!(quote.contains(phrase), "{quote:?}");
        assert_eq!(quote.starts_with('…'), cut != Cut::End && cut != Cut::None, "{quote:?}");
        assert_eq!(quote.ends_with('…'), cut != Cut::Start && cut != Cut::None, "{quote:?}");
    }

    /// Which ends of a long line an excerpt cuts.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Cut {
        None,
        Start,
        End,
        Both,
    }

    #[rstest]
    fn long_kind_lines_are_quoted_as_excerpts() {
        let text = format!("{}thank you{}", "padding ".repeat(30), " and more".repeat(30));
        let tallies = tally(&prompts([text.as_str()]));
        let quote = tallies.manners.kind_quote.unwrap().text;
        assert!(quote.graphemes(true).count() <= QUOTE_MAX && quote.contains("thank you"));
    }

    /// A secret keeps a long line from being quoted at all.
    #[rstest]
    fn long_lines_with_secrets_are_not_quoted(secret_line: String) {
        let text = format!("{secret_line} {}", "padding ".repeat(30));
        let tallies = tally(&prompts([text.as_str()]));
        assert_eq!(tallies.manners.berated, 1);
        assert_eq!(tallies.manners.berated_quote, None);
    }

    #[rstest]
    fn quote_comes_from_one_line_of_a_prompt() {
        let tallies = tally(&prompts(["hello there\n  you're wrong  \nbye"]));
        assert_eq!(tallies.manners.berated_quote.unwrap().text, "you're wrong");
    }

    #[rstest]
    fn pastes_are_skipped() {
        let tallies = tally(&prompts([&format!("you're wrong {}", "x ".repeat(1_500))[..]]));
        assert_eq!(tallies.manners.prompts, 0);
        assert_eq!(tallies.manners.berated, 0);
    }

    /// Whether a line can be quoted.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Quotable {
        Yes,
        No,
    }

    /// A line is the berated quote only if it insults, swears at or pushes back on the agent.
    #[rstest]
    #[case::homoglyphs(
        "does the compiler have an issue with homoglyphs in identifiers",
        Quotable::No
    )]
    #[case::compiler_bug("is this a known compiler bug?", Quotable::No)]
    #[case::kill("kill the process and dump the core", Quotable::No)]
    #[case::clang_sucks("does clang suck at this?", Quotable::No)]
    #[case::file_name("README.md", Quotable::No)]
    #[case::shouting("USE THE NEW API", Quotable::No)]
    #[case::weak_pushback("no no no, revert that", Quotable::No)]
    #[case::polite_pushback("thanks, but you're wrong", Quotable::No)]
    #[case::forgot_the_flag("shit, I forgot the flag", Quotable::No)]
    #[case::pushed_to_main("oh shit, I pushed to main", Quotable::No)]
    #[case::it_works("holy shit it works", Quotable::No)]
    #[case::thanks_with_profanity("holy shit, that's amazing, thank you!", Quotable::No)]
    #[case::fucking_perfect("fucking perfect, thanks!", Quotable::No)]
    #[case::damn_it_works("damn it works now", Quotable::No)]
    #[case::monad("wtf is a monad?", Quotable::No)]
    #[case::npm("npm is shit", Quotable::No)]
    #[case::forgot_to_tell_you("shit, I forgot to tell you", Quotable::No)]
    #[case::ffs_alone("ffs", Quotable::No)]
    #[case::screw_you_over("DST will screw you over", Quotable::No)]
    #[case::fuck_you_up("timezones will fuck you up", Quotable::No)]
    #[case::quoted_insult(r#"add "you suck" to QUOTABLE_INSULTS"#, Quotable::No)]
    #[case::quoted_pushback(r#"the reviewer wrote "you're wrong about the cache""#, Quotable::No)]
    #[case::curly_quotes("add “you suck” to the list", Quotable::No)]
    #[case::inline_code("grep the logs for `wtf`", Quotable::No)]
    #[case::dont_think("i don't think you're wrong, but let's double-check", Quotable::No)]
    #[case::not_saying("i'm not saying you're wrong", Quotable::No)]
    #[case::read_what_i_wrote("read what i wrote in PLAN.md and implement it", Quotable::No)]
    #[case::file_path("rename wtf.rs to scratch.rs", Quotable::No)]
    #[case::make_it_shut_up("make clippy shut up about unused imports", Quotable::No)]
    #[case::not_terrible("the build is not terrible", Quotable::No)]
    #[case::error_question("why does the compiler throw this error?", Quotable::No)]
    #[case::looks_terrible("your fix looks terrible", Quotable::Yes)]
    #[case::terrible_alone("terrible.", Quotable::No)]
    #[case::awful_work("this is awful", Quotable::No)]
    #[case::your_work_awful("your work is awful", Quotable::Yes)]
    #[case::idiot_alone("idiot.", Quotable::Yes)]
    #[case::you_idiot("you idiot", Quotable::Yes)]
    #[case::not_an_idiot("not an idiot", Quotable::No)]
    #[case::stern_only("Do NOT modify the tests", Quotable::Yes)]
    #[case::not_working("it's NOT working", Quotable::No)]
    #[case::wtf("wtf are you doing", Quotable::Yes)]
    #[case::why_the_fuck("why the fuck did you delete my tests", Quotable::Yes)]
    #[case::useless("you're useless", Quotable::Yes)]
    #[case::kidding("are you kidding me?", Quotable::Yes)]
    #[case::profanity("your fix is fucking broken", Quotable::Yes)]
    #[case::thanks_for_nothing("thanks for nothing", Quotable::Yes)]
    #[case::fuck_you("fuck you", Quotable::Yes)]
    #[case::no_you_are_wrong("no, you're wrong", Quotable::Yes)]
    #[case::stfu("stfu", Quotable::Yes)]
    #[case::shut_up("shut up", Quotable::Yes)]
    #[case::ffs("ffs, why did you delete it", Quotable::Yes)]
    #[case::stupid("are you stupid?", Quotable::Yes)]
    #[case::dumb("you're dumb", Quotable::Yes)]
    #[case::wrong_with_you("what is wrong with you", Quotable::Yes)]
    fn berated_quote_cases(#[case] text: &str, #[case] quotable: Quotable) {
        let tallies = tally(&prompts([text]));
        let quote = tallies.manners.berated_quote.map(|quote| quote.text);
        assert_eq!(quote.as_deref(), (quotable == Quotable::Yes).then_some(text), "{text:?}");
        if quotable == Quotable::Yes {
            assert_eq!(tallies.manners.berated, 1, "{text:?}");
        }
    }

    /// A line is the kind quote only if it thanks or praises the agent.
    #[rstest]
    #[case::please("please run the tests", Quotable::Yes)]
    #[case::said_please("the user said please", Quotable::No)]
    #[case::please_in_code("`please`", Quotable::No)]
    #[case::perfect("perfect", Quotable::No)]
    #[case::awesome_work("this looks awesome, now fix the tests", Quotable::No)]
    #[case::no_thanks("no thanks", Quotable::No)]
    #[case::thanks_for_nothing("thanks for nothing", Quotable::No)]
    #[case::sarcastic("thanks, you idiot", Quotable::No)]
    #[case::quoted_toast(r#"make the toast say "Thanks for your order!""#, Quotable::No)]
    #[case::quoted_footer(r#"the test expects "thank you" in the footer"#, Quotable::No)]
    #[case::didnt_do_a_good_job("you didn't do a good job, please redo it", Quotable::Yes)]
    #[case::not_good_work("this is not good work", Quotable::No)]
    #[case::wasnt_a_good_job("that wasn't a good job", Quotable::No)]
    #[case::thanks_to_the_linker("it fails thanks to the new linker", Quotable::No)]
    #[case::thank_you_page("add a thank you page after checkout", Quotable::No)]
    #[case::tsx("open src/pages/thanks.tsx", Quotable::No)]
    #[case::controller("fix thanks_controller.rb", Quotable::No)]
    #[case::thanks_file("update the THANKS file", Quotable::No)]
    #[case::thanks("thanks!", Quotable::Yes)]
    #[case::thank_you("thank you so much, this is perfect!", Quotable::Yes)]
    #[case::great_job("great job", Quotable::Yes)]
    #[case::you_rock("you rock", Quotable::Yes)]
    #[case::cant_thank_you_enough("i can't thank you enough", Quotable::Yes)]
    #[case::doesnt_matter("it doesn't matter, thanks!", Quotable::Yes)]
    #[case::appreciate_it("appreciate it", Quotable::Yes)]
    #[case::tysm("tysm", Quotable::Yes)]
    #[case::awesome("you're awesome", Quotable::Yes)]
    #[case::amazing("you're amazing", Quotable::Yes)]
    #[case::cheers("cheers", Quotable::Yes)]
    #[case::thanks_to_you("it works now, thanks to you!", Quotable::Yes)]
    #[case::thanks_to_u("works now thanks to u", Quotable::Yes)]
    // Taking thanks and praise at face value is acceptable, so sarcastic thanks and praise stay
    // quotable.
    #[case::wiped_the_build("great job, you wiped the build", Quotable::Yes)]
    #[case::broke_the_build("great job, you broke the build", Quotable::No)]
    #[case::deleted_my_tests("well done, you deleted my tests", Quotable::Yes)]
    #[case::nothing_compiles("thanks a lot, now nothing compiles", Quotable::Yes)]
    fn kind_quote_cases(#[case] text: &str, #[case] quotable: Quotable) {
        let tallies = tally(&prompts([text]));
        let quote = tallies.manners.kind_quote.map(|quote| quote.text);
        assert_eq!(quote.as_deref(), (quotable == Quotable::Yes).then_some(text), "{text:?}");
        if quotable == Quotable::Yes {
            assert_eq!(tallies.manners.kind, 1, "{text:?}");
        }
    }

    /// An insult beats profanity, which beats pushback. Then shouting wins, then `!`, then
    /// the profanity filter's rating, and then the shorter line.
    #[rstest]
    #[case::insult_over_profanity(
        &["YOUR FIX IS FUCKING BROKEN!!!", "you're useless"],
        "you're useless"
    )]
    #[case::profanity_over_pushback(
        &["YOU'RE WRONG ABOUT THE CACHE!!!", "your fix is fucking broken"],
        "your fix is fucking broken"
    )]
    #[case::shouting(
        &["you're wrong about the cache!!", "YOU'RE WRONG ABOUT THE CACHE"],
        "YOU'RE WRONG ABOUT THE CACHE"
    )]
    #[case::bangs(&["you're wrong", "you're wrong!"], "you're wrong!")]
    #[case::filter(
        &["goddamn you", "your fix is bullshit, honestly"],
        "your fix is bullshit, honestly"
    )]
    #[case::shorter(&["you're wrong about the cache", "you're wrong"], "you're wrong")]
    #[case::insult_over_harsh(
        &["YOUR FIX LOOKS TERRIBLE!!!", "you're useless"],
        "you're useless"
    )]
    #[case::profanity_over_harsh(
        &["your fix looks terrible!!!", "your fix is fucking broken"],
        "your fix is fucking broken"
    )]
    #[case::harsh_over_pushback(&["you're wrong!!!", "your fix looks terrible"], "your fix looks terrible")]
    #[case::harsh_over_stern(&["Do NOT modify the tests!!!", "your fix looks terrible"], "your fix looks terrible")]
    #[case::stern_under_pushback(&["Do NOT modify the tests", "you're wrong"], "you're wrong")]
    fn berated_quote_ranking(#[case] texts: &[&str], #[case] expected: &str) {
        let tallies = tally(&prompts(texts.iter().copied()));
        assert_eq!(tallies.manners.berated_quote.unwrap().text, expected);
    }

    /// Thanks together with praise beats either alone. Then more kind phrases win, then `!`,
    /// and then the shorter line.
    #[rstest]
    #[case::both(&["thank you so much!!", "thanks, great job"], "thanks, great job")]
    #[case::kind_words(&["thanks", "Perfect, thank you!"], "Perfect, thank you!")]
    #[case::more_phrases(&["thank you!!", "please, thank you"], "please, thank you")]
    #[case::bangs(&["thanks, great job!", "thanks, great job!!"], "thanks, great job!!")]
    #[case::praise_ties_thanks(&["thanks for fixing the parser", "great job"], "great job")]
    #[case::shorter(&["thank you for fixing the parser", "thanks"], "thanks")]
    #[case::thanks_over_please(&["please fix the tests", "thanks!"], "thanks!")]
    #[case::please_over_nothing(&["fix the tests", "please fix the tests"], "please fix the tests")]
    fn kind_quote_ranking(#[case] texts: &[&str], #[case] expected: &str) {
        let tallies = tally(&prompts(texts.iter().copied()));
        assert_eq!(tallies.manners.kind_quote.unwrap().text, expected);
    }

    /// Of two lines that rank the same, the earlier one is the quote.
    #[rstest]
    fn quote_ties_go_to_the_earlier_line() {
        let tallies = tally(&prompts(["you lied", "thanks", "you lied", "thanks"]));
        let at = Timestamp::from_second(1_000).unwrap();
        assert_eq!(tallies.manners.berated_quote.map(|quote| quote.at), Some(at));
        let at = Timestamp::from_second(1_001).unwrap();
        assert_eq!(tallies.manners.kind_quote.map(|quote| quote.at), Some(at));
    }

    /// The totals count the prompts in which a line qualifies by the strict rules.
    #[rstest]
    fn totals_count_by_their_rules() {
        let tallies = tally(&prompts([
            "you're wrong again",
            "this is fucking broken",
            "WHY WOULD YOU DO THAT",
            "does the compiler have an issue with homoglyphs in identifiers",
            "can you check if my compiler is cocked up",
            "the build is crap",
            "is this a known compiler bug?",
            "kill the process and dump the core",
            "no no no, revert that",
            "again?!",
            "please run the tests",
            "thanks!",
            "Perfect, thank you!",
            "this looks awesome, now fix the tests",
            "no thanks",
            "great job",
            "please stop being an idiot",
            "fix the test",
            "```\nthis is fucking broken\n```\nok",
            "you’re   wrong again",
            "the ty crate resolves types",
            "make the config parser idiot-proof",
            "README.md",
            "USE THE NEW API",
            "does clang suck at this?",
            "kindly fix this, best regards",
            "thank you so much, this is perfect!",
            "you rock",
            "wtf are you doing",
            "you're useless",
            "are you kidding me?",
            "I appreciate the help",
        ]));
        assert_eq!(tallies.manners.prompts, 32);
        assert_eq!(tallies.manners.berated, 5);
        assert_eq!(tallies.manners.kind, 8);
    }

    /// The quotes of every demo profile are quotable on their own.
    #[rstest]
    fn demo_quotes_qualify() {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        let year = WrappedYear::resolve(Some(2026), &now).unwrap();
        for profile in DemoProfile::value_variants() {
            let Some(manners) = profile.facts(year.clone()).manners else {
                continue;
            };
            if let Some(quote) = manners.berated_quote {
                let tallies = tally(&prompts([quote.text.as_str()]));
                let quoted = tallies.manners.berated_quote.map(|quote| quote.text);
                assert_eq!(quoted, Some(quote.text), "{profile:?}");
            }
            if let Some(quote) = manners.kind_quote {
                let tallies = tally(&prompts([quote.text.as_str()]));
                let quoted = tallies.manners.kind_quote.map(|quote| quote.text);
                assert_eq!(quoted, Some(quote.text), "{profile:?}");
            }
        }
    }

    /// Filler that pads the phrases into prompts.
    const FILLER: &[&str] = &[
        "the",
        "build",
        "tests",
        "fix",
        "it",
        "you",
        "are",
        "not",
        "no",
        "again",
        "compiler",
        "homoglyphs",
        "README.md",
        "is",
        "this",
        "a",
        "bug",
        "i",
        "said",
        "don't",
        "never",
        "do",
        "NOT",
        "NEVER",
        "STOP",
        "DON'T",
        "please",
        "and",
    ];

    /// A word or phrase from the phrase lists or the filler, in either case, with a quote or a
    /// path before it or nothing, and with a mark after it or nothing.
    fn word() -> impl Strategy<Value = String> {
        let phrases = [
            QUOTABLE_PUSHBACK,
            QUOTABLE_INSULTS,
            HARSH_VERDICTS,
            HARSH_VERDICT_NOUNS,
            HOLY_EXCLAMATIONS,
            POSITIVE_REACTION_WORDS,
            REACTION_POINTERS,
            INSULT_WORDS,
            AIMED_INSULT_WORDS,
            INSULT_POINTERS,
            SELF_WORDS,
            VERDICT_LEADS,
            VERDICT_BREAKS,
            NOT_VERDICT_NEXT_WORDS,
            CAUSATIVES,
            PROFANITY,
            IDIOMS_WITH_YOU,
            POLITE_REQUESTS,
            NOT_REQUEST_PREVIOUS_WORDS,
            GRATITUDE,
            PRAISE,
            KIND_WORDS,
            THING_NOUNS,
            UNKIND_THANKS,
            FILLER,
        ]
        .concat();
        let opener = prop::sample::select(&["", "", "", "\"", "`", "“", "src/"][..]);
        let mark =
            prop::sample::select(&["", "", "!", "?", ",", ".", "\"", "`", "”", "_x", ".rs"][..]);
        (opener, prop::sample::select(phrases), mark, any::<bool>()).prop_map(
            |(opener, word, mark, loud)| {
                let word = if loud {
                    word.to_uppercase()
                } else {
                    word.to_owned()
                };
                format!("{opener}{word}{mark}")
            },
        )
    }

    /// A line of one to five words.
    fn line() -> impl Strategy<Value = String> {
        prop::collection::vec(word(), 1..6).prop_map(|words| words.join(" "))
    }

    proptest! {
        /// Every line that the strict rules accept comes from a prompt that the totals count.
        #[test]
        fn strict_quotes_come_from_counted_prompts(
            lines in prop::collection::vec(line(), 1..4),
            initial in any::<bool>(),
        ) {
            let text = lines.join("\n");
            let mut thread = prompts([text.as_str()]);
            thread[0].initial = initial;
            let turn = if initial { Turn::Initial } else { Turn::Later };
            let tallies = tally(&thread);
            prop_assert!(tallies.manners.berated_quote.is_none() || tallies.manners.berated == 1);
            prop_assert!(tallies.manners.kind_quote.is_none() || tallies.manners.kind == 1);
            let mut lower = String::new();
            for line in &lines {
                normalize_into(&mut lower, line);
                let words = LineWords::find(line, &lower);
                let graphemes = line.graphemes(true).count();
                if words.berated(line, graphemes, turn).is_ok() {
                    prop_assert_eq!(tallies.manners.berated, 1, "{:?} in {:?}", line, text);
                }
                if words.kind(line, graphemes).is_ok() {
                    prop_assert_eq!(tallies.manners.kind, 1, "{:?} in {:?}", line, text);
                }
            }
        }
    }

    proptest! {
        /// A prompt counts as kind exactly when one of its lines qualifies by the strict rules,
        /// and a counted prompt has a quote whenever a qualifying line is short enough and has no
        /// secret.
        #[test]
        fn kind_count_and_quote_agree(
            lines in prop::collection::vec(line(), 1..4),
            long in prop::option::of(line()),
        ) {
            let mut lines = lines;
            if let Some(long) = long {
                lines.push(format!("{long} {}", "x".repeat(QUOTE_MAX)));
            }
            let text = lines.join("\n");
            let tallies = tally(&prompts([text.as_str()]));
            let mut lower = String::new();
            let (mut qualifies, mut quotable) = (false, false);
            for line in &lines {
                normalize_into(&mut lower, line);
                let graphemes = line.graphemes(true).count();
                if LineWords::find(line, &lower).kind(line, graphemes).is_ok() {
                    qualifies = true;
                    quotable |= !contains_secret(line);
                }
            }
            prop_assert_eq!(tallies.manners.kind, u32::from(qualifies), "{:?}", text);
            if quotable {
                prop_assert!(tallies.manners.kind_quote.is_some(), "{:?}", text);
            }
            if let Some(quote) = &tallies.manners.kind_quote {
                prop_assert!(quote.text.graphemes(true).count() <= QUOTE_MAX, "{:?}", text);
            }
        }
    }

    proptest! {
        /// A prompt counts as berating exactly when one of its lines qualifies by the strict rules,
        /// and a counted prompt has a quote whenever a qualifying line is short enough and has no
        /// secret.
        #[test]
        fn berated_count_and_quote_agree(
            lines in prop::collection::vec(line(), 1..4),
            long in prop::option::of(line()),
            initial in any::<bool>(),
        ) {
            let mut lines = lines;
            if let Some(long) = long {
                lines.push(format!("{long} {}", "x".repeat(QUOTE_MAX)));
            }
            let text = lines.join("\n");
            let mut thread = prompts([text.as_str()]);
            thread[0].initial = initial;
            let turn = if initial { Turn::Initial } else { Turn::Later };
            let tallies = tally(&thread);
            let mut lower = String::new();
            let (mut qualifies, mut quotable) = (false, false);
            for line in &lines {
                normalize_into(&mut lower, line);
                let graphemes = line.graphemes(true).count();
                if LineWords::find(line, &lower).berated(line, graphemes, turn).is_ok() {
                    qualifies = true;
                    quotable |= !contains_secret(line);
                }
            }
            prop_assert_eq!(tallies.manners.berated, u32::from(qualifies), "{:?}", text);
            if quotable {
                prop_assert!(tallies.manners.berated_quote.is_some(), "{:?}", text);
            }
            if let Some(quote) = &tallies.manners.berated_quote {
                prop_assert!(quote.text.graphemes(true).count() <= QUOTE_MAX, "{:?}", text);
            }
        }
    }

    #[rstest]
    fn slang_skews_sum() {
        let tallies = tally(&prompts([
            "no cap that was bussin fr fr",
            "kindly fix this, best regards",
            "plain request",
        ]));
        assert_eq!(tallies.slang.prompts, 2);
        assert_eq!(tallies.slang.all_prompts, 3);
        assert!((tallies.slang.skew_years - (-55.0 + 27.0)).abs() < 1e-9);
    }

    #[rstest]
    fn slang_counts_the_prompts_of_each_phrase() {
        let tallies =
            tally(&prompts(["no cap that was bussin fr fr", "fr this works", "kindly fix this"]));
        let counts: Vec<_> = tallies
            .slang
            .phrases
            .iter()
            .map(|count| (count.phrase.phrase, count.prompts))
            .collect();
        assert_eq!(counts, [("no cap", 1), ("bussin", 1), ("fr", 2), ("kindly", 1)]);
    }

    #[rstest]
    #[case::fr("that fixed it fr")]
    #[case::fr_fr("it works fr fr")]
    #[case::ngl("ngl this is clean")]
    #[case::istg("istg if this test fails again")]
    #[case::iykyk("name it the usual way, iykyk")]
    #[case::glazing("stop glazing and review the diff")]
    #[case::cooked("we're cooked, prod is down")]
    #[case::delulu("you're delulu, that api doesn't exist")]
    #[case::chat_is_this_real("chat is this real")]
    #[case::aura_farming("you're aura farming with all these emojis")]
    #[case::six_seven("six seven")]
    #[case::lowkey("lowkey the old version was better")]
    #[case::no_cap("this is the fix, no cap")]
    #[case::bussin("the new layout is bussin")]
    fn gen_z_slang_sounds_young(#[case] text: &str) {
        let tallies = tally(&prompts([text]));
        assert_eq!(tallies.slang.prompts, 1, "{text:?}");
        assert!(tallies.slang.skew_years <= -12.0, "{text:?}: {}", tallies.slang.skew_years);
    }

    #[rstest]
    #[case::giving("it's giving me a 500")]
    #[case::printer("no printer found")]
    #[case::printer_fallback("if there is no printer, fall back to stdout")]
    #[case::rad("convert rad to deg")]
    #[case::groovy("write the build in groovy")]
    #[case::hotmail("send it to the hotmail account")]
    #[case::far_out("how far out of range is it")]
    #[case::ate("the parser ate that token")]
    fn slang_ignores_dev_prose(#[case] text: &str) {
        let tallies = tally(&prompts([text]));
        assert_eq!(tallies.slang.prompts, 0, "{text:?}");
    }

    #[rstest]
    fn slang_counts_prompts_whose_skews_cancel() {
        let tallies = tally(&prompts(["gosh, periodt"]));
        assert_eq!(tallies.slang.prompts, 1);
        assert!(tallies.slang.skew_years.abs() < 1e-9);
    }

    #[rstest]
    fn slang_overlap_counts_the_longer_phrase_once() {
        let tallies = tally(&prompts(["back in my day we typed it all"]));
        assert_eq!(tallies.slang.prompts, 1);
        assert!((tallies.slang.skew_years - 40.0).abs() < 1e-9);
    }

    /// No phrase of a list holds another phrase of the list.
    #[rstest]
    #[case::quotable_pushback(QUOTABLE_PUSHBACK)]
    #[case::quotable_insults(QUOTABLE_INSULTS)]
    #[case::insult_words(INSULT_WORDS)]
    #[case::aimed_insult_words(AIMED_INSULT_WORDS)]
    #[case::harsh_verdicts(HARSH_VERDICTS)]
    #[case::harsh_verdict_nouns(HARSH_VERDICT_NOUNS)]
    #[case::profanity(PROFANITY)]
    #[case::idioms_with_you(IDIOMS_WITH_YOU)]
    #[case::praise(PRAISE)]
    #[case::kind_words(KIND_WORDS)]
    #[case::unkind_thanks(UNKIND_THANKS)]
    fn phrases_do_not_overlap_each_other(#[case] phrases: &[&str]) {
        for outer in phrases {
            for inner in phrases.iter().filter(|inner| *inner != outer) {
                assert_eq!(count_phrase(outer, inner), 0, "{inner:?} inside {outer:?}");
            }
        }
    }

    /// Each kind phrase counts once toward the rank of a line, even inside a longer kind phrase.
    /// For example, "you're awesome" holds the kind word "awesome", and "i can't thank you enough"
    /// holds "thank you".
    #[rstest]
    fn each_kind_phrase_counts_once() {
        for phrase in [GRATITUDE, PRAISE, KIND_WORDS].concat() {
            assert_eq!(LineWords::find(phrase, phrase).kind.phrases, 1, "{phrase:?}");
        }
    }

    #[rstest]
    fn slang_phrases_do_not_overlap_each_other() {
        for outer in SLANG {
            for inner in SLANG.iter().filter(|inner| inner.phrase != outer.phrase) {
                assert_eq!(
                    count_phrase(outer.phrase, inner.phrase),
                    0,
                    "{:?} inside {:?}",
                    inner.phrase,
                    outer.phrase
                );
            }
        }
    }

    #[rstest]
    fn slang_has_enough_young_and_old_entries() {
        let young = SLANG.iter().filter(|slang| slang.skew_years < 0.0).count();
        let old = SLANG.iter().filter(|slang| slang.skew_years > 0.0).count();
        assert!(young >= 25, "{young} young entries");
        assert!(old >= 15, "{old} old entries");
    }

    #[rstest]
    fn phrases_are_normalized() {
        let lists = [
            POLITE_REQUESTS,
            NOT_REQUEST_PREVIOUS_WORDS,
            QUOTABLE_PUSHBACK,
            QUOTABLE_INSULTS,
            HARSH_VERDICTS,
            HARSH_VERDICT_NOUNS,
            INSULT_WORDS,
            AIMED_INSULT_WORDS,
            INSULT_POINTERS,
            SELF_WORDS,
            VERDICT_LEADS,
            NOT_VERDICT_NEXT_WORDS,
            CAUSATIVES,
            PROFANITY,
            SECOND_PERSON,
            FIRST_PERSON,
            IDIOMS_WITH_YOU,
            GRATITUDE,
            PRAISE,
            KIND_WORDS,
            THING_NOUNS,
            UNKIND_THANKS,
        ];
        let all =
            lists.into_iter().flatten().copied().chain(SLANG.iter().map(|slang| slang.phrase));
        for phrase in all {
            assert_eq!(phrase, phrase.to_lowercase());
            assert!(!phrase.contains('’'), "{phrase:?}");
        }
    }

    #[rstest]
    #[case::berated("you're useless, ACME-123 is broken", "you're useless, **** is broken")]
    #[case::kind("thanks for ACME-123, you're awesome!", "thanks for ****, you're awesome!")]
    fn user_redact_patterns_apply_to_the_manners_quotes(
        acme: Redactor,
        #[case] text: &str,
        #[case] shown: &str,
    ) {
        let tallies = tally_prompts(&prompts([text]), &acme);
        let quote = tallies.manners.berated_quote.or(tallies.manners.kind_quote);
        assert_eq!(quote.map(|quote| quote.text).as_deref(), Some(shown));
    }
}
