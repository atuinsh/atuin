//! Recognising credentials in text, so Atuin can avoid storing them.
//!
//! This file will probably trigger a lot of scanners. Sorry.
//!
//! Every pattern names, with a `secret` capture group, the span it wants taken out. For a bare
//! credential that group is the whole match; for one that appears as a value -- an assignment like
//! `AWS_SECRET_ACCESS_KEY=...`, a flag like `atuin login -p ...` -- it is only the value, so the
//! name or flag around it survives. Redacting the name and leaving the value beside it would be
//! worse than doing nothing, because it looks like it worked.
//!
//! The group is optional wherever the surrounding text is recognisable on its own. That is what
//! keeps the two entry points different:
//!
//! - [`contains_secret`] is true as soon as a pattern matches, whether or not a value was there to
//!   capture. `echo $AWS_SECRET_ACCESS_KEY` is recognised. Use it to discard a string entirely.
//! - [`redact`] only replaces captured groups, so that same string comes back untouched -- there
//!   is nothing in it to take out.
//!
//! Patterns come in two kinds. The credential formats (`SECRET_PATTERNS`, and the services' in
//! `vendors`, along with HashiCorp's tokens where its tools take them) are what both see. The
//! credentials recognised by where they sit (in `structural`: a URL's password, a private key's
//! armour, a value assigned to `DB_PASSWORD`) are only redacted, so they never keep a command out
//! of history; nor is a value of theirs that is plainly a stand-in (`${TOKEN}`, `<password>`). A
//! [`Redactor`] also takes the user's own patterns.
//!
//! Both are best-effort. [`redact`] in particular is applied to rendered terminal output, where a
//! credential can be broken up by SGR escape sequences, which will not match. (A soft wrap at the
//! right margin is re-joined by the terminal emulator before capture, so a wrap alone does not
//! defeat matching.)

use std::borrow::Cow;
use std::ops::{ControlFlow, Range};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use regex::{Regex, RegexSet};

use self::prefilter::LiteralPrefilter;
#[cfg(test)]
use self::tests::Test;

pub mod files;
mod prefilter;
mod structural;
mod vendors;

/// The string every credential [`redact`] locates is replaced with.
pub const REDACTED: &str = "****";

/// The capture group each pattern uses to name the span [`redact`] should replace.
const SECRET_GROUP: &str = "secret";

/// Substring check that guards a pattern before its regex is compiled.
///
/// Every match of the pattern must contain at least one of these literals (verified by tests), so
/// an input matching none of them can be skipped without compiling or running the regex.
#[derive(Clone, Copy)]
pub(super) enum Literals {
    /// Any of these exact substrings must appear in the input.
    Exact(&'static [&'static str]),
    /// Any of these lowercase ASCII substrings must appear in the input, matched
    /// ASCII-case-insensitively.
    AsciiCaseInsensitive(&'static [&'static str]),
    /// No cheap literal prefilter (used only by structural redaction patterns).
    None,
}

impl Literals {
    fn could_match(self, haystack: &str) -> bool {
        match self {
            Self::Exact(needles) => needles.iter().any(|needle| {
                memchr::memmem::find(haystack.as_bytes(), needle.as_bytes()).is_some()
            }),
            Self::AsciiCaseInsensitive(needles) => needles
                .iter()
                .any(|needle| contains_ascii_ignore_case(haystack.as_bytes(), needle.as_bytes())),
            Self::None => true,
        }
    }
}

fn contains_ascii_ignore_case(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let Some((&first, rest)) = needle_lower.split_first() else {
        return true;
    };
    let upper = first.to_ascii_uppercase();
    let mut pos = 0;
    while let Some(offset) = memchr::memchr2(first, upper, &haystack[pos..]) {
        let start = pos + offset;
        let end = start + needle_lower.len();
        if end > haystack.len() {
            return false;
        }
        if haystack[start + 1..end].eq_ignore_ascii_case(rest) {
            return true;
        }
        pos = start + 1;
    }
    false
}

struct Pattern {
    name: &'static str,
    /// Must name a [`SECRET_GROUP`] capture group; see the module docs.
    regex: &'static str,
    prefilter: Option<&'static str>,
    literals: Literals,
    /// See [`Test`].
    #[cfg(test)]
    tests: &'static [Test],
}

/// The value side of an assignment or flag: balanced quoted segments, unquoted runs and lone
/// quotes, repeated, so a shell concatenation like `'it'"'"'s'` or an unterminated `"oops` is one
/// value, while an unquoted run stops at structural punctuation so a compact JSON line is not
/// swallowed past the value. Balanced quotes are tried first, which is what makes `"v",` stop.
macro_rules! secret_value {
    () => {
        concat!(
            r#"(?<secret>(?:\x1b\[[0-9;]*m)*(?:"#,
            r#"\{(?:[^{}\n]|\{(?:[^{}\n]|\{[^{}\n]*\})*\})*\}"#,
            r#"|\[(?:[^\[\]\n]|\[(?:[^\[\]\n]|\[[^\[\]\n]*\])*\])*\]"#,
            r#"|[{\[][^\n]*"#,
            r#"|\|[^|\n]+\|"#,
            r#"|(?:"(?:[^"\\\n]|\\.)*"|'[^'\n]*'|["'])(?:"(?:[^"\\\n]|\\.)*"|'[^'\n]*'|["']|[^\s"',;)\]}]+)*"#,
            r#"|[^\s"',;)\]}=:][^\s"',;)\]}]*"#,
            "))"
        )
    };
}

/// A variable name followed, *optionally*, by a separator and its value. Optional so that a bare
/// mention still matches — and so still drops the command — while capturing nothing.
///
/// Between the name and the separator a closing quote or `]` may sit (JSON, TOML, Python
/// `os.environ[..]`). The separator is `=`, `:`, `:=`, `=>`, `==`, a type annotation ending in `=`,
/// a table column gap (a tab or two-plus spaces) or a `|`/`│` cell border. Nothing here crosses a
/// newline, so an empty assignment cannot reach into the next line.
///
/// A type annotation needs a blank before its `=`, so that a base64 value's `==` padding reads as
/// part of the value rather than as `type =`. The table-gap and `|` separators deliberately take the
/// next word even in prose or a pipeline (`NAME  is required`, `"$NAME" | pbcopy`): over-redaction
/// there is the price of catching `vault`/`doppler`-style tables.
macro_rules! type_token {
    () => {
        r#"&?(?:'\w+[ \t]+)?[\w.:]+(?:[<\[](?:[^<>\[\]\n=]|[<\[][^<>\[\]\n=]*[>\]])*[>\]])?"#
    };
}

macro_rules! type_annotation {
    () => {
        concat!(type_token!(), r"(?:[ \t]*\|[ \t]*", type_token!(), ")*")
    };
}

macro_rules! assigned {
    ($name:literal) => {
        concat!(
            $name,
            r#"(?:\w*["']?(?:\[\d+\])?\]?[ \t]*(?::[ \t]*"#,
            type_annotation!(),
            r#"[ \t]+=|[?+]=|[=:][=>]?|[ \t]*[|│][ \t]*|[ \t]{2,}|\t)[ \t]*"#,
            secret_value!(),
            ")?"
        )
    };
}

/// `atuin login`, followed optionally by one of `$flags` and its value later on the line (a flag
/// that opens the very next line still counts — capturing it is the safe direction). The search
/// window is bounded so that a line mentioning `atuin login` many times costs linear rather than
/// quadratic time; no real login line has 512 characters before its password.
macro_rules! login_flag {
    ($flags:literal) => {
        concat!(r"atuin\s+login(?:[^\n]{0,512}?\s+-(?:", $flags, r")[= \t]*", secret_value!(), ")?")
    };
}

/// Every credential shape Atuin recognises.
static SECRET_PATTERNS: &[Pattern] = &[
    Pattern {
        name: "AWS Access Key ID",
        regex: "(?<secret>A[KS]IA[0-9A-Z]{16})",
        prefilter: None,
        literals: Literals::Exact(&["AKIA", "ASIA"]),
        #[cfg(test)]
        tests: &[Test {
            input: "AKIAIOSFODNN7EXAMPLE",
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "AWS Secret Access Key env var",
        regex: assigned!("AWS_SECRET_ACCESS_KEY"),
        prefilter: Some("AWS_SECRET_ACCESS_KEY"),
        literals: Literals::Exact(&["AWS_SECRET_ACCESS_KEY"]),
        #[cfg(test)]
        tests: &[
            Test {
                input: "AWS_SECRET_ACCESS_KEY=KEYDATA",
                redacted: "AWS_SECRET_ACCESS_KEY=****",
            },
            // Named but not assigned: recognised, but there is no value to take out.
            Test {
                input: "echo $AWS_SECRET_ACCESS_KEY",
                redacted: "echo $AWS_SECRET_ACCESS_KEY",
            },
        ],
    },
    Pattern {
        name: "AWS Session Token env var",
        regex: assigned!("AWS_SESSION_TOKEN"),
        prefilter: Some("AWS_SESSION_TOKEN"),
        literals: Literals::Exact(&["AWS_SESSION_TOKEN"]),
        #[cfg(test)]
        tests: &[Test {
            input: "AWS_SESSION_TOKEN=KEYDATA",
            redacted: "AWS_SESSION_TOKEN=****",
        }],
    },
    Pattern {
        name: "Microsoft Azure secret access key env var",
        // Lazy, so that two assignments on one line stay two matches rather than one match
        // spanning both -- which would leave the first value exposed.
        regex: assigned!(r"AZURE_.*?_KEY"),
        prefilter: Some(r"AZURE_.*?_KEY"),
        literals: Literals::Exact(&["AZURE_"]),
        #[cfg(test)]
        tests: &[Test {
            input: "export AZURE_STORAGE_ACCOUNT_KEY=KEYDATA",
            redacted: "export AZURE_STORAGE_ACCOUNT_KEY=****",
        }],
    },
    Pattern {
        name: "Google cloud platform key env var",
        regex: assigned!("GOOGLE_SERVICE_ACCOUNT_KEY"),
        prefilter: Some("GOOGLE_SERVICE_ACCOUNT_KEY"),
        literals: Literals::Exact(&["GOOGLE_SERVICE_ACCOUNT_KEY"]),
        #[cfg(test)]
        tests: &[Test {
            input: "export GOOGLE_SERVICE_ACCOUNT_KEY=KEYDATA",
            redacted: "export GOOGLE_SERVICE_ACCOUNT_KEY=****",
        }],
    },
    // The password and the key are separate patterns because one match can only capture one group,
    // and `atuin login` takes both at once.
    Pattern {
        name: "Atuin login password",
        regex: login_flag!("p|-password"),
        prefilter: Some(r"atuin\s+login"),
        literals: Literals::Exact(&["atuin"]),
        #[cfg(test)]
        tests: &[
            Test {
                input: "atuin login -u mycoolusername -p mycoolpassword",
                redacted: "atuin login -u mycoolusername -p ****",
            },
            // Recognised, but nothing to take out.
            Test {
                input: "atuin login",
                redacted: "atuin login",
            },
        ],
    },
    Pattern {
        name: "Atuin login key",
        regex: login_flag!("k|-key"),
        prefilter: Some(r"atuin\s+login"),
        literals: Literals::Exact(&["atuin"]),
        #[cfg(test)]
        tests: &[Test {
            input: "atuin login -k \"lots of random words\"",
            redacted: "atuin login -k ****",
        }],
    },
    Pattern {
        name: "GitHub PAT (old)",
        regex: "(?<secret>ghp_[a-zA-Z0-9]{36})",
        prefilter: None,
        literals: Literals::Exact(&["ghp_"]),
        // legit, I expired it
        #[cfg(test)]
        tests: &[Test {
            input: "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",
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "GitHub PAT (new)",
        regex: "(?<secret>gh1_[A-Za-z0-9]{21}_[A-Za-z0-9]{59}\
                |github_pat_[0-9][A-Za-z0-9]{21}_[A-Za-z0-9]{59})",
        prefilter: None,
        literals: Literals::Exact(&["gh1_", "github_pat_"]),
        #[cfg(test)]
        tests: &[
            Test {
                input: "gh1_1234567890abcdefghijk_1234567890abcdefghijklmnopqrstuvwxyz1234567890abcdefghijklm",
                redacted: REDACTED,
            },
            // also legit, also expired
            Test {
                input: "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",
                redacted: REDACTED,
            },
        ],
    },
    Pattern {
        name: "GitHub OAuth Access Token",
        regex: "(?<secret>gho_[A-Za-z0-9]{36})",
        prefilter: None,
        literals: Literals::Exact(&["gho_"]),
        // not a real token
        #[cfg(test)]
        tests: &[Test {
            input: "gho_1234567890abcdefghijklmnopqrstuvwx00",
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "GitHub OAuth Access Token (user)",
        regex: "(?<secret>ghu_[A-Za-z0-9]{36})",
        prefilter: None,
        literals: Literals::Exact(&["ghu_"]),
        // not a real token
        #[cfg(test)]
        tests: &[Test {
            input: "ghu_1234567890abcdefghijklmnopqrstuvwx00",
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "GitHub App Installation Access Token",
        regex: "(?<secret>ghs_[A-Za-z0-9._-]{36,})",
        prefilter: None,
        literals: Literals::Exact(&["ghs_"]),
        #[cfg(test)]
        tests: &[
            // not a real token
            Test {
                input: "ghs_1234567890abcdefghijklmnopqrstuvwx000",
                redacted: REDACTED,
            },
            // new token format, fake data
            Test {
                input: "ghs_abc-def.ghi_jklMNOP0123456789qrstuv-wxyzABCD",
                redacted: REDACTED,
            },
        ],
    },
    Pattern {
        name: "GitHub Refresh Token",
        regex: "(?<secret>ghr_[A-Za-z0-9]{76})",
        prefilter: None,
        literals: Literals::Exact(&["ghr_"]),
        // not a real token
        #[cfg(test)]
        tests: &[Test {
            input: "ghr_1234567890abcdefghijklmnopqrstuvwx1234567890abcdefghijklmnopqrstuvwx12345678",
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "GitHub App Installation Access Token v1",
        regex: r"(?<secret>v1\.[0-9A-Fa-f]{40})",
        prefilter: None,
        literals: Literals::Exact(&["v1."]),
        // not a real token
        #[cfg(test)]
        tests: &[Test {
            input: "v1.1234567890abcdef1234567890abcdef12345678",
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "GitLab PAT",
        regex: "(?<secret>glpat-[a-zA-Z0-9_]{20})",
        prefilter: None,
        literals: Literals::Exact(&["glpat-"]),
        #[cfg(test)]
        tests: &[Test {
            input: "glpat-RkE_BG5p_bbjML21WSfy",
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "Slack OAuth v2 bot",
        regex: "(?<secret>xoxb-[0-9]{11}-[0-9]{11}-[0-9a-zA-Z]{24})",
        prefilter: None,
        literals: Literals::Exact(&["xoxb-"]),
        #[cfg(test)]
        tests: &[Test {
            input: "xoxb-17653672481-19874698323-pdFZKVeTuE8sk7oOcBrzbqgy",
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "Slack OAuth v2 user token",
        regex: "(?<secret>xoxp-[0-9]{11}-[0-9]{11}-[0-9a-zA-Z]{24})",
        prefilter: None,
        literals: Literals::Exact(&["xoxp-"]),
        #[cfg(test)]
        tests: &[Test {
            input: "xoxp-17653672481-19874698323-pdFZKVeTuE8sk7oOcBrzbqgy",
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "Slack webhook",
        regex: "(?<secret>T[a-zA-Z0-9_]{8}/B[a-zA-Z0-9_]{8}/[a-zA-Z0-9_]{24})",
        prefilter: None,
        literals: Literals::Exact(&["/B"]),
        #[cfg(test)]
        tests: &[
            Test {
                input: "https://hooks.slack.com/services/T00000000/B00000000/XXXXXXXXXXXXXXXXXXXXXXXX",
                redacted: "https://hooks.slack.com/services/****",
            },
            Test {
                input: "T00000000/B00000000/XXXXXXXXXXXXXXXXXXXXXXXX",
                redacted: REDACTED,
            },
        ],
    },
    Pattern {
        name: "Stripe test key",
        regex: "(?<secret>sk_test_[0-9a-zA-Z]{24,})",
        prefilter: None,
        literals: Literals::Exact(&["sk_test_"]),
        // Split so the literal is not a contiguous `sk_test_...` token in this file: at the
        // correct length for the pattern, GitHub push protection rejects it as a real key.
        #[cfg(test)]
        tests: &[Test {
            input: concat!("sk_", "test_1234567890abcdefghijklmn"),
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "Stripe live key",
        regex: "(?<secret>sk_live_[0-9a-zA-Z]{24,})",
        prefilter: None,
        literals: Literals::Exact(&["sk_live_"]),
        // See the note on the test key above.
        #[cfg(test)]
        tests: &[Test {
            input: concat!("sk_", "live_1234567890abcdefghijklmn"),
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "Netlify authentication token",
        regex: "(?<secret>nf[pcoub]_[0-9a-zA-Z]{36})",
        prefilter: None,
        literals: Literals::Exact(&["nfp_", "nfc_", "nfo_", "nfu_", "nfb_"]),
        #[cfg(test)]
        tests: &[Test {
            input: "nfp_nBh7BdJxUwyaBBwFzpyD29MMFT6pZ9wq5634",
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "npm token",
        regex: "(?<secret>npm_[A-Za-z0-9]{36})",
        prefilter: None,
        literals: Literals::Exact(&["npm_"]),
        #[cfg(test)]
        tests: &[Test {
            input: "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",
            redacted: REDACTED,
        }],
    },
    Pattern {
        name: "Pulumi personal access token",
        regex: "(?<secret>pul-[0-9a-f]{40})",
        prefilter: None,
        literals: Literals::Exact(&["pul-"]),
        #[cfg(test)]
        tests: &[Test {
            input: "pul-683c2770662c51d960d72ec27613be7653c5cb26",
            redacted: REDACTED,
        }],
    },
];

/// The patterns [`contains_secret`] recognises: the credential formats.
#[cfg(test)]
fn history_patterns() -> impl Iterator<Item = &'static Pattern> {
    SECRET_PATTERNS.iter().chain(vendors::VENDOR_PATTERNS)
}

/// The patterns [`redact`] takes out: the credential formats, then the structural ones, then
/// those of a value assigned to a credential's name.
#[cfg(test)]
fn redaction_patterns() -> impl Iterator<Item = &'static Pattern> {
    history_patterns().chain(structural::STRUCTURAL_PATTERNS).chain(structural::NAMED_PATTERNS)
}

/// Per-pattern lazily compiled regexes for [`contains_secret`]'s `SECRET_PATTERNS` pass.
///
/// Each slot holds `pattern.prefilter.unwrap_or(pattern.regex)`, compiled only after
/// `pattern.literals` matches an input.
static SECRET_MATCH_REGEXES: [OnceLock<Regex>; SECRET_PATTERNS.len()] =
    [const { OnceLock::new() }; SECRET_PATTERNS.len()];

/// Which values a pattern's matches are kept for, though it finds them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Spare {
    /// None: a credential format is a credential wherever it is.
    Nothing,
    /// Stand-ins and references (see [`structural::is_placeholder`]).
    Placeholders,
    /// Those, and words (see [`structural::is_word`]): a name's value can be a type.
    Words,
}

enum TableRegexes {
    Eager(Vec<Regex>),
    Lazy {
        patterns: &'static [Pattern],
        slots: &'static [OnceLock<Regex>],
    },
}

impl TableRegexes {
    fn len(&self) -> usize {
        match self {
            Self::Eager(regexes) => regexes.len(),
            Self::Lazy { slots, .. } => slots.len(),
        }
    }

    fn get_or_compile(&self, i: usize) -> &Regex {
        match self {
            Self::Eager(regexes) => &regexes[i],
            Self::Lazy { patterns, slots } => slots[i].get_or_init(|| compile(&patterns[i])),
        }
    }

    fn pattern(&self, i: usize) -> Option<&'static Pattern> {
        match self {
            Self::Eager(_) => None,
            Self::Lazy { patterns, .. } => Some(&patterns[i]),
        }
    }

    #[cfg(test)]
    fn shares_slots(&self, target: &'static [OnceLock<Regex>]) -> bool {
        match self {
            Self::Eager(_) => false,
            Self::Lazy { slots, .. } => std::ptr::eq(slots.as_ptr(), target.as_ptr()),
        }
    }
}

/// Strategy a [`Table`] uses to select which patterns to run on an input.
enum TableFilter {
    /// Finds candidate patterns in one pass with a `RegexSet`. Best for small tables where a
    /// combined DFA stays within the regex engine's cache.
    RegexSet(RegexSet),
    /// Multi-literal SIMD prefilter for lazy tables with many literal-guarded patterns.
    Literals(LiteralPrefilter),
    /// Runs every pattern directly without a prefilter.
    All,
}

/// Patterns compiled to find what [`redact`] takes out.
struct Table {
    filter: TableFilter,
    regexes: TableRegexes,
    spare: Vec<Spare>,
}

impl Table {
    fn new<'p>(patterns: impl IntoIterator<Item = (&'p Pattern, Spare)>, set: bool) -> Self {
        let (patterns, spare): (Vec<_>, Vec<_>) = patterns.into_iter().unzip();
        let filter = if set {
            TableFilter::RegexSet(
                RegexSet::new(
                    patterns.iter().map(|pattern| pattern.prefilter.unwrap_or(pattern.regex)),
                )
                .expect("failed to build the redaction regex set"),
            )
        } else {
            TableFilter::All
        };
        Self {
            filter,
            regexes: TableRegexes::Eager(patterns.iter().map(|pattern| compile(pattern)).collect()),
            spare,
        }
    }

    /// The vendor formats.
    fn vendors() -> Self {
        Self {
            filter: TableFilter::Literals(LiteralPrefilter::new(vendors::VENDOR_PATTERNS)),
            regexes: TableRegexes::Lazy {
                patterns: vendors::VENDOR_PATTERNS,
                slots: &VENDOR_REGEXES,
            },
            spare: vec![Spare::Nothing; VENDOR_REGEXES.len()],
        }
    }

    /// Where in `s` this table's `i`th pattern finds something to take out.
    fn spans<'s>(&'s self, i: usize, s: &'s str) -> impl Iterator<Item = Range<usize>> + 's {
        self.regexes.get_or_compile(i).captures_iter(s).filter_map(move |caps| {
            let secret = caps.name(SECRET_GROUP)?;
            let spared = match self.spare[i] {
                Spare::Nothing => false,
                Spare::Placeholders => structural::is_placeholder(secret.as_str()),
                Spare::Words => structural::is_word(secret.as_str()),
            };
            (!spared).then(|| secret.range())
        })
    }
}

fn compile_str(regex: &str, name: &str) -> Regex {
    Regex::new(regex).unwrap_or_else(|e| panic!("failed to compile regex for {name}: {e}"))
}

fn compile(pattern: &Pattern) -> Regex {
    compile_str(pattern.regex, pattern.name)
}

/// The vendor formats, each compiled lazily on its own once its literal prefilter matches, shared
/// between [`contains_secret`] and [`redact`].
static VENDOR_REGEXES: [OnceLock<Regex>; vendors::VENDOR_PATTERNS.len()] =
    [const { OnceLock::new() }; vendors::VENDOR_PATTERNS.len()];

/// The tables [`redact`] scans with: the original credential formats, in a set; the vendor formats
/// and the structural patterns, each on its own.
static REDACTION: LazyLock<[Table; 3]> = LazyLock::new(|| {
    [
        Table::new(SECRET_PATTERNS.iter().map(|pattern| (pattern, Spare::Nothing)), true),
        Table::vendors(),
        Table::new(
            structural::STRUCTURAL_PATTERNS
                .iter()
                .map(|pattern| (pattern, Spare::Placeholders))
                .chain(structural::NAMED_PATTERNS.iter().map(|pattern| (pattern, Spare::Words))),
            false,
        ),
    ]
});

static SGR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*m").expect("sgr regex"));

/// `$command` run as a command (not merely mentioned, in an `echo` or a commit message): at the
/// start of a line or after a separator, behind any `sudo`, `env`, `VAR=value` and the like, and
/// by any path.
macro_rules! ran {
    ($command:expr) => {
        concat!(
            r"(?:^|[;&|(`{!\n])[ \t]*(?:(?:sudo|command|exec|time|env|nohup|then|do|else)\s+|\w+=\S*\s+)*(?:\S*/)?",
            $command
        )
    };
}

/// The rest of a command's line, up to the next separator: where a subcommand follows the
/// program's global flags (`aws --profile x configure get ...`).
macro_rules! then {
    () => {
        r"\b[^\n;&|]*?\b"
    };
}

macro_rules! executed {
    ($subcommand:literal) => {
        ran!(concat!(r"atuin\s+", $subcommand))
    };
}

/// Commands whose output may hold a credential: Atuin's own, and other tools' that print a token,
/// a password or a key, or the whole environment.
///
/// Their word boundaries are ASCII ones: a Unicode `\b` stops the fast engines at the first
/// non-ASCII byte, and agents' tool calls (whole files, at times) are full of them. Commands are
/// ASCII anyway.
static OUTPUT_UNSAFE: LazyLock<RegexSet> = LazyLock::new(|| {
    let patterns = [
        executed!(r"key\b"),
        executed!(r"(?:account\s+)?login\b"),
        executed!(r"(?:account\s+)?register\b"),
        executed!(r"account\s+change-password\b"),
        ran!(r"gh\s+auth\s+token\b"),
        ran!(r"gh\s+auth\s+status\b[^\n;&|]*?\s(?:--show-token|-t)\b"),
        ran!(r"glab\s+auth\s+status\b[^\n;&|]*--show-token\b"),
        ran!(r"gcloud\s+auth\s+(?:application-default\s+)?print-(?:access|identity)-token\b"),
        ran!(concat!(r"aws", then!(), r"configure\s+(?:get|export-credentials)\b")),
        ran!(concat!(
            r"aws",
            then!(),
            r"sts\s+(?:get-session-token|assume-role\S*|get-federation-token)\b"
        )),
        ran!(concat!(r"aws", then!(), r"(?:ecr|ecr-public)\s+get-login-password\b")),
        ran!(concat!(r"aws", then!(), r"codeartifact\s+get-authorization-token\b")),
        ran!(r"az\s+account\s+get-access-token\b"),
        ran!(r"az\s+ad\s+sp\s+(?:create-for-rbac|credential\s+reset)\b"),
        ran!(concat!(r"kubectl", then!(), r"(?:get|describe)\s+secrets?\b")),
        ran!(concat!(r"kubectl", then!(), r"config\s+view\b[^\n;&|]*--raw\b")),
        ran!(concat!(r"kubectl", then!(), r"create\s+token\b")),
        ran!(r"vault\s+(?:read|login|print\s+token|token\s+create|kv\s+get)\b"),
        ran!(r"op\s+(?:read|inject|item\s+get|signin\b[^\n;&|]*--raw)\b"),
        ran!(r"pass\s+show\b"),
        ran!(r"gopass\s+(?:show|cat)\b"),
        ran!(r"security\s+find-(?:generic|internet)-password\b[^\n;&|]*\s-[a-zA-Z]*[wg]"),
        ran!(r"secret-tool\s+lookup\b"),
        ran!(r"heroku\s+auth:token\b"),
        ran!(r"doppler\s+secrets\b"),
        ran!(r"npm\s+token\s+create\b"),
        ran!(r"git\s+credential\s+fill\b"),
        ran!(r"terraform\s+output\b[^\n;&|]*\s-(?:json|raw)\b"),
        ran!(r"printenv\b"),
        // The environment, the shell's variables: alone, not running a command.
        ran!(r"(?:env|set|export\s+-p|declare\s+-[a-zA-Z]*[px])[ \t]*(?:\z|[;&|)\n])"),
    ];
    RegexSet::new(patterns.map(|p| p.replace(r"\b", r"(?-u:\b)")))
        .expect("failed to build output-unsafe set")
});

/// Whether `command` runs one of the commands whose output may hold a credential (`atuin key`,
/// `gh auth token`, `printenv`, ...), there or in a script it hands a shell.
#[must_use]
pub fn output_unsafe(command: &str) -> bool {
    let command = SGR.replace_all(command, "");
    OUTPUT_UNSAFE.is_match(&command) || shell_scripts(&command).iter().any(|s| output_unsafe(s))
}

/// The scripts `command` hands a shell to run (`bash -lc '<script>'`, `fish --command
/// '<script>'`), which run though they are quoted.
fn shell_scripts(command: &str) -> Vec<String> {
    let Some(words) = shlex::split(command) else {
        return Vec::new();
    };
    let mut scripts = Vec::new();
    let mut shell = false;
    for (n, word) in words.iter().enumerate() {
        let name = word.rsplit('/').next().unwrap_or(word);
        if matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish") {
            shell = true;
        } else if let Some(script) = shell.then(|| word.strip_prefix("--command=")).flatten() {
            scripts.push(script.to_owned());
            shell = false;
        } else if shell
            && (word == "--command"
                || (word.starts_with('-') && !word.starts_with("--") && word.ends_with('c')))
        {
            scripts.extend(words.get(n + 1).cloned());
            shell = false;
        }
    }
    scripts
}

/// Minimum input length that justifies building [`HISTORY_PREFILTER`] on the first call.
const PREFILTER_MIN_BYTES: usize = 16 * 1024;

/// Short calls handled with the zero-setup scan before [`HISTORY_PREFILTER`] is initialized.
///
/// A short-lived CLI invocation checks a single command and exits, so deferring table setup avoids
/// allocation and build work on that path.
const PREFILTER_WARMUP_CALLS: usize = 4;

static HISTORY_PREFILTER: OnceLock<LiteralPrefilter> = OnceLock::new();
static PREFILTER_COLD_CALLS: AtomicUsize = AtomicUsize::new(0);

fn history_prefilter(haystack_len: usize) -> Option<&'static LiteralPrefilter> {
    if let Some(prefilter) = HISTORY_PREFILTER.get() {
        return Some(prefilter);
    }
    if haystack_len < PREFILTER_MIN_BYTES
        && PREFILTER_COLD_CALLS.fetch_add(1, Ordering::Relaxed) < PREFILTER_WARMUP_CALLS
    {
        return None;
    }
    Some(HISTORY_PREFILTER.get_or_init(|| {
        LiteralPrefilter::new(SECRET_PATTERNS.iter().chain(vendors::VENDOR_PATTERNS))
    }))
}

fn history_pattern_matches(index: usize, verify_literal: bool, s: &str) -> bool {
    if index < SECRET_PATTERNS.len() {
        let pattern = &SECRET_PATTERNS[index];
        (!verify_literal || pattern.literals.could_match(s))
            && SECRET_MATCH_REGEXES[index]
                .get_or_init(|| {
                    compile_str(pattern.prefilter.unwrap_or(pattern.regex), pattern.name)
                })
                .is_match(s)
    } else {
        let vendor_idx = index - SECRET_PATTERNS.len();
        let pattern = &vendors::VENDOR_PATTERNS[vendor_idx];
        (!verify_literal || pattern.literals.could_match(s))
            && VENDOR_REGEXES[vendor_idx].get_or_init(|| compile(pattern)).is_match(s)
    }
}

fn contains_secret_linear(s: &str) -> bool {
    SECRET_PATTERNS.iter().zip(&SECRET_MATCH_REGEXES).any(|(pattern, slot)| {
        pattern.literals.could_match(s)
            && slot
                .get_or_init(|| {
                    compile_str(pattern.prefilter.unwrap_or(pattern.regex), pattern.name)
                })
                .is_match(s)
    }) || vendors::VENDOR_PATTERNS.iter().zip(&VENDOR_REGEXES).any(|(pattern, slot)| {
        pattern.literals.could_match(s) && slot.get_or_init(|| compile(pattern)).is_match(s)
    })
}

fn contains_secret_with_prefilter(prefilter: &LiteralPrefilter, s: &str) -> bool {
    prefilter
        .find_candidates(s, |index, verify_literal| {
            if history_pattern_matches(index, verify_literal, s) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_break()
}

/// Whether `s` contains anything that looks like it involves a credential.
#[must_use]
pub fn contains_secret(s: &str) -> bool {
    if let Some(prefilter) = history_prefilter(s.len()) {
        contains_secret_with_prefilter(prefilter, s)
    } else {
        contains_secret_linear(s)
    }
}

fn is_multiline_opener(value: &str) -> bool {
    matches!(value, "|" | "|-" | "|+" | ">" | ">-" | ">+" | "\\" | "{" | "[")
        || value.starts_with("<<")
        || value.starts_with("!!")
        || (value.len() > 1
            && value.starts_with('&')
            && value[1..].chars().all(|c| c.is_alphanumeric() || c == '_'))
}

/// Redaction ran past its deadline (see [`Redactor::redact_within`]).
struct TooSlow;

/// How many patterns [`redact_once`] runs per read of the clock. Reading the clock costs more
/// than running most patterns on a short line.
const DEADLINE_STRIDE: usize = 16;

/// The deadline of one [`redact_once`] pass, which reads the clock before every
/// [`DEADLINE_STRIDE`]th pattern, starting with the first.
struct Deadline {
    at: Option<Instant>,
    patterns_run: usize,
}

impl Deadline {
    const fn new(at: Option<Instant>) -> Self {
        Self {
            at,
            patterns_run: 0,
        }
    }

    /// Counts a pattern that is about to run, and returns [`TooSlow`] if the clock is due to be
    /// read and the deadline has passed.
    fn check(&mut self) -> Result<(), TooSlow> {
        let due = self.patterns_run.is_multiple_of(DEADLINE_STRIDE);
        self.patterns_run += 1;
        if due && self.at.is_some_and(|at| Instant::now() >= at) {
            Err(TooSlow)
        } else {
            Ok(())
        }
    }
}

/// A single pass over `s`, replacing every credential that `redactor`'s patterns can locate with
/// [`REDACTED`]; returns [`TooSlow`] once `deadline` passes.
fn redact_once<'a>(
    s: &'a str,
    redactor: &Redactor,
    deadline: Option<Instant>,
) -> Result<Cow<'a, str>, TooSlow> {
    let mut deadline = Deadline::new(deadline);
    let mut spans: Vec<Range<usize>> = Vec::new();
    let tables: &[Table] = if matches!(redactor.builtin, BuiltinSecrets::On) {
        &*REDACTION
    } else {
        &[]
    };
    for table in tables {
        match &table.filter {
            TableFilter::RegexSet(set) => {
                for i in set.matches(s) {
                    deadline.check()?;
                    // A YAML or shell block opener (`|`, `<<EOF`) is where a value starts, not the
                    // value.
                    spans.extend(
                        table.spans(i, s).filter(|span| !is_multiline_opener(&s[span.clone()])),
                    );
                }
            }
            TableFilter::Literals(prefilter) => {
                deadline.check()?;
                if let ControlFlow::Break(err) =
                    prefilter.find_candidates(s, |i, verify_literal| {
                        if verify_literal
                            && table
                                .regexes
                                .pattern(i)
                                .is_some_and(|pattern| !pattern.literals.could_match(s))
                        {
                            return ControlFlow::Continue(());
                        }
                        if let Err(err) = deadline.check() {
                            return ControlFlow::Break(err);
                        }
                        spans.extend(
                            table.spans(i, s).filter(|span| !is_multiline_opener(&s[span.clone()])),
                        );
                        ControlFlow::Continue(())
                    })
                {
                    return Err(err);
                }
            }
            TableFilter::All => {
                for i in 0..table.regexes.len() {
                    deadline.check()?;
                    spans.extend(
                        table.spans(i, s).filter(|span| !is_multiline_opener(&s[span.clone()])),
                    );
                }
            }
        }
    }
    // The user's own: the `secret` group where one names it, else the whole match.
    for regex in &redactor.extra {
        deadline.check()?;
        spans.extend(
            regex.captures_iter(s).filter_map(|caps| {
                caps.name(SECRET_GROUP).or_else(|| caps.get(0)).map(|m| m.range())
            }),
        );
    }
    // Text that is already the marker is not a change. This is what makes `redact` idempotent
    // and keeps "Borrowed iff nothing changed" exact.
    spans.retain(|span| !span.is_empty() && &s[span.clone()] != REDACTED);

    if spans.is_empty() {
        return Ok(Cow::Borrowed(s));
    }
    spans.sort_unstable_by_key(|span| span.start);

    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    for span in spans {
        if span.start >= cursor {
            out.push_str(&s[cursor..span.start]);
            out.push_str(REDACTED);
            cursor = span.end;
        } else if span.end > cursor {
            // Overlaps the redaction just written and runs past it. Swallow the tail into that
            // same redaction rather than emitting it raw or marking it twice.
            cursor = span.end;
        }
    }
    out.push_str(&s[cursor..]);

    Ok(Cow::Owned(out))
}

/// Replace every credential [`redact`] can locate in `s` with [`REDACTED`].
///
/// Returns [`Cow::Borrowed`] if and only if nothing was replaced, so
/// `matches!(redact(s), Cow::Owned(_))` is an exact test for "something was taken out". Note that
/// this is a stronger condition than [`contains_secret`]: everything replaced was recognised, but
/// a pattern can also match text that doesn't hold a value to remove, and the structural patterns
/// replace what [`contains_secret`] doesn't recognise.
///
/// Best-effort; in particular it cannot see through SGR escape sequences.
#[must_use]
pub fn redact(s: &str) -> Cow<'_, str> {
    Redactor::default().redact(s)
}

/// Whether a [`Redactor`] also removes the secrets that Atuin recognizes by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BuiltinSecrets {
    On,
    Off,
}

/// [`redact`], taking out what the user's own patterns (`[security] redact_patterns`) match too:
/// a pattern's `secret` group where it names one, else all it matches.
#[derive(Clone, Debug)]
pub struct Redactor {
    extra: Vec<Regex>,
    builtin: BuiltinSecrets,
}

impl Default for Redactor {
    fn default() -> Self {
        Self::new(Vec::new(), BuiltinSecrets::On)
    }
}

impl Redactor {
    #[must_use]
    pub const fn new(extra: Vec<Regex>, builtin: BuiltinSecrets) -> Self {
        Self { extra, builtin }
    }

    /// Whether this redacts anything at all.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(self.builtin, BuiltinSecrets::On) || !self.extra.is_empty()
    }

    /// See [`redact`].
    #[must_use]
    pub fn redact<'a>(&self, s: &'a str) -> Cow<'a, str> {
        match self.redact_by(s, None) {
            Ok(redacted) => redacted,
            Err(TooSlow) => unreachable!("no deadline"),
        }
    }

    /// [`Self::redact`] for an owned string, which keeps the string's allocation when nothing in
    /// it needs redacting.
    #[must_use]
    pub fn redact_owned(&self, s: String) -> String {
        match self.redact(&s) {
            Cow::Borrowed(_) => s,
            Cow::Owned(redacted) => redacted,
        }
    }

    /// [`Self::redact`], or `None` if there is anything to look for and `s` is longer than `limit`
    /// bytes.
    ///
    /// The same text always gives the same answer, on a slow machine as on a fast one.
    #[must_use]
    pub fn redact_up_to<'a>(&self, s: &'a str, limit: usize) -> Option<Cow<'a, str>> {
        (s.len() <= limit || !self.is_active()).then(|| self.redact(s))
    }

    /// [`Self::redact`], or `None` once it has taken `budget`: text that can't be redacted
    /// quickly (a hostile line, a pathological pattern of the user's) is better not kept than
    /// kept slowly. Checked between patterns, so it can overrun by the scans of up to 16
    /// patterns.
    #[must_use]
    pub fn redact_within<'a>(&self, s: &'a str, budget: Duration) -> Option<Cow<'a, str>> {
        self.redact_by(s, Some(Instant::now() + budget)).ok()
    }

    fn redact_by<'a>(
        &self,
        s: &'a str,
        deadline: Option<Instant>,
    ) -> Result<Cow<'a, str>, TooSlow> {
        if !self.is_active() {
            return Ok(Cow::Borrowed(s));
        }
        let mut out = match redact_once(s, self, deadline)? {
            Cow::Borrowed(_) => return Ok(Cow::Borrowed(s)),
            Cow::Owned(out) => out,
        };

        // Two patterns can carve one stretch into spans whose leftovers a second pass captures
        // differently (see `redaction_reaches_a_fixed_point_in_one_call`), so iterate until a
        // pass changes nothing. Each pass replaces at least one span that is not already the
        // marker, so this converges in a couple of iterations; the bound is a backstop, not a
        // budget — a test panics on it, a running sink only warns.
        for _ in 0..8 {
            let next = match redact_once(&out, self, deadline)? {
                Cow::Borrowed(_) => None,
                Cow::Owned(next) => Some(next),
            };
            let Some(next) = next else {
                return Ok(Cow::Owned(out));
            };
            out = next;
        }
        #[allow(clippy::manual_assert)]
        if cfg!(test) {
            panic!("redact did not reach a fixed point in 8 passes on {s:?}");
        }
        tracing::warn!("redact did not reach a fixed point in 8 passes; storing the last pass");
        Ok(Cow::Owned(out))
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::LazyLock;
    use std::time::{Duration, Instant};

    use proptest::prelude::*;
    use regex::RegexSet;
    use rstest::rstest;

    use super::{
        BuiltinSecrets, DEADLINE_STRIDE, Deadline, LiteralPrefilter, REDACTED, REDACTION, Redactor,
        SECRET_GROUP, SECRET_PATTERNS, TooSlow, VENDOR_REGEXES, contains_secret,
        contains_secret_linear, contains_secret_with_prefilter, history_patterns, output_unsafe,
        redact, redaction_patterns, vendors,
    };

    pub(super) struct Test {
        pub(super) input: &'static str,
        pub(super) redacted: &'static str,
    }

    /// The table cases whose *whole* input is the credential, so planting one inside a larger
    /// string must yield exactly one [`REDACTED`]. Derived from the table rather than repeated, so
    /// a new pattern joins the property tests for free.
    fn plantable() -> Vec<&'static str> {
        redaction_patterns()
            .flat_map(|pattern| pattern.tests)
            .filter(|test| test.redacted == REDACTED)
            .map(|test| test.input)
            .collect()
    }

    /// A generator that never produces a credential makes every property test vacuous: each one
    /// collapses to "clean input comes back Borrowed". This pins that the generator below does
    /// reach the Owned path, so the properties driven by it mean what they say.
    #[rstest]
    fn the_credential_dense_generator_reaches_the_owned_path() {
        use proptest::strategy::ValueTree;
        use proptest::test_runner::TestRunner;

        let mut runner = TestRunner::deterministic();
        let strategy = credential_dense();
        let owned = (0..500)
            .filter(|_| {
                let sample = strategy.new_tree(&mut runner).expect("strategy").current();
                matches!(redact(&sample), Cow::Owned(_))
            })
            .count();

        assert!(
            owned >= 100,
            "only {owned}/500 generated strings changed under redact; the generator is not \
             exercising the Owned path"
        );
    }

    /// Names, flags and separator glue the patterns care about, so that generated text actually
    /// forms assignments and login lines rather than drifting past every pattern.
    const NAMES_AND_FLAGS: &[&str] = &[
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "AZURE_STORAGE_ACCOUNT_KEY",
        "GOOGLE_SERVICE_ACCOUNT_KEY",
        "atuin login",
        "-p",
        "-k",
        "--password=",
        "--key",
        "NOMAD_TOKEN",
        "set -x VAULT_TOKEN",
        "consul -token",
        "X-Vault-Token",
    ];
    const GLUE: &[&str] = &[
        "=", ": ", " := ", " => ", " == ", "\"", "'", "]", "[", " ", "  ", "\t", "\n", "****", "*",
        ",", "}", "{", "|",
    ];

    /// Text in which credentials, assignment shapes, quotes, the marker and whitespace occur
    /// often, so property tests reach the Owned path. Credentials come from the pattern table's
    /// own plantable fixtures, so a new pattern is generated automatically.
    fn credential_dense() -> impl Strategy<Value = String> {
        let token = prop_oneof![
            4 => prop::sample::select(plantable()).prop_map(str::to_owned),
            3 => prop::sample::select(NAMES_AND_FLAGS.to_vec()).prop_map(str::to_owned),
            3 => prop::sample::select(GLUE.to_vec()).prop_map(str::to_owned),
            2 => "[a-z0-9]{1,8}",
        ];
        prop::collection::vec(token, 0..12).prop_map(|parts| parts.concat())
    }

    /// The expressions `should_save` matched before this module existed, verbatim from
    /// `atuin-client/src/secrets.rs` at 7baae5c23. FROZEN. A pattern edit that makes
    /// `contains_secret` disagree with this set changes which commands Atuin drops from history,
    /// and needs its own review — it is not a redaction tweak.
    const OLD_PATTERNS: &[&str] = &[
        "A[KS]IA[0-9A-Z]{16}",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "AZURE_.*_KEY",
        "GOOGLE_SERVICE_ACCOUNT_KEY",
        r"atuin\s+login",
        "ghp_[a-zA-Z0-9]{36}",
        "gh1_[A-Za-z0-9]{21}_[A-Za-z0-9]{59}|github_pat_[0-9][A-Za-z0-9]{21}_[A-Za-z0-9]{59}",
        "gho_[A-Za-z0-9]{36}",
        "ghu_[A-Za-z0-9]{36}",
        "ghs_[A-Za-z0-9._-]{36,}",
        "ghr_[A-Za-z0-9]{76}",
        r"v1\.[0-9A-Fa-f]{40}",
        "glpat-[a-zA-Z0-9_]{20}",
        "xoxb-[0-9]{11}-[0-9]{11}-[0-9a-zA-Z]{24}",
        "xoxp-[0-9]{11}-[0-9]{11}-[0-9a-zA-Z]{24}",
        "T[a-zA-Z0-9_]{8}/B[a-zA-Z0-9_]{8}/[a-zA-Z0-9_]{24}",
        "sk_test_[0-9a-zA-Z]{24}",
        "sk_live_[0-9a-zA-Z]{24}",
        "nf[pcoub]_[0-9a-zA-Z]{36}",
        "npm_[A-Za-z0-9]{36}",
        "pul-[0-9a-f]{40}",
    ];
    /// The old set, and the credential formats of particular services added since, each reviewed
    /// for what it keeps out of history (see `vendors`).
    static OLD: LazyLock<RegexSet> = LazyLock::new(|| {
        let vendors = vendors::VENDOR_PATTERNS.iter().map(|pattern| pattern.regex);
        RegexSet::new(OLD_PATTERNS.iter().copied().chain(vendors))
            .expect("frozen old patterns compile")
    });

    /// Boundary strings where a rewrite is most likely to drift from the old set: bare mentions,
    /// odd whitespace inside the Azure wildcard, newlines inside `atuin\s+login`, near-misses.
    #[rstest]
    #[case::bare_name("AWS_SECRET_ACCESS_KEY")]
    #[case::mention("echo $AWS_SESSION_TOKEN")]
    #[case::azure_with_space("AZURE_ X_KEY")]
    #[case::azure_with_tab("AZURE_\tX_KEY")]
    #[case::azure_tokens_apart("AZURE_TENANT_ID=abc AZURE_CLIENT_SECRET=s OTHER_KEY=v")]
    #[case::azure_no_key("AZURE_TENANT_ID=abc")]
    #[case::login_newline("atuin\nlogin")]
    #[case::login_no_space("atuinlogin")]
    #[case::login_bare("atuin login")]
    #[case::lowercase_aws("aws_secret_access_key = x")]
    #[case::marker("****")]
    #[case::empty("")]
    #[case::azure_across_lines("AZURE_X\nY_KEY")]
    #[case::login_crlf("atuin\r\nlogin -p hunter2")]
    #[case::login_nbsp("atuin\u{a0}login -p hunter2")]
    #[case::stripe_test_one_short(&format!("sk_test_{}", "a".repeat(23)))]
    fn contains_secret_agrees_with_the_old_set_on_boundary_strings(#[case] s: &str) {
        assert_eq!(contains_secret(s), OLD.is_match(s), "{s:?}");
    }

    /// The contract `redact` relies on: without this group it would not know which part of a match
    /// is the credential and which is the variable name holding it.
    #[rstest]
    fn every_pattern_names_its_secret_group() {
        let regexes = REDACTION
            .iter()
            .flat_map(|table| (0..table.regexes.len()).map(|i| table.regexes.get_or_compile(i)));
        for (pattern, regex) in redaction_patterns().zip(regexes) {
            assert!(
                regex.capture_names().any(|name| name == Some(SECRET_GROUP)),
                "{} does not name a `{SECRET_GROUP}` capture group",
                pattern.name
            );
        }
    }

    /// `redact` scans with the vendor regexes `contains_secret` compiled, not a second copy with
    /// match caches of its own on every thread that runs both.
    #[rstest]
    fn redaction_shares_the_vendor_regexes() {
        assert!(
            REDACTION.iter().any(|table| table.regexes.shares_slots(&VENDOR_REGEXES)),
            "no redaction table borrows VENDOR_REGEXES"
        );
    }

    /// Every pattern `contains_secret` checks must have a non-empty literal prefilter that matches
    /// all of its own test cases (so normal commands skip regex compilation completely without
    /// missing any credential).
    #[rstest]
    fn every_history_pattern_has_sound_literals() {
        for pattern in history_patterns() {
            match pattern.literals {
                super::Literals::Exact(needles) => {
                    assert!(!needles.is_empty(), "{} has empty literal list", pattern.name);
                    assert!(
                        needles.iter().all(|n| !n.is_empty()),
                        "{} has an empty literal needle",
                        pattern.name
                    );
                }
                super::Literals::AsciiCaseInsensitive(needles) => {
                    assert!(!needles.is_empty(), "{} has empty literal list", pattern.name);
                    assert!(
                        needles.iter().all(|n| !n.is_empty()
                            && n.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase())),
                        "{} has non-lowercase-ASCII needle",
                        pattern.name
                    );
                }
                super::Literals::None => {
                    panic!("{} is missing a literal prefilter", pattern.name);
                }
            }
            for test in pattern.tests {
                assert!(
                    pattern.literals.could_match(test.input),
                    "{} literal prefilter missed its own test input: {}",
                    pattern.name,
                    test.input
                );
            }
        }
    }

    /// Ordinary shell commands must not trigger any pattern's literal prefilter, so
    /// `contains_secret` compiles zero regexes on the hot path.
    #[rstest]
    #[case("ls -la /tmp")]
    #[case("git status")]
    #[case("git commit -m 'fix perf regression'")]
    #[case("cargo test --workspace")]
    #[case("cd ~/src/project")]
    #[case("echo hello world")]
    fn ordinary_commands_skip_all_regex_compilation(#[case] command: &str) {
        for pattern in history_patterns() {
            assert!(
                !pattern.literals.could_match(command),
                "{} prefilter unexpectedly matched ordinary command {command:?}",
                pattern.name
            );
        }
    }

    #[rstest]
    fn every_pattern_is_recognised() {
        for pattern in history_patterns() {
            for test in pattern.tests {
                assert!(
                    contains_secret(test.input),
                    "{} not recognised: {}",
                    pattern.name,
                    test.input
                );
            }
        }
    }

    /// Each pattern's test value must redact to exactly what the pattern promises. Run both bare
    /// and embedded in surrounding text, since output is rarely just the credential.
    #[rstest]
    fn every_pattern_redacts_to_its_declared_value(#[values(false, true)] embed: bool) {
        for pattern in redaction_patterns() {
            for test in pattern.tests {
                let wrap = |s: &str| {
                    if embed {
                        format!("some random text {s} some more random text")
                    } else {
                        s.to_string()
                    }
                };
                let (input, expected) = (wrap(test.input), wrap(test.redacted));

                assert_eq!(
                    &*redact(&input),
                    expected.as_str(),
                    "{} redacted wrongly",
                    pattern.name
                );
            }
        }
    }

    /// `contains_secret` decides whether a command is stored at all, so these cases are the guard
    /// on that behaviour: a pattern that stopped matching a mere mention would start letting the
    /// command through, and its output would start being captured.
    #[rstest]
    #[case::assignment("AWS_SECRET_ACCESS_KEY=KEYDATA", true)]
    #[case::mere_mention_with_no_value("echo $AWS_SECRET_ACCESS_KEY", true)]
    #[case::login_without_arguments("atuin login", true)]
    #[case::bare_credential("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", true)]
    #[case::kubectl_secret_literal(
        "kubectl create secret generic mysecret --from-literal=password=hunter2",
        true
    )]
    #[case::ordinary_command("ls -la /tmp", false)]
    #[case::empty("", false)]
    #[case::the_marker_itself("****", false)]
    fn recognises_text_involving_a_credential(#[case] input: &str, #[case] expected: bool) {
        assert_eq!(contains_secret(input), expected);
    }

    #[rstest]
    // Blanking the name and leaving the value beside it would be worse than doing nothing,
    // because it looks like it worked.
    #[case::assignment_keeps_its_name(
        "export AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI",
        "export AWS_SECRET_ACCESS_KEY=****"
    )]
    #[case::colon_separated_assignment("AWS_SESSION_TOKEN: abc123", "AWS_SESSION_TOKEN: ****")]
    // One match can only fill one group, which is why the login password and key are separate
    // patterns; both must fire on the same command.
    #[case::both_credentials_of_one_login(
        "atuin login -u mycoolusername -p mycoolpassword -k \"lots of random words\"",
        "atuin login -u mycoolusername -p **** -k ****"
    )]
    #[case::single_quoted_login_password("atuin login -p 'hunter two'", "atuin login -p ****")]
    #[case::long_login_flag("atuin login --password=hunter2", "atuin login --password=****")]
    // A greedy `AZURE_.*_KEY` would span from the first name to the last, putting the first value
    // outside the captured group and so leaving it exposed.
    #[case::two_assignments_stay_two_matches(
        "export AZURE_A_KEY=one AZURE_B_KEY=two",
        "export AZURE_A_KEY=**** AZURE_B_KEY=****"
    )]
    #[case::surrounding_text_survives(
        "export TOKEN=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 # for ci",
        "export TOKEN=**** # for ci"
    )]
    // Splicing is by byte offset, so a multi-byte neighbour would panic on a mid-character span.
    #[case::multibyte_neighbours_survive(
        "café ☕ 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 ☕ café",
        "café ☕ **** ☕ café"
    )]
    #[case::credential_at_the_very_start(
        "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 is the token",
        "**** is the token"
    )]
    #[case::two_credentials_on_separate_lines(
        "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\nglpat-RkE_BG5p_bbjML21WSfy",
        "****\n****"
    )]
    // Five stars is not the marker; it is a value, and comes out as the marker.
    #[case::five_stars_are_a_value("AWS_SECRET_ACCESS_KEY=*****", "AWS_SECRET_ACCESS_KEY=****")]
    // A patch's lines (Codex `apply_patch`, opencode `patchText`, a unified diff) start with
    // `+`, `-` or ` `: what is set on one is redacted as it would be on its own.
    #[case::added_to_a_patch(
        "*** Add File: config/database.yml\n+production:\n+  password: hunter2xyz\n+  host: db",
        "*** Add File: config/database.yml\n+production:\n+  password: ****\n+  host: db"
    )]
    #[case::changed_in_a_patch(
        "@@\n-spring.datasource.password=old\n+spring.datasource.password=hunter2xyz",
        "@@\n-spring.datasource.password=****\n+spring.datasource.password=****"
    )]
    #[case::added_aws_credentials(
        "+[default]\n+aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        "+[default]\n+aws_secret_access_key = ****"
    )]
    #[case::added_env_var("+API_KEY=abcdef1234567\n", "+API_KEY=****\n")]
    #[case::added_list_item("+  - password: hunter2xyz", "+  - password: ****")]
    // JSON text, its lines escaped (`\n`): a line it holds is still a line.
    #[case::patch_in_json_text(
        r#"{"patchText":"*** Begin Patch\n+password: hunter2xyz\n*** End Patch"}"#,
        r#"{"patchText":"*** Begin Patch\n+password: ****\n*** End Patch"}"#
    )]
    #[case::setting_in_json_text(
        r#"log: "first\npassword=hunter2xyz""#,
        r#"log: "first\npassword=****""#
    )]
    #[case::env_var_in_json_text(r#""x\nAPI_KEY=abcdef123456""#, r#""x\nAPI_KEY=****""#)]
    #[case::bearer_in_json_text(
        r#""result\nBearer abcdefghijklmnopqrstuvwxyz""#,
        r#""result\nBearer ****""#
    )]
    // JSON text clipped mid-string: its last line ends with the text.
    #[case::clipped_json_text(r#""a\npassword: hunter2"#, r#""a\npassword: ****"#)]
    #[case::command_in_json_text(
        r#"{"cmd": "PGPASSWORD=hunter2xyz psql -h db -c select1"}"#,
        r#"{"cmd": "PGPASSWORD=**** psql -h db -c select1"}"#
    )]
    #[case::password_flag_in_a_script(
        "bash -lc 'docker login --password s3cret'",
        "bash -lc 'docker login --password ****'"
    )]
    #[case::password_flag_in_json_text(
        r#"{"cmd":"docker login --password s3cret\ndocker push x"}"#,
        r#"{"cmd":"docker login --password ****\ndocker push x"}"#
    )]
    #[case::password_flag_then_command(
        "docker login --password s3cret; docker push x",
        "docker login --password ****; docker push x"
    )]
    #[case::password_flag_in_a_subshell(
        "(docker login --password s3cret)&& echo",
        "(docker login --password ****)&& echo"
    )]
    #[case::password_flag_then_and(
        "docker login --password s3cret&& echo",
        "docker login --password ****&& echo"
    )]
    #[case::clipped_json_line_in_output(
        "\"a\\naws_secret_access_key = CXAT00ju\nmore output",
        "\"a\\naws_secret_access_key = ****\nmore output"
    )]
    #[case::password_flag_quoted_in_prose("`--password=hunter2xyz`, or", "`--password=****`, or")]
    #[case::jwt_in_json_text(
        r#"{"data":"x\teyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"}"#,
        r#"{"data":"x\t****"}"#
    )]
    // A password given on the command line.
    #[case::password_flag_apart(
        "docker login -u me --password hunter2xyz r.io",
        "docker login -u me --password **** r.io"
    )]
    // AWS's own files and commands spell the name in lowercase.
    #[case::lowercase_aws_assignment(
        "export aws_secret_access_key=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        "export aws_secret_access_key=****"
    )]
    fn redacts(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(&*redact(input), expected);
    }

    /// Borrowed means "nothing was taken out". Note this is weaker than [`contains_secret`] being
    /// false: a pattern can match text that doesn't hold a value to remove.
    #[rstest]
    #[case::ordinary_command("ls -la /tmp")]
    #[case::empty("")]
    #[case::the_marker_itself("****")]
    #[case::named_but_never_assigned("echo $AWS_SECRET_ACCESS_KEY")]
    #[case::login_without_arguments("atuin login")]
    #[case::almost_a_token("ghp_tooshort")]
    #[case::already_redacted_assignment("AWS_SECRET_ACCESS_KEY=****")]
    #[case::already_redacted_login("atuin login -p ****")]
    #[case::two_markers_as_value("AWS_SESSION_TOKEN=**** ****")]
    #[case::yaml_literal_block("stringData:\n  AWS_SECRET_ACCESS_KEY: |-\n    wJalr\n")]
    #[case::yaml_folded_block("AWS_SECRET_ACCESS_KEY: >-\n  v")]
    #[case::heredoc("AWS_SESSION_TOKEN = <<EOT\nVALUE\nEOT")]
    #[case::shell_continuation("export AWS_SECRET_ACCESS_KEY=\\\nVALUE")]
    #[case::yaml_tag("AWS_SECRET_ACCESS_KEY: !!binary |\n  d0phbHI=")]
    #[case::yaml_anchor("AWS_SECRET_ACCESS_KEY: &key\n  v")]
    #[case::multiline_json_opener("GOOGLE_SERVICE_ACCOUNT_KEY={\n  \"type\": \"x\"\n}")]
    fn passes_text_through_borrowed(#[case] input: &str) {
        assert!(matches!(redact(input), Cow::Borrowed(_)), "{input:?} should not be copied");
    }

    #[rstest]
    // The `ghs_` character class swallows the `ghp_` token that follows it, so the two patterns
    // match overlapping spans and must collapse into a single marker.
    #[case::overlapping(&format!("ghs_{}ghp_{}", "a".repeat(32), "b".repeat(36)), "****")]
    #[case::adjacent(&format!("ghp_{} npm_{}", "a".repeat(36), "b".repeat(36)), "**** ****")]
    // Distinct credentials with nothing between them are adjacent, not overlapping: two
    // credentials were found, so two markers is the honest result.
    #[case::touching(&format!("ghp_{}npm_{}", "a".repeat(36), "b".repeat(36)), "********")]
    // Starts inside the previous span and runs past it. This is the branch of the splice loop
    // that advances the cursor without writing a second marker; nothing else reaches it.
    #[case::runs_past(&format!("ghp_{}ghs_{}", "a".repeat(33), "b".repeat(36)), "****")]
    fn merges_spans(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(&*redact(input), expected);
    }

    /// Two patterns can carve one stretch of text into spans whose leftovers a second pass would
    /// capture differently: here the type-annotation branch of `assigned!` takes `aAKIA…` for a
    /// type name, the AWS key pattern redacts the key inside it, and the leftover `a****` reads as
    /// a plain value next time round. `redact` runs to a fixed point so that stored output never
    /// changes on re-processing.
    #[rstest]
    #[case::credential_in_a_type_position(
        "AWS_SECRET_ACCESS_KEY: aAKIAIOSFODNN7EXAMPLE => ",
        "AWS_SECRET_ACCESS_KEY: **** => "
    )]
    #[case::credential_in_a_type_position_with_a_value(
        "AWS_SECRET_ACCESS_KEY: xAKIAIOSFODNN7EXAMPLE = y",
        "AWS_SECRET_ACCESS_KEY: **** = ****"
    )]
    fn redaction_reaches_a_fixed_point_in_one_call(#[case] input: &str, #[case] expected: &str) {
        let once = redact(input);
        assert_eq!(&*once, expected);
        assert!(matches!(redact(&once), Cow::Borrowed(_)), "a second pass changed {once:?}");
    }

    proptest! {
        /// Plant credentials between stretches of ordinary text. Every credential must become
        /// exactly one marker, and every stretch around them must survive verbatim -- which pins
        /// the splicing, the sort, and the span boundaries all at once.
        ///
        /// Lowercase filler cannot form a credential of its own (every pattern needs an uppercase
        /// letter, a digit, punctuation or whitespace), and the spaces around each planted value stop a
        /// greedy class from reaching into its neighbours.
        #[rstest]
        fn planted_credentials_go_and_their_surroundings_stay(
            parts in prop::collection::vec(("[a-z]{0,16}", prop::sample::select(plantable())), 1..6),
            tail in "[a-z]{0,16}",
        ) {
            let mut input = String::new();
            let mut expected = String::new();
            for (filler, credential) in &parts {
                prop_assume!(!contains_secret(filler));
                input.push_str(filler);
                input.push(' ');
                input.push_str(credential);
                input.push(' ');

                expected.push_str(filler);
                expected.push(' ');
                expected.push_str(REDACTED);
                expected.push(' ');
            }
            prop_assume!(!contains_secret(&tail));
            input.push_str(&tail);
            expected.push_str(&tail);

            prop_assert_eq!(&*redact(&input), expected.as_str());
        }

        /// The contract callers rely on to avoid copying clean output.
        #[rstest]
        fn borrowed_exactly_when_nothing_changed(s in credential_dense()) {
            match redact(&s) {
                Cow::Borrowed(out) => prop_assert_eq!(out, s.as_str()),
                Cow::Owned(out) => prop_assert_ne!(out.as_str(), s.as_str()),
            }
        }

        /// Redacting again must be a no-op, or the marker itself would be feeding the patterns.
        #[rstest]
        fn redaction_is_idempotent(s in credential_dense()) {
            let once = redact(&s).into_owned();
            prop_assert_eq!(&*redact(&once), once.as_str());
        }

        /// Arbitrary unicode either side of a planted credential: the credential still goes, and
        /// the byte-offset splicing must not land mid-character.
        #[rstest]
        fn a_planted_credential_goes_whatever_surrounds_it(
            prefix in "\\PC{0,20}",
            suffix in "\\PC{0,20}",
            credential in prop::sample::select(plantable()),
        ) {
            let redacted = redact(&format!("{prefix} {credential} {suffix}")).into_owned();
            prop_assert!(redacted.contains(REDACTED));
            prop_assert!(!redacted.contains(credential));
        }

        /// `contains_secret` must recognise exactly what the old set did. A string that stops
        /// matching would start being stored, and its output captured; one that starts matching
        /// would silently vanish from history.
        #[rstest]
        fn contains_secret_matches_the_old_pattern_set_exactly(s in credential_dense()) {
            let expected = OLD.is_match(&s);
            prop_assert_eq!(contains_secret(&s), expected, "{:?}", s);
            prop_assert_eq!(contains_secret_linear(&s), expected, "{:?}", s);
        }

        #[rstest]
        fn each_prefilter_matches_exactly_where_its_pattern_does(s in credential_dense()) {
            for pattern in history_patterns() {
                let Some(prefilter) = pattern.prefilter else { continue };
                prop_assert_eq!(
                    regex::Regex::new(prefilter).unwrap().is_match(&s),
                    regex::Regex::new(pattern.regex).unwrap().is_match(&s),
                    "{}: {:?}", pattern.name, s
                );
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            max_local_rejects: 1_000_000,
            ..ProptestConfig::default()
        })]

        // A filter on the strategy, not `prop_assume!`: with credential-dense input most samples
        // are rejected, and proptest's global-reject cap (1024) does not scale with the case
        // count, so `prop_assume!` would fail the test under PROPTEST_CASES=2000. Local rejects
        // from a filter are capped far higher.
        #[rstest]
        fn text_with_nothing_recognisable_is_returned_as_is(
            s in credential_dense().prop_filter("contains a secret", |s| {
                !contains_secret(s)
                    && !REDACTION
                        .iter()
                        .flat_map(|table| {
                            (0..table.regexes.len()).map(|i| table.regexes.get_or_compile(i))
                        })
                        .any(|r| r.is_match(s))
            }),
        ) {
            prop_assert!(matches!(redact(&s), Cow::Borrowed(_)));
        }
    }

    /// Every assignment shape, against every env-var pattern. The four patterns share one suffix
    /// builder precisely so this cannot drift per pattern again; the `contains_secret` assertion
    /// on every shape — including the bare mention — is the should_save guard for all four.
    #[rstest]
    fn every_env_var_pattern_redacts_each_assignment_shape(
        #[values(
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AZURE_STORAGE_ACCOUNT_KEY",
            "GOOGLE_SERVICE_ACCOUNT_KEY"
        )]
        name: &str,
        #[values(
            ("NAME=wJalrXUtnFEMI", "NAME=****"),
            ("NAME = wJalrXUtnFEMI", "NAME = ****"),
            ("NAME: wJalrXUtnFEMI", "NAME: ****"),
            ("NAME: AQoDYXdzEJr==", "NAME: ****"),
            ("NAME: abc=def", "NAME: ****"),
            ("NAME:abc==", "NAME:****"),
            ("NAME := wJalrXUtnFEMI", "NAME := ****"),
            ("NAME => wJalrXUtnFEMI", "NAME => ****"),
            ("NAME == wJalrXUtnFEMI", "NAME == ****"),
            ("export NAME=\"a b c\"", "export NAME=****"),
            ("NAME='{\"type\": \"service_account\", \"k\": \"v\"}'", "NAME=****"),
            ("{\"NAME\": \"wJalr\", \"X\": 1}", "{\"NAME\": ****, \"X\": 1}"),
            ("{\"NAME\":\"wJalr\",\"X\":1}", "{\"NAME\":****,\"X\":1}"),
            ("'NAME': 'wJalr', 'X': '1'", "'NAME': ****, 'X': '1'"),
            ("os.environ[\"NAME\"] = \"wJalr\"", "os.environ[\"NAME\"] = ****"),
            ("+ \"NAME\" = \"wJalr\"", "+ \"NAME\" = ****"),
            ("NAME    wJalrXUtnFEMI", "NAME    ****"),
            ("NAME\twJalrXUtnFEMI", "NAME\t****"),
            ("│ NAME │ wJalr │", "│ NAME │ **** │"),
            ("NAME: str = \"wJalr\"", "NAME: str = ****"),
            ("const NAME: &str = \"wJalr\";", "const NAME: &str = ****;"),
            ("NAME: Optional[str] = \"wJalr\"", "NAME: Optional[str] = ****"),
            ("NAME=wJalr/K7+MD=", "NAME=****"),
            ("NAME=abc;", "NAME=****;"),
            ("(NAME=abc)", "(NAME=****)"),
            ("NAME=", "NAME="),
            ("NAME= ", "NAME= "),
            ("NAME=\nOTHER=value", "NAME=\nOTHER=value"),
            ("NAME:\n  password: hunter2", "NAME:\n  password: ****"),
            ("echo $NAME", "echo $NAME"),
            ("NAME is required", "NAME is required"),
            ("set NAME, and OTHER", "set NAME, and OTHER"),
            ("NAME={\"type\":\"service_account\",\"private_key\":\"-----BEGIN\"}", "NAME=****"),
            ("NAME={\"type\": \"service_account\", \"private_key\": \"-----BEGIN\"}", "NAME=****"),
            ("NAME={\"a\": {\"b\": {\"c\": 1}}} tail", "NAME=**** tail"),
            ("{\"NAME\": {\"a\":1}, \"X\": 1}", "{\"NAME\": ****, \"X\": 1}"),
            ("NAME=[\"a\", \"b\"] rest", "NAME=**** rest"),
            ("│ NAME │ {\"type\": \"service_account\"} │", "│ NAME │ **** │"),
            ("NAME=\x1b[31;1mwJalr\x1b[m", "NAME=****"),
            ("NAME=\x1b[38;2;166;226;46m\"wJalr\"\x1b[m", "NAME=****"),
            ("[\"NAME=V\",\"PATH=/usr/bin\",\"HOME=/root\"]", "[\"NAME=****\",\"PATH=/usr/bin\",\"HOME=/root\"]"),
            ("Environment=\"NAME=V\" \"FOO=bar\"", "Environment=\"NAME=****\" \"FOO=bar\""),
            ("{\"NAME\": \"ab\\\"cd\", \"Expiration\": \"2026\"}", "{\"NAME\": ****, \"Expiration\": \"2026\"}"),
            ("NAME: |wJalr/K7|", "NAME: ****"),
            ("NAME   = ", "NAME   = "),
            ("NAME  =\nOTHER=x", "NAME  =\nOTHER=x"),
            ("pub const NAME: &'static str = \"wJalr\";", "pub const NAME: &'static str = ****;"),
            ("NAME: str | None = \"wJalr\"", "NAME: str | None = ****"),
            ("NAME: dict[str, str] = {\"k\": \"wJalr\"}", "NAME: dict[str, str] = ****"),
            ("NAME: typing.Optional[str] = \"wJalr\"", "NAME: typing.Optional[str] = ****"),
            ("const NAME: string | undefined = 'wJalr';", "const NAME: string | undefined = ****;"),
            ("const NAME: Cow<'static, str> = \"wJalr\";", "const NAME: Cow<'static, str> = ****;"),
            ("NAME ?= wJalr", "NAME ?= ****"),
            ("NAME += wJalr", "NAME += ****"),
            ("$NAME[1]: |wJalr/K7|", "$NAME[1]: ****"),
            ("NAME_JSON={\"type\": \"service_account\"}", "NAME_JSON=****"),
            ("NAME_OLD=wJalr", "NAME_OLD=****"),
            ("{'NAME': 'wJalr', 'X': 'y = z'}", "{'NAME': ****, 'X': 'y = z'}"),
            ("NAME: abc123 AWS_REGION = us-east-1", "NAME: **** AWS_REGION = us-east-1"),
            ("NAME: wJalr, OTHER_TOKEN = tok", "NAME: ****, OTHER_TOKEN = tok"),
            ("NAME: \"wJalr\", \"Expiration\": \"2026 = x\"", "NAME: ****, \"Expiration\": \"2026 = x\""),
            ("NAME: Dict[str, Dict[str, str]] = {\"a\": {\"b\": \"c\"}}", "NAME: Dict[str, Dict[str, str]] = ****"),
            ("NAME={\"abc", "NAME=****"),
            ("NAME=[\"abc", "NAME=****"),
            ("NAME={\"a\":{\"b\":{\"c\":{\"d\":1}}}}", "NAME=****"),
            ("NAME=abc\"def\"", "NAME=****\"def\""),
            ("NAME_FILE=/run/secrets/aws", "NAME_FILE=****"),
        )]
        shape: (&str, &str),
    ) {
        let (input, expected) = (shape.0.replace("NAME", name), shape.1.replace("NAME", name));

        assert_eq!(&*redact(&input), expected, "input {input:?}");
        assert!(contains_secret(&input), "{input:?} must still be recognised");
        assert_eq!(
            matches!(redact(&input), Cow::Borrowed(_)),
            input == expected,
            "Borrowed must mean unchanged for {input:?}"
        );
    }

    /// Every flag spelling against every shape; the password and key patterns share one builder so
    /// that coverage is symmetric between them, which it was not before.
    #[rstest]
    fn every_login_flag_spelling_is_redacted(
        #[values("-p", "--password", "-k", "--key")] flag: &str,
        #[values(
            ("atuin login FLAG hunter2", "atuin login FLAG ****"),
            ("atuin login FLAG=hunter2", "atuin login FLAG=****"),
            ("atuin login FLAG 'hunter two'", "atuin login FLAG ****"),
            ("atuin login FLAG \"hunter two\"", "atuin login FLAG ****"),
            ("atuin login -u me FLAG hunter2 --other x", "atuin login -u me FLAG **** --other x"),
            ("atuin login FLAG \"it's \\\"quoted\\\" here\"", "atuin login FLAG ****"),
            ("atuin login FLAG 'it'\"'\"'s'", "atuin login FLAG ****"),
            ("atuin login FLAG \"hun\"ter2", "atuin login FLAG ****"),
            ("atuin login FLAG \"oops\nls -la\ncat f", "atuin login FLAG ****\nls -la\ncat f"),
            ("atuin login FLAG", "atuin login FLAG"),
            ("atuin login FLAG ****", "atuin login FLAG ****"),
            ("atuin login FLAG \x1b[31;1mhunter2\x1b[m", "atuin login FLAG ****"),
            ("atuin login FLAG=", "atuin login FLAG="),
            ("atuin login -u me \\\n  FLAG hunter2\n", "atuin login -u me \\\n  FLAG ****\n"),
            ("atuin login \\\n\tFLAG hunter2", "atuin login \\\n\tFLAG ****"),
            ("atuin login\nFLAG hunter2", "atuin login\nFLAG ****"),
        )]
        shape: (&str, &str),
    ) {
        let (input, expected) = (shape.0.replace("FLAG", flag), shape.1.replace("FLAG", flag));

        assert_eq!(&*redact(&input), expected, "input {input:?}");
        assert!(contains_secret(&input), "{input:?} must still be recognised");
        assert_eq!(
            matches!(redact(&input), Cow::Borrowed(_)),
            input == expected,
            "Borrowed must mean unchanged for {input:?}"
        );
    }

    /// clap accepts a short flag's value attached: `-phunter2`.
    #[rstest]
    #[case::attached_password("atuin login -u me -phunter2", "atuin login -u me -p****")]
    #[case::attached_key("atuin login -kabc", "atuin login -k****")]
    #[case::both_attached(
        "atuin login --password=hunter2 -kabc",
        "atuin login --password=**** -k****"
    )]
    // A following flag is taken as the value. This was already so and is not worth a lookahead
    // the regex crate does not have; the leak direction is safe (over-redaction).
    #[case::flag_as_value_is_over_redacted("atuin login -p -k y", "atuin login -p **** ****")]
    fn login_attached_and_adjacent_flags(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(&*redact(input), expected);
    }

    #[rstest]
    #[case::long_username_inside_the_window(
        &format!("atuin login --username {} -p hunter2", "a".repeat(400)),
        &format!("atuin login --username {} -p ****", "a".repeat(400))
    )]
    #[case::beyond_the_window_is_left_alone(
        &format!("atuin login {} -p secret", "x".repeat(520)),
        &format!("atuin login {} -p secret", "x".repeat(520))
    )]
    #[case::two_space_table_gap("AWS_SECRET_ACCESS_KEY  wJalr", "AWS_SECRET_ACCESS_KEY  ****")]
    #[case::double_quote_stops_at_the_line_end(
        "AWS_SECRET_ACCESS_KEY=\"abc\nexport OTHER=\"y\"\nls",
        "AWS_SECRET_ACCESS_KEY=****\nexport OTHER=\"y\"\nls"
    )]
    #[case::single_quote_stops_at_the_line_end(
        "AWS_SECRET_ACCESS_KEY='abc\nexport OTHER='y'\nls",
        "AWS_SECRET_ACCESS_KEY=****\nexport OTHER='y'\nls"
    )]
    fn window_gap_and_quote_bounds(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(&*redact(input), expected);
    }

    /// Modern Stripe secret keys are `sk_live_` plus 99 characters; the pattern's floor of 24 is
    /// the old format. A fixed width would redact 24 and leave 75 beside the marker.
    #[rstest]
    #[case::modern_live(&format!("sk_live_{}", "a".repeat(99)), "****")]
    #[case::modern_test(&format!("sk_test_{}", "b".repeat(99)), "****")]
    #[case::old_format_still_exact(concat!("sk_", "live_1234567890abcdefghijklmn"), "****")]
    #[case::followed_by_punctuation(&format!("key={}.", concat!("sk_", "live_1234567890abcdefghijklmn")), "key=****.")]
    fn stripe_keys_of_any_modern_length_are_fully_redacted(
        #[case] input: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(&*redact(input), expected);
    }

    /// One character short, one character wrong, one case wrong. Without these every *broadening*
    /// of a pattern passes the suite, and broadening contains_secret silently drops more commands
    /// from history. The lowercase AWS case also pins that case-sensitivity is deliberate.
    #[rstest]
    #[case::ghp_one_short(&format!("ghp_{}", "a".repeat(35)))]
    #[case::ghs_one_short(&format!("ghs_{}", "a".repeat(35)))]
    #[case::akia_one_short(&format!("AKIA{}", "B".repeat(15)))]
    #[case::pulumi_uppercase_hex(&format!("pul-{}", "ABCDEF0123".repeat(4)))]
    #[case::v1_unescaped_dot(&format!("v1x{}", "0".repeat(40)))]
    #[case::github_pat_no_leading_digit(&format!("github_pat_A{}_{}", "a".repeat(21), "b".repeat(59)))]
    #[case::login_without_whitespace("atuinlogin -p x")]
    #[case::stripe_one_short(&format!("sk_live_{}", "a".repeat(23)))]
    #[case::slack_webhook_short_team(&format!("T1234567/B12345678/{}", "x".repeat(24)))]
    #[case::slack_webhook_wrong_team_prefix(&format!("U00000000/B00000000/{}", "x".repeat(24)))]
    #[case::slack_bot_short_first_group(&format!("xoxb-123456789-12345678901-{}", "x".repeat(24)))]
    #[case::npm_one_short(&format!("npm_{}", "a".repeat(35)))]
    #[case::netlify_unknown_kind(&format!("nfx_{}", "a".repeat(36)))]
    #[case::stripe_test_one_short(&format!("sk_test_{}", "a".repeat(23)))]
    fn near_misses_are_not_credentials(#[case] input: &str) {
        assert!(!contains_secret(input), "{input:?} should not be recognised");
        assert!(matches!(redact(input), Cow::Borrowed(_)), "{input:?} should be left alone");
    }

    /// Credentials the structural patterns redact, but no credential format recognises: these
    /// don't keep a command out of history. The lowercase AWS case pins that the history formats
    /// are case-sensitive.
    #[rstest]
    #[case::lowercase_aws_name("aws_secret_access_key = wJalrXUtnFEMI")]
    #[case::url_password("postgres://app:123456@db/app")]
    #[case::quoted_password(r#"{"password": "violetmeadow"}"#)]
    fn redacted_but_not_kept_out_of_history(#[case] input: &str) {
        assert!(!contains_secret(input), "{input:?} should not drop a command");
        assert!(matches!(redact(input), Cow::Owned(_)), "{input:?} should be redacted");
    }

    /// Commands that sit close to a credential's shape and hold none. Recognising one would drop it
    /// from history without a word.
    #[rstest]
    #[case::path("export PATH=\"$PATH:~/bin/\"")]
    #[case::wrapper("export RUSTC_WRAPPER=sccache")]
    #[case::referenced("echo $ANTHROPIC_API_KEY")]
    #[case::unset("unset GITHUB_TOKEN")]
    #[case::url_without_userinfo("psql 'postgres://localhost:5432/atuin_dev'")]
    #[case::url_without_a_password("psql 'postgres://ellie@localhost:5432/atuin_dev'")]
    #[case::bearer_referenced(
        "curl -H \"Authorization: Bearer $FIRECRAWL_API\" http://localhost:4000"
    )]
    #[case::bearer_braced(
        "curl -i -H \"Authorization: Bearer ${GITHUB_TEST}\" https://api.github.com/repos/atuinsh/infra"
    )]
    #[case::kubectl_reads_a_secret("kubectl -n hub get secret hub-secret -o yaml")]
    #[case::kubectl_patches_another_kind(
        "kubectl patch pvc server-volume-0 -n monitoring -p '{\"spec\":{}}'"
    )]
    #[case::kubectl_configmap_literal("kubectl create configmap demo --from-literal=color=blue")]
    #[case::user_and_group("docker run -u 1000:1000 --rm alpine")]
    #[case::commit_message("git commit -m 'create secret scanning for the new endpoint'")]
    #[case::ssh_remote("git clone git@github.com:nixpulvis/oursh.git")]
    #[case::cargo("cargo run -p atuin -- search -i")]
    #[case::sk_inside_a_word("pip install flask-restful-swagger-documentation-generator")]
    #[case::re_inside_a_word("cat store_metadata_5f4dcc3b5aa765d61d8327deb882cf99.json")]
    #[case::tid_inside_a_word("grep clientid_from_the_environment_or_config_file src")]
    #[case::fc_inside_a_word("tar xf build-9a8b7fc-d41d8cd98f00b204e9800998ecf8427e.tar.gz")]
    #[case::slack_shaped_path("ls Templates/Backgrounds/some_really_long_file_name_here.png")]
    fn ordinary_commands_are_not_recognised(#[case] command: &str) {
        assert!(!contains_secret(command), "{command:?} should not be recognised");
    }

    /// A HashiCorp token lacks a format to recognise, so a command is kept out of history by where
    /// the token sits, and only when a literal sits there: a reference doesn't hold a token.
    #[rstest]
    #[case::prefixed("CONSUL_HTTP_TOKEN=00000000-0000-0000-0000-000000000000 consul members", true)]
    #[case::spaced_out("$env:VAULT_TOKEN = \"s.Kq3vX9ZbT2mLwR8yNc4pHd7J\"", true)]
    #[case::fish(
        "set --global --export CONSUL_HTTP_TOKEN 00000000-0000-0000-0000-000000000000",
        true
    )]
    #[case::flag_after_a_pipe(
        "true | consul kv get -token \"00000000-0000-0000-0000-000000000000\" a",
        true
    )]
    #[case::flag_on_a_continued_line(
        "consul members \\\n  -token=00000000-0000-0000-0000-000000000000",
        true
    )]
    #[case::flag_opening_a_continued_line(
        "nomad job status \\\n-token 00000000-0000-0000-0000-000000000000 web",
        true
    )]
    #[case::header(
        "curl -H \"X-Consul-Token: 00000000-0000-0000-0000-000000000000\" :8500/v1/agent/members",
        true
    )]
    #[case::header_without_a_blank(
        "http :8200/v1/sys/health X-Vault-Token:s.Kq3vX9ZbT2mLwR8yNc4pHd7J",
        true
    )]
    #[case::substituted("export NOMAD_TOKEN=$(vault read -field=secret_id nomad/creds/dev)", false)]
    #[case::referenced("export VAULT_TOKEN=\"${VAULT_TOKEN:-}\"", false)]
    #[case::fish_substituted("set -gx NOMAD_TOKEN (cat ~/.nomad-token)", false)]
    #[case::fish_erased("set -e NOMAD_TOKEN", false)]
    #[case::flag_referenced("nomad job status -token=$NOMAD_TOKEN", false)]
    #[case::header_substituted(
        "curl -H \"X-Vault-Token: $(cat token)\" :8200/v1/sys/health",
        false
    )]
    #[case::token_file_flag("consul members -token-file=/etc/consul.d/token", false)]
    #[case::token_file_variable("export CONSUL_HTTP_TOKEN_FILE=/etc/consul.d/token", false)]
    #[case::mentioned("grep NOMAD_TOKEN config.hcl", false)]
    #[case::subcommand("nomad acl token self", false)]
    #[case::too_short_to_be_a_token("VAULT_TOKEN=root vault status", false)]
    #[case::flag_of_another_command("consul members; gh -token abcdef123456", false)]
    fn hashicorp_tokens_are_recognised_where_they_sit(
        #[case] command: &str,
        #[case] recognised: bool,
    ) {
        assert_eq!(contains_secret(command), recognised, "{command:?}");
    }

    /// The table-driven tests and the planted-credential properties only cover a pattern if it
    /// brings its own cases. Without this floor, `tests: &[]` silently removes a pattern from all
    /// of them and the suite stays green.
    #[rstest]
    fn every_pattern_has_a_case_that_actually_redacts() {
        for pattern in redaction_patterns() {
            assert!(!pattern.tests.is_empty(), "{} has no test cases", pattern.name);
            assert!(
                pattern.tests.iter().any(|test| test.input != test.redacted),
                "{} has no case in which anything is redacted",
                pattern.name
            );
        }
    }

    #[rstest]
    #[case::key("atuin key", true)]
    #[case::key_base64("atuin key --base64", true)]
    #[case::highlighted_account_login("\x1b[32matuin\x1b[0m account login -u me", true)]
    #[case::account_register("atuin account register", true)]
    #[case::register("atuin register -u x", true)]
    #[case::change_password("atuin account change-password", true)]
    #[case::login("atuin login -u me", true)]
    #[case::keys_subcommand("atuin keys list", false)]
    #[case::history("atuin history list", false)]
    #[case::unrelated_key_word("cat keyfile", false)]
    #[case::plain("ls", false)]
    #[case::echoed_mention("echo atuin key", false)]
    #[case::printed_mention("printf 'atuin login'", false)]
    #[case::grepped_mention("grep \"atuin register\" notes.txt", false)]
    #[case::commit_message("git commit -m \"atuin login fix\"", false)]
    #[case::help_lookup("man atuin key", false)]
    #[case::after_and("atuin sync && atuin key", true)]
    #[case::after_semicolon("clear; atuin key", true)]
    #[case::after_pipe("echo | atuin login -u me", true)]
    #[case::piped_out("atuin key | pbcopy", true)]
    #[case::command_substitution("echo $(atuin key)", true)]
    #[case::backticks("echo `atuin key`", true)]
    #[case::subshell("(atuin key)", true)]
    #[case::next_line("ls\natuin key", true)]
    #[case::sudo("sudo atuin key", true)]
    #[case::timed("time atuin account register", true)]
    #[case::env_prefix("ATUIN_CONFIG_DIR=/tmp/x atuin login -u me", true)]
    #[case::by_path("./target/debug/atuin key", true)]
    #[case::brace_group("{ atuin key; }", true)]
    #[case::shell_script("bash -lc 'atuin key'", true)]
    #[case::shell_script_flags_apart("/bin/zsh -l -c \"atuin login -u me\"", true)]
    #[case::shell_script_after("cd ~ && sh -c 'atuin key --base64'", true)]
    #[case::shell_script_mention("bash -c 'echo atuin key'", false)]
    #[case::shell_script_long_flag("fish --command 'atuin key'", true)]
    #[case::shell_script_long_flag_joined("fish --command='atuin login -u me'", true)]
    #[case::negated("! atuin key", true)]
    #[case::in_a_branch("if true; then atuin key; fi", true)]
    #[case::in_a_loop("for i in 1; do atuin login -u me; done", true)]
    #[case::otherwise("if false; then :; else atuin key; fi", true)]
    #[case::absolute_path("/usr/local/bin/atuin key --base64", true)]
    #[case::gh_token("gh auth token", true)]
    #[case::gh_status_token("gh auth status --show-token", true)]
    #[case::gh_status("gh auth status", false)]
    #[case::gcloud("gcloud auth print-access-token", true)]
    #[case::gcloud_adc("gcloud auth application-default print-access-token", true)]
    #[case::aws_configure("aws --profile prod configure get aws_secret_access_key", true)]
    #[case::aws_ecr("aws ecr get-login-password | docker login --password-stdin x", true)]
    #[case::aws_sts("aws sts assume-role --role-arn x --role-session-name y", true)]
    #[case::aws_other("aws s3 ls", false)]
    #[case::az("az account get-access-token", true)]
    #[case::kubectl_secret("kubectl -n prod get secret db -o yaml", true)]
    #[case::kubectl_pods("kubectl get pods", false)]
    #[case::kubectl_raw("kubectl config view --raw", true)]
    #[case::vault("vault kv get secret/db", true)]
    #[case::op("op read op://vault/item/password", true)]
    #[case::pass("pass show email/work", true)]
    #[case::keychain("security find-generic-password -s x -w", true)]
    #[case::keychain_no_password("security find-generic-password -s x", false)]
    #[case::printenv("printenv GITHUB_TOKEN", true)]
    #[case::env_alone("env", true)]
    #[case::env_piped("env | grep AWS", true)]
    #[case::env_prefix_runs("env FOO=1 cargo test", false)]
    #[case::set_alone("set", true)]
    #[case::set_option("set -euo pipefail", false)]
    #[case::export_p("export -p", true)]
    #[case::terraform_json("terraform output -json", true)]
    #[case::terraform("terraform output", false)]
    #[case::git_credential("git credential fill", true)]
    #[case::wrapped("bash -lc 'gh auth token'", true)]
    #[case::mentioned("echo gh auth token", false)]
    #[case::beside_non_ascii("echo 'café ☕'\natuin key", true)]
    // ASCII word boundaries: a non-ASCII letter ends a word, which errs towards withholding.
    #[case::non_ascii_suffix("atuin keyé", true)]
    fn commands_whose_output_may_hold_a_credential(#[case] command: &str, #[case] unsafe_: bool) {
        assert_eq!(output_unsafe(command), unsafe_);
    }

    /// The user's patterns redact their `secret` group, or all they match.
    #[rstest]
    #[case::whole(r"ACME-[0-9]{6}", "id ACME-123456 ok", "id **** ok")]
    #[case::group(r"pin: (?<secret>\d+)", "pin: 4242", "pin: ****")]
    #[case::with_builtin(
        r"ACME-[0-9]{6}",
        "ACME-123456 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",
        "**** ****"
    )]
    #[case::nothing(r"ACME-[0-9]{6}", "nothing here", "nothing here")]
    #[case::like_a_block_opener(r"!![A-Za-z0-9]+", "pw !!S3cret42", "pw ****")]
    fn the_users_patterns_redact_too(
        #[case] pattern: &str,
        #[case] input: &str,
        #[case] expected: &str,
    ) {
        let redactor = Redactor::new(vec![regex::Regex::new(pattern).unwrap()], BuiltinSecrets::On);
        assert_eq!(redactor.redact(input), expected);
    }

    fn users_patterns_only() -> Redactor {
        Redactor::new(vec![regex::Regex::new(r"ACME-[0-9]{6}").unwrap()], BuiltinSecrets::Off)
    }

    /// Owned text redacts as borrowed text does, and keeps its allocation when nothing in it
    /// needs redacting.
    #[rstest]
    #[case::redacted("id ACME-123456", "id ****", false)]
    #[case::clean("nothing to see", "nothing to see", true)]
    fn owned_redaction_keeps_clean_text(
        #[case] text: &str,
        #[case] expected: &str,
        #[case] kept: bool,
    ) {
        let owned = text.to_owned();
        let pointer = owned.as_ptr();

        let redacted = users_patterns_only().redact_owned(owned);
        assert_eq!(redacted, expected);
        assert_eq!(redacted.as_ptr() == pointer, kept);
    }

    /// Only the length of a text decides whether it is redacted, and a redactor without patterns
    /// takes text of any length.
    #[rstest]
    #[case::at_the_limit(users_patterns_only(), 14, Some("id ****"))]
    #[case::past_the_limit(users_patterns_only(), 13, None)]
    #[case::without_patterns(
        Redactor::new(Vec::new(), BuiltinSecrets::Off),
        0,
        Some("id ACME-123456")
    )]
    fn text_past_the_limit_is_not_redacted(
        #[case] redactor: Redactor,
        #[case] limit: usize,
        #[case] expected: Option<&str>,
    ) {
        assert_eq!(redactor.redact_up_to("id ACME-123456", limit).as_deref(), expected);
    }

    /// A zero budget gives up before the first pattern runs, on short text as on long text.
    #[rstest]
    #[case::long_line(Redactor::default(), "atuin login ".repeat(87_381))]
    #[case::short_text(Redactor::default(), "short text".to_owned())]
    #[case::users_patterns_only(users_patterns_only(), "ACME-123456".to_owned())]
    fn redaction_past_its_budget_gives_up(#[case] redactor: Redactor, #[case] text: String) {
        assert!(redactor.redact_within(&text, Duration::ZERO).is_none());
    }

    /// Redaction that finishes within its budget returns the redacted text. A redactor without
    /// patterns never reads the clock, so it finishes even with a zero budget.
    #[rstest]
    #[case::users_patterns_only(
        users_patterns_only(),
        "id ACME-123456",
        Duration::from_secs(5),
        Cow::Owned("id ****".to_owned())
    )]
    #[case::clean(
        Redactor::default(),
        "nothing to see",
        Duration::from_secs(5),
        Cow::Borrowed("nothing to see")
    )]
    #[case::without_patterns(
        Redactor::new(Vec::new(), BuiltinSecrets::Off),
        "anything",
        Duration::ZERO,
        Cow::Borrowed("anything")
    )]
    fn redaction_within_its_budget_finishes(
        #[case] redactor: Redactor,
        #[case] text: &str,
        #[case] budget: Duration,
        #[case] expected: Cow<'_, str>,
    ) {
        assert_eq!(redactor.redact_within(text, budget), Some(expected));
    }

    /// The clock is read before every `DEADLINE_STRIDE`th pattern, starting with the first, so a
    /// deadline that has passed stops the pass at the first pattern or at the next stride.
    #[rstest]
    fn the_deadline_is_checked_once_per_stride() {
        let mut deadline = Deadline::new(Some(Instant::now()));
        assert!(matches!(deadline.check(), Err(TooSlow)));
        for _ in 1..DEADLINE_STRIDE {
            assert!(deadline.check().is_ok());
        }
        assert!(matches!(deadline.check(), Err(TooSlow)));
    }

    /// What a structural pattern finds that is plainly not a credential stays.
    #[rstest]
    #[case::reference("export GITHUB_TOKEN=$(gh auth token)")]
    #[case::braced("DB_PASSWORD=${DB_PASSWORD}")]
    #[case::actions("GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}")]
    #[case::stand_in(r#"{"password": "changeme"}"#)]
    #[case::masked("postgres://app:****@db/app")]
    #[case::masked_x("API_KEY=xxxxxxxx")]
    #[case::typed_field("    password: Option<String>,")]
    #[case::usage(r#"{"max_tokens": 4096, "input_tokens": 123456789}"#)]
    #[case::count("tokens: 1500")]
    #[case::prose("Set the token in your settings.")]
    #[case::password_flag_reference("docker login --password \"$REGISTRY_PASSWORD\" r.io")]
    #[case::password_from_stdin("docker login --password-stdin r.io")]
    #[case::password_flag_then_flag("mysql --password --host db")]
    #[case::password_flag_in_help("  -p, --password string   Password")]
    #[case::password_flag_in_click_help("  --password TEXT  The password")]
    #[case::password_flag_in_urfave_help("   --password value  the password")]
    #[case::passwd_flag_in_help("  --passwd FILE")]
    #[case::password_flag_in_prose("use the --password flag, or see the --password option.")]
    #[case::password_flag_listed("--password and --user")]
    #[case::password_flag_in_a_subject("fix(secrets): redact --password flags and more")]
    #[case::password_flag_reference_in_json_text(
        r#"{"cmd":"docker login --password \"$REGISTRY_PASSWORD\" r.io"}"#
    )]
    #[case::setting_concatenated(r#"password = prompt + "x""#)]
    #[case::setting_joined(r#"token = base + "/v1""#)]
    #[case::setting_in_prose(r#"secret: see "docs""#)]
    #[case::command_in_a_string(r#""VAULT_TOKEN=x vault status""#)]
    #[case::password_flag_then_or("mysql --password || true")]
    #[case::password_flag_then_redirect("mysql --password 2>&1 | tee log")]
    #[case::password_flag_substituted("docker login --password `cat pw` r.io")]
    #[case::password_flag_in_a_subshell("(mysql --password)")]
    #[case::added_field("+    token: String,")]
    #[case::short_lowercase_aws("aws configure get aws_secret_access_key --profile prod")]
    fn stand_ins_are_kept(#[case] input: &str) {
        assert_eq!(redact(input), input);
    }

    #[rstest]
    #[case::overlap_short_and_long(":AAKIAIOSFODNN7EXAMPLE", true)]
    #[case::overlap_same_length(concat!("dap", "ico-", "4pj8YwmQ1P8hhcyacWj8fByFWR92QCYX"), true)]
    #[case::overlap_xox_xai(
        concat!(
            "xox",
            "ai-",
            "VIJsOWIWe4FOyg0UBbhuou8lzOBndtt5tWl8x6f6NebeHzmXApp6JhkgwdQvfx7cuxEE6XbIJHc3Vfbh"
        ),
        true
    )]
    #[case::subsumed_anthropic_after_near_miss(
        &format!("pip install flask-restful && export K=sk-ant-api03-{}", "a".repeat(70)),
        true
    )]
    #[case::subsumed_openrouter_after_near_miss(
        &format!("pip install flask-restful && export K=sk-or-v1-{}", "a".repeat(64)),
        true
    )]
    #[case::subsumed_slack_after_xox_near_miss(
        &format!("xox_miss xoxb-17653672481-19874698323-{}", "a".repeat(24)),
        true
    )]
    #[case::mixed_case_ci_header("curl -H 'X-VaUlT-tOkEn: s.Kq3vX9ZbT2mLwR8yNc4pHd7J' :8200", true)]
    #[case::near_miss_flask("pip install flask-restful-swagger", false)]
    #[case::ordinary_command("git status", false)]
    fn prefilter_and_linear_paths_agree_on_edge_cases(#[case] input: &str, #[case] expected: bool) {
        let prefilter =
            LiteralPrefilter::new(SECRET_PATTERNS.iter().chain(vendors::VENDOR_PATTERNS));
        assert_eq!(contains_secret_linear(input), expected, "linear on {input:?}");
        assert_eq!(
            contains_secret_with_prefilter(&prefilter, input),
            expected,
            "prefilter on {input:?}"
        );
        assert_eq!(OLD.is_match(input), expected, "OLD on {input:?}");
    }

    #[rstest]
    #[case::overlap_vendor_needles(
        concat!("dap", "ico-", "4pj8YwmQ1P8hhcyacWj8fByFWR92QCYX"),
        "dap****"
    )]
    #[case::subsumed_vendor_after_near_miss(
        &format!("flask-restful sk-or-v1-{}", "a".repeat(64)),
        "flask-restful ****"
    )]
    #[case::subsumed_vendor_without_word_boundary(
        &format!("prefix_sk-or-v1-{}", "a".repeat(64)),
        "prefix_****"
    )]
    #[case::mixed_case_vendor_header(
        "curl -H 'X-VaUlT-tOkEn: s.Kq3vX9ZbT2mLwR8yNc4pHd7J' :8200",
        "curl -H 'X-VaUlT-tOkEn: ****' :8200"
    )]
    fn vendor_prefilter_redacts_overlaps_and_subsumed_matches(
        #[case] input: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(&*redact(input), expected);
    }
}
