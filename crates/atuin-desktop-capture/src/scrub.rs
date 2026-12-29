//! Removes the parts of captured metadata that commonly carry secrets.

use std::ops::Range;

use atuin_common::string::StrExt as _;

/// Reduces `url` to its scheme, host, and path.
///
/// Query strings, fragments, and user info often hold tokens. A `data:` URL holds the whole
/// document, so only its media type survives.
#[must_use]
pub fn scrub_url(mut url: String) -> String {
    if url.starts_with_ignoring_ascii_case("data:") {
        let end = url.find([',', ';']).unwrap_or(url.len());
        url.truncate(end);
        return url;
    }
    if let Some(end) = url.find(['?', '#']) {
        url.truncate(end);
    }
    if let Some(authority) = url.find("://").map(|i| i + 3) {
        let authority_end = url[authority..].find('/').map_or(url.len(), |i| authority + i);
        if let Some(at) = url[authority..authority_end].rfind('@') {
            url.replace_range(authority..=authority + at, "");
        }
    }
    url
}

/// Removes query strings, fragments, and `data:` payloads from the URL-like words of a window
/// title.
///
/// Browsers show the URL as the title while a page loads.
#[must_use]
pub fn scrub_title(title: String) -> String {
    let title_word_cut = |word: &str| {
        if word.starts_with_ignoring_ascii_case("data:") {
            return word.find([',', ';']);
        }
        word.find(['?', '#']).filter(|&start| word[start..].contains('='))
    };
    if !title.split(' ').any(|word| title_word_cut(word).is_some()) {
        return title;
    }
    let mut scrubbed = String::with_capacity(title.len());
    for (i, word) in title.split(' ').enumerate() {
        if i > 0 {
            scrubbed.push(' ');
        }
        scrubbed.push_str(&word[..title_word_cut(word).unwrap_or(word.len())]);
    }
    scrubbed
}

/// Whether a `data:` URL in text is enclosed in `<…>`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DataWrap {
    Plain,
    AngleBracketed,
}

/// Returns the byte offset inside `tail` where a `data:` URL's payload ends.
///
/// For an angle-bracketed URL such as `<data:text/html,<h1>secret</h1>>`, nested `<…>` pairs stay
/// inside the payload and scanning stops before the closing `>` that matches the opening `<`.
fn data_payload_end(tail: &str, wrap: DataWrap) -> usize {
    let mut angle_depth: usize = match wrap {
        DataWrap::Plain => 0,
        DataWrap::AngleBracketed => 1,
    };
    for (offset, ch) in tail.char_indices() {
        if ends_data_payload(ch) {
            return offset;
        }
        if wrap == DataWrap::AngleBracketed {
            match ch {
                '<' => angle_depth += 1,
                '>' => {
                    angle_depth -= 1;
                    if angle_depth == 0 {
                        return offset;
                    }
                }
                _ => {}
            }
        }
    }
    tail.len()
}

/// Removes the parameters, credentials, and `data:` payloads from the URLs that `text` mentions.
///
/// A page, a message, or a document can show a link that carries a token, such as a callback
/// URL with `#access_token=…`. A query or fragment without `=`, such as `#install`, stays.
#[must_use]
pub fn scrub_text_urls(text: String) -> String {
    if !may_hold_scrubbed_url(text.as_bytes()) {
        return text;
    }
    let mut scrubbed: Option<String> = None;
    let mut copied = 0;
    for word in words(&text) {
        if word.start < copied {
            continue;
        }
        let slice = &text[word.clone()];
        if !may_hold_scrubbed_url(slice.as_bytes()) {
            continue;
        }
        if let Some(cut) = data_url_cut(slice) {
            let remove_start = word.start + cut;
            let wrap = if word.start.checked_sub(1).is_some_and(|i| text.as_bytes()[i] == b'<') {
                DataWrap::AngleBracketed
            } else {
                DataWrap::Plain
            };
            let remove_end = remove_start + data_payload_end(&text[remove_start..], wrap);
            let out = scrubbed.get_or_insert_with(|| String::with_capacity(text.len()));
            out.push_str(&text[copied..remove_start]);
            copied = remove_end;
            continue;
        }
        for removal in url_removals(slice).into_iter().flatten() {
            let out = scrubbed.get_or_insert_with(|| String::with_capacity(text.len()));
            out.push_str(&text[copied..word.start + removal.start]);
            copied = word.start + removal.end;
        }
    }
    match scrubbed {
        Some(mut out) => {
            out.push_str(&text[copied..]);
            out
        }
        None => text,
    }
}

/// Whether `bytes` contains the bytes of any URL part that [`scrub_text_urls`] can remove: `@`
/// for credentials, `?` or `#` followed by `=` for parameters, or a `data:` scheme.
fn may_hold_scrubbed_url(bytes: &[u8]) -> bool {
    let mut has_param_start = false;
    for (i, &byte) in bytes.iter().enumerate() {
        match byte {
            b'@' => return true,
            b'?' | b'#' => has_param_start = true,
            b'=' if has_param_start => return true,
            b':' if i >= 4 && bytes[i - 4..i].eq_ignore_ascii_case(b"data") => return true,
            _ => {}
        }
    }
    false
}

/// Whether `c` ends a URL that text mentions: a blank, or a character that encloses a URL in
/// markup or prose.
///
/// Parentheses and brackets can belong to a URL, such as `https://en.wikipedia.org/wiki/Foo_(bar)`,
/// so [`url_end`] decides where they end one.
fn ends_url(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`' | '|')
}

/// Where the URL that starts at `start` inside `word` ends: at the first `)` or `]` that no
/// opener within the URL balances.
///
/// For example, the URL in `(see https://x.com/?a=b)` ends before the closing parenthesis, and
/// the URL `https://en.wikipedia.org/wiki/Foo_(bar)?t=1` ends at the end of the word.
fn url_end(word: &str, start: usize) -> usize {
    let mut parens: usize = 0;
    let mut brackets: usize = 0;
    for (offset, c) in word[start..].char_indices() {
        let depth = match c {
            '(' => &mut parens,
            '[' => &mut brackets,
            ')' => &mut parens,
            ']' => &mut brackets,
            _ => continue,
        };
        if matches!(c, '(' | '[') {
            *depth += 1;
        } else if *depth == 0 {
            return start + offset;
        } else {
            *depth -= 1;
        }
    }
    word.len()
}

/// Whether `c` ends a `data:` URL's payload. Angle brackets stay inside the payload because
/// `data:text/html,<h1>…</h1>` carries markup directly after its comma.
fn ends_data_payload(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '|' | '(' | ')' | '[' | ']')
}

/// Where a `data:` URL's payload starts inside `word`, if `word` holds one.
fn data_url_cut(word: &str) -> Option<usize> {
    let start = bare_url_start(word)?;
    if !word[start..].starts_with_ignoring_ascii_case("data:") {
        return None;
    }
    word[start..].find([',', ';']).map(|cut| start + cut)
}

/// The byte ranges of the runs of `text` between the characters that [`ends_url`] accepts.
fn words(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        while chars.next_if(|&(_, c)| ends_url(c)).is_some() {}
        let &(start, _) = chars.peek()?;
        let mut end = start;
        while let Some((at, c)) = chars.next_if(|&(_, c)| !ends_url(c)) {
            end = at + c.len_utf8();
        }
        Some(start..end)
    })
}

/// The byte ranges of `word` that hold a URL's credentials and its parameters, in order.
/// Both are `None` when `word` isn't a URL.
///
/// A relative URL that carries a URL, such as `/login?next=https://example.com/cb?code=1`, loses
/// all of its parameters.
fn url_removals(word: &str) -> [Option<Range<usize>>; 2] {
    let (credentials, path_start) = match url_host_start(word) {
        Some(host) => {
            let host_end = word[host..].find(['/', '?', '#']).map_or(word.len(), |end| host + end);
            let credentials = word[host..host_end].rfind('@').map(|at| host..host + at + 1);
            (credentials, host_end)
        }
        None if word.contains("://") => (None, bare_url_start(word).unwrap_or(0)),
        None => return [None, None],
    };
    let end = url_end(word, path_start);
    let parameters = word[path_start..end]
        .find(['?', '#'])
        .map(|start| path_start + start)
        .filter(|&start| word[start..end].contains('='))
        .map(|start| start..end);
    [credentials, parameters]
}

/// Where a bare URL or a `data:` URL can start inside `word`, skipping leading punctuation and
/// a prefix such as `url=` in `url=example.com/cb?t=1` or `[link](` in a Markdown link.
fn bare_url_start(word: &str) -> Option<usize> {
    let start = word.find(|c: char| c.is_ascii_alphanumeric())?;
    let prefix_end =
        word[start..].find(['/', '?', '#', ':', '@']).map_or(word.len(), |end| start + end);
    if let Some(prefix) = word[start..prefix_end].rfind(['=', '(', '[']) {
        let after_prefix = start + prefix + 1;
        return word[after_prefix..]
            .find(|c: char| c.is_ascii_alphanumeric())
            .map(|i| after_prefix + i);
    }
    Some(start)
}

/// What follows the authority of a bare-host URL candidate.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthorityContext {
    /// A path, query, or fragment follows the authority.
    WithSuffix,
    /// Nothing follows the authority, so both userinfo and a port are required to tell the URL
    /// apart from an email address.
    Standalone,
}

/// Where the authority of the URL in `word` starts, when `word` holds a URL.
///
/// A URL either has a scheme such as `https://`, or starts with a bare authority such as
/// `example.com`, `localhost:8080`, or `user:pw@example.com:8080` followed by a path, query, or
/// fragment. A standalone `userinfo@host:port` authority also counts.
fn url_host_start(word: &str) -> Option<usize> {
    if let Some(scheme_end) = word.find("://")
        && !word[..scheme_end].contains(['/', '?', '#'])
        && word[..scheme_end].ends_with(|c: char| c.is_ascii_alphanumeric())
    {
        return Some(scheme_end + 3);
    }
    let start = bare_url_start(word)?;
    match word[start..].find(['/', '?', '#']) {
        Some(end) => {
            is_authority(&word[start..start + end], AuthorityContext::WithSuffix).then_some(start)
        }
        None => is_authority(&word[start..], AuthorityContext::Standalone).then_some(start),
    }
}

/// Whether `authority` is a valid bare-host authority in `context`.
///
/// For example, `user:pw@example.com:8080` and `localhost:8080` are valid authorities.
fn is_authority(authority: &str, context: AuthorityContext) -> bool {
    let (has_userinfo, host_port) = match authority.rsplit_once('@') {
        Some((userinfo, rest)) => {
            if userinfo.is_empty() || userinfo.starts_with_ignoring_ascii_case("mailto:") {
                return false;
            }
            (true, rest)
        }
        None => (false, authority),
    };
    let (host, has_port) = match host_port.rsplit_once(':') {
        Some((host, port)) => {
            if port.is_empty() || port.parse::<u16>().is_err() {
                return false;
            }
            (host, true)
        }
        None => (host_port, false),
    };
    if context == AuthorityContext::Standalone && !(has_userinfo && has_port) {
        return false;
    }
    is_host_name(host) || (has_port && host.eq_ignore_ascii_case("localhost"))
}

/// Whether `host` reads as a host name: labels of letters, digits, and dashes, joined by dots,
/// that end in a top-level domain of letters.
fn is_host_name(host: &str) -> bool {
    let mut labels = host.split('.');
    let Some(top) = labels.next_back() else {
        return false;
    };
    host.contains('.')
        && top.len() >= 2
        && top.bytes().all(|b| b.is_ascii_alphabetic())
        && labels.all(|label| {
            !label.is_empty() && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// The text that replaces a one-time code.
pub const ONE_TIME_CODE: &str = "[one-time code]";

/// The words that mark a nearby number as a one-time code.
const CODE_WORDS: [&str; 10] = [
    "code",
    "otp",
    "passcode",
    "verification",
    "verify",
    "pin",
    "one-time",
    "2fa",
    "login",
    "security",
];

/// Returns the entries of [`CODE_WORDS`] whose first byte matches `first` ignoring ASCII case.
const fn code_words_starting_with(first: u8) -> &'static [&'static str] {
    match first.to_ascii_lowercase() {
        b'c' => &["code"],
        b'o' => &["otp", "one-time"],
        b'p' => &["passcode", "pin"],
        b'v' => &["verification", "verify"],
        b'2' => &["2fa"],
        b'l' => &["login"],
        b's' => &["security"],
        _ => &[],
    }
}

/// The number of characters on each side of a number in which a code word counts.
const CODE_WORD_REACH: usize = 40;

/// How many times [`scrub_one_time_codes`] reads a text at most.
///
/// Ordinary text settles after two passes. The limit keeps the work linear for a page that is
/// crafted so that each pass reveals only one more code.
const MAX_CODE_PASSES: usize = 16;

/// Replaces the one-time login codes in `text` with [`ONE_TIME_CODE`].
///
/// A code is a run of 4 to 8 digits that a code word such as "verification" or "login"
/// accompanies. A number that reads as a year or as a reference such as "#4711" needs the code
/// word right before it, or "is your" and a code word after it. Messages, notifications, and
/// mail carry such codes, and they must not leave capture.
#[must_use]
pub fn scrub_one_time_codes(mut text: String) -> String {
    // Replacing a code can reveal another one: in "482913PIN", "PIN" becomes a word of its own
    // only once the digits before it are gone.
    for _ in 0..MAX_CODE_PASSES {
        let Some(scrubbed) = replace_codes(&text) else {
            break;
        };
        text = scrubbed;
    }
    text
}

/// Replaces the codes that are recognizable in `text` as it stands. `None` when there are none.
fn replace_codes(text: &str) -> Option<String> {
    let mut scrubbed: Option<String> = None;
    let mut copied = 0;
    let mut at = 0;
    while at < text.len() {
        if !text.as_bytes()[at].is_ascii_digit() {
            at += 1;
            continue;
        }
        let Scan { code, next } = scan_number(text, at);
        at = next;
        let Some(code) = code.filter(|code| has_code_word(text, code)) else {
            continue;
        };
        let scrubbed = scrubbed.get_or_insert_with(|| String::with_capacity(text.len()));
        scrubbed.push_str(&text[copied..code.start]);
        scrubbed.push_str(ONE_TIME_CODE);
        copied = code.end;
    }
    let mut scrubbed = scrubbed?;
    scrubbed.push_str(&text[copied..]);
    Some(scrubbed)
}

/// The byte range of a code candidate, including its letter prefix.
#[derive(Clone, Copy)]
struct Span {
    start: usize,
    digits_start: usize,
    end: usize,
}

/// The outcome of reading one number.
struct Scan {
    code: Option<Span>,
    /// The offset after the number.
    next: usize,
}

/// Reads the number that starts with the digit at `at`.
///
/// Returns the code, if the number is one, and the offset after the number.
fn scan_number(text: &str, at: usize) -> Scan {
    let bytes = text.as_bytes();
    let Some(start) = code_start(bytes, at) else {
        return Scan {
            code: None,
            next: digits_end(bytes, at),
        };
    };
    let digits = digit_groups(bytes, at);
    let code = ((4..=8).contains(&digits.count)
        && !chains_on(bytes, &digits)
        && !bytes.get(digits.end).is_some_and(u8::is_ascii_lowercase))
    .then_some(Span {
        start,
        digits_start: at,
        end: digits.end,
    });
    Scan {
        code,
        next: digits.end,
    }
}

/// The digits of a number: one group, or two that a blank or a hyphen splits.
struct Digits {
    /// The offset after the last digit.
    end: usize,
    /// How many digits the number has.
    count: usize,
    groups: Groups,
}

/// What splits the two groups of a split code.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Separator {
    Space,
    Hyphen,
}

/// How many groups the digits of a number form.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Groups {
    One,
    /// A blank or a hyphen splits the digits into two groups.
    Two(Separator),
}

/// Returns the offset right after the run of ASCII digits starting at `from`.
fn digits_end(bytes: &[u8], from: usize) -> usize {
    bytes[from..].iter().position(|b| !b.is_ascii_digit()).map_or(bytes.len(), |n| from + n)
}

/// Whether the digit run starting at `start` after `sep` belongs to a separate timestamp, date,
/// decimal, comma-formatted number, or unit-suffixed quantity rather than continuing a split code.
fn token_belongs_elsewhere(bytes: &[u8], start: usize, sep: Separator) -> bool {
    let end = digits_end(bytes, start);
    bytes.get(end).is_some_and(|&next| {
        let followed_by_digit = bytes.get(end + 1).is_some_and(u8::is_ascii_digit);
        match sep {
            Separator::Hyphen => matches!(next, b'.' | b',' | b':') && followed_by_digit,
            Separator::Space => {
                (matches!(next, b'.' | b',' | b':' | b'-') && followed_by_digit)
                    || next.is_ascii_alphabetic()
            }
        }
    })
}

/// Reads the digits from `at`, with a second group when the two groups hold 8 digits at most
/// and the second group isn't itself the start of a separate timestamp, date, decimal,
/// comma-formatted number, or unit-suffixed quantity.
fn digit_groups(bytes: &[u8], at: usize) -> Digits {
    let first_end = digits_end(bytes, at);
    let first = Digits {
        end: first_end,
        count: first_end - at,
        groups: Groups::One,
    };
    let sep = match bytes.get(first_end) {
        Some(b' ') => Separator::Space,
        Some(b'-') => Separator::Hyphen,
        _ => return first,
    };
    if !bytes.get(first_end + 1).is_some_and(u8::is_ascii_digit) {
        return first;
    }
    let second_end = digits_end(bytes, first_end + 1);
    let count = first.count + (second_end - first_end - 1);
    if count > 8 || token_belongs_elsewhere(bytes, first_end + 1, sep) {
        return first;
    }
    Digits {
        end: second_end,
        count,
        groups: Groups::Two(sep),
    }
}

/// Where a code that has its digits at `at` starts, with the letter prefix that a hyphen
/// joins to it. `None` when the digits continue a word or a larger number.
fn code_start(bytes: &[u8], at: usize) -> Option<usize> {
    let Some(&before) = at.checked_sub(1).and_then(|before| bytes.get(before)) else {
        return Some(at);
    };
    if before.is_ascii_alphabetic() {
        return None;
    }
    if matches!(before, b'.' | b',' | b':' | b'-') && at > 1 && bytes[at - 2].is_ascii_digit() {
        return None;
    }
    if before == b'-' {
        let letters = bytes[..at - 1].iter().rev().take_while(|b| b.is_ascii_alphabetic());
        let prefix = letters.count();
        if prefix > 0 && (prefix == at - 1 || !bytes[at - 2 - prefix].is_ascii_alphanumeric()) {
            return Some(at - 1 - prefix);
        }
    }
    Some(at)
}

/// Whether the number of `digits` goes on as part of a larger one.
///
/// A standalone or hyphen-split number chains on `.,:-`. A space-split number also chains on a
/// following space-separated plain digit group, and allows a following timestamp, date, decimal,
/// comma-formatted number, or unit-suffixed quantity.
fn chains_on(bytes: &[u8], digits: &Digits) -> bool {
    let Some(&sep) = bytes.get(digits.end) else {
        return false;
    };
    if !bytes.get(digits.end + 1).is_some_and(u8::is_ascii_digit) {
        return false;
    }
    match digits.groups {
        Groups::One | Groups::Two(Separator::Hyphen) => matches!(sep, b'.' | b',' | b':' | b'-'),
        Groups::Two(Separator::Space) => match sep {
            b'.' | b',' | b':' | b'-' => true,
            b' ' => !token_belongs_elsewhere(bytes, digits.end + 1, Separator::Space),
            _ => false,
        },
    }
}

/// Whether a code word occurs near `code`, or in its letter prefix.
fn has_code_word(text: &str, code: &Span) -> bool {
    let Span {
        start,
        digits_start,
        end,
    } = *code;
    if reads_as_year_or_reference(text, code) {
        if ends_with_code_word(&text[..digits_start]) {
            return true;
        }
        if !text[end..].starts_with_ignoring_ascii_case(" is your ") {
            return false;
        }
        let after_end = chars_after(text, end, CODE_WORD_REACH);
        return contains_code_word(text, end..after_end);
    }
    let before_start = chars_before(text, start, CODE_WORD_REACH);
    if contains_code_word(text, before_start..digits_start) {
        return true;
    }
    let after_end = chars_after(text, end, CODE_WORD_REACH);
    contains_code_word(text, end..after_end)
}

/// The byte offset `chars` characters before `start` in `text`, or `0` when fewer precede it.
fn chars_before(text: &str, start: usize, chars: usize) -> usize {
    text[..start].char_indices().rev().nth(chars - 1).map_or(0, |(offset, _)| offset)
}

/// The byte offset `chars` characters after `end` in `text`, or `text.len()` when fewer follow.
fn chars_after(text: &str, end: usize, chars: usize) -> usize {
    text[end..].char_indices().nth(chars).map_or(text.len(), |(offset, _)| end + offset)
}

/// Whether the number of `code` reads as a year, such as "2019", or as a reference, such as
/// "#4711".
///
/// Pages and documents are full of years and references near words such as "code" or "login",
/// so these numbers count as codes only when a code word stands right next to them.
fn reads_as_year_or_reference(text: &str, code: &Span) -> bool {
    let Span {
        start,
        digits_start,
        end,
    } = *code;
    if start != digits_start {
        return false;
    }
    let digits = &text[digits_start..end];
    let year = digits.len() == 4 && digits.parse().is_ok_and(|n: u16| (1900..=2099).contains(&n));
    year || text[..start].ends_with('#')
}

/// Whether `text` ends with a code word, apart from blanks, a colon, a hyphen, a `#`, an `=`,
/// or the word "is". For example, "Your PIN is " and "Login code: " end with code words.
fn ends_with_code_word(text: &str) -> bool {
    let separators: &[char] = &[' ', ':', '-', '#', '='];
    let mut text = text.trim_end_matches(separators);
    if let Some(rest) = text.strip_suffix_ignoring_ascii_case(" is") {
        text = rest.trim_end_matches(separators);
    }
    let bytes = text.as_bytes();
    CODE_WORDS.iter().any(|word| {
        [word.len(), word.len() + 1]
            .into_iter()
            .filter_map(|len| bytes.len().checked_sub(len))
            .any(|start| code_word_at(bytes, start, word) == Some(bytes.len()))
    })
}

/// Whether a code word occurs within `window` of `text` as a word of its own, ignoring case.
fn contains_code_word(text: &str, window: Range<usize>) -> bool {
    let bytes = text.as_bytes();
    for at in window.clone() {
        let words = code_words_starting_with(bytes[at]);
        if words.is_empty() {
            continue;
        }
        if at.checked_sub(1).is_some_and(|before| bytes[before].is_ascii_alphanumeric()) {
            continue;
        }
        if words
            .iter()
            .any(|word| code_word_at_boundary(bytes, at, word).is_some_and(|end| end <= window.end))
        {
            return true;
        }
    }
    false
}

/// Where the code word `word` ends when it starts at `at` in `bytes`, ignoring case.
///
/// The code word may take a plural "s", as in "codes". It counts only as a whole word, and
/// "code" doesn't count after a word of [`CODE_QUALIFIERS`].
fn code_word_at(bytes: &[u8], at: usize, word: &str) -> Option<usize> {
    if at.checked_sub(1).is_some_and(|before| bytes[before].is_ascii_alphanumeric()) {
        return None;
    }
    code_word_at_boundary(bytes, at, word)
}

/// Like [`code_word_at`], when the caller has already verified that `at` does not follow an
/// ASCII alphanumeric byte.
fn code_word_at_boundary(bytes: &[u8], at: usize, word: &str) -> Option<usize> {
    let candidate = bytes.get(at..at + word.len())?;
    if !candidate.eq_ignore_ascii_case(word.as_bytes()) {
        return None;
    }
    let is_word_byte = |offset: usize| bytes.get(offset).is_some_and(u8::is_ascii_alphanumeric);
    let mut end = at + word.len();
    if matches!(bytes.get(end), Some(b's' | b'S')) && !is_word_byte(end + 1) {
        end += 1;
    }
    if is_word_byte(end) || is_placeholder_word(bytes, at, word) {
        return None;
    }
    if word == "code" && is_qualified(&bytes[..at]) {
        return None;
    }
    Some(end)
}

/// Whether `word` at `at` sits inside [`ONE_TIME_CODE`], so an already scrubbed placeholder does
/// not turn an unrelated nearby number into a code on a second pass.
fn is_placeholder_word(bytes: &[u8], at: usize, word: &str) -> bool {
    let placeholder = ONE_TIME_CODE.as_bytes();
    match word {
        "one-time" => {
            at.checked_sub(1).is_some_and(|start| bytes[start..].starts_with(placeholder))
        }
        "code" => at.checked_sub(10).is_some_and(|start| bytes[start..].starts_with(placeholder)),
        _ => false,
    }
}

/// The words that make a following "code" name something other than a one-time code. For
/// example, "ZIP code 10005" and "exit code 1234" don't hold one-time codes.
const CODE_QUALIFIERS: [&str; 9] =
    ["area", "country", "error", "exit", "post", "postal", "source", "status", "zip"];

/// Whether `before` ends with one of the [`CODE_QUALIFIERS`], apart from blanks and hyphens.
fn is_qualified(before: &[u8]) -> bool {
    let before = before.trim_ascii_end();
    let before = before.strip_suffix(b"-").unwrap_or(before);
    let letters = before.iter().rev().take_while(|b| b.is_ascii_alphabetic()).count();
    let last_word = &before[before.len() - letters..];
    CODE_QUALIFIERS.iter().any(|qualifier| last_word.eq_ignore_ascii_case(qualifier.as_bytes()))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn code_word_dispatch_covers_every_code_word() {
        for word in CODE_WORDS {
            let candidates = code_words_starting_with(word.as_bytes()[0]);
            assert!(candidates.contains(&word), "{word} missing from dispatch");
        }
    }

    #[rstest]
    #[case::plain("https://example.com/a/b", "https://example.com/a/b")]
    #[case::query("https://example.com/a?token=hunter2", "https://example.com/a")]
    #[case::fragment("https://example.com/a#access_token=x", "https://example.com/a")]
    #[case::query_and_fragment("https://example.com/?a=1#b", "https://example.com/")]
    #[case::user_info("https://user:pw@example.com/a", "https://example.com/a")]
    #[case::at_in_path("https://example.com/@user/repo", "https://example.com/@user/repo")]
    #[case::file("file:///home/u/ci.html?token=x", "file:///home/u/ci.html")]
    #[case::data("data:text/html,<h1>secret</h1>", "data:text/html")]
    #[case::data_with_encoding("data:text/html;base64,c2VjcmV0", "data:text/html")]
    #[case::uppercase_data("DATA:text/html,<h1>secret</h1>", "DATA:text/html")]
    #[case::mixed_case_data("Data:text/plain;base64,c2VjcmV0", "Data:text/plain")]
    #[case::no_scheme("about:blank", "about:blank")]
    fn scrubs_urls(#[case] url: &str, #[case] expected: &str) {
        assert_eq!(scrub_url(url.to_owned()), expected);
    }

    #[rstest]
    #[case::plain("CI run #4711 – failed - Chromium", "CI run #4711 – failed - Chromium")]
    #[case::question("What is Rust? - Search", "What is Rust? - Search")]
    #[case::query("ci.html?token=hunter2 - Chromium", "ci.html - Chromium")]
    #[case::fragment("example.com/cb#access_token=abc - Firefox", "example.com/cb - Firefox")]
    #[case::two_words("a?x=1 b?y=2", "a b")]
    #[case::data("data:text/html,<h1>secret</h1> - Chromium", "data:text/html - Chromium")]
    #[case::uppercase_data("DATA:text/html;base64,c2VjcmV0 - Firefox", "DATA:text/html - Firefox")]
    fn scrubs_titles(#[case] title: &str, #[case] expected: &str) {
        assert_eq!(scrub_title(title.to_owned()), expected);
    }

    #[rstest]
    #[case::query(
        "see https://example.com/cb?token=abc for details",
        "see https://example.com/cb for details"
    )]
    #[case::fragment("https://x.io/cb#access_token=abc", "https://x.io/cb")]
    #[case::anchor("https://docs.rs/serde#derive", "https://docs.rs/serde#derive")]
    #[case::search_without_value("https://example.com/a?print", "https://example.com/a?print")]
    #[case::credentials("https://user:pw@example.com/a", "https://example.com/a")]
    #[case::credentials_and_query("ftp://u:p@h.example/f?k=v", "ftp://h.example/f")]
    #[case::at_in_path("https://example.com/@user/repo", "https://example.com/@user/repo")]
    #[case::bare_host("open example.com/cb?token=x now", "open example.com/cb now")]
    #[case::bare_host_with_port(
        "open example.com:8080/cb?token=x now",
        "open example.com:8080/cb now"
    )]
    #[case::bare_host_with_userinfo("curl user:pw@example.com/cb?token=x", "curl example.com/cb")]
    #[case::bare_host_with_userinfo_and_port(
        "connect user:pw@example.com:5432 today",
        "connect example.com:5432 today"
    )]
    #[case::localhost_with_port("open localhost:8080/cb?token=x now", "open localhost:8080/cb now")]
    #[case::localhost_with_userinfo_and_port(
        "connect user:pw@localhost:5432/db?ssl=1",
        "connect localhost:5432/db"
    )]
    #[case::www("www.example.com?ref=mail", "www.example.com")]
    #[case::in_parentheses("(https://example.com/a?t=1)", "(https://example.com/a)")]
    #[case::in_brackets("[https://example.com/a?t=1]", "[https://example.com/a]")]
    #[case::markdown_link(
        "[sign in](https://example.com/a?t=1)",
        "[sign in](https://example.com/a)"
    )]
    #[case::markdown_link_to_bare_host("[sign in](example.com/a?t=1)", "[sign in](example.com/a)")]
    #[case::parenthesized_prose("(see https://x.com/?a=b)", "(see https://x.com/)")]
    #[case::parentheses_in_path(
        "https://en.wikipedia.org/wiki/Foo_(bar)?access_token=abc",
        "https://en.wikipedia.org/wiki/Foo_(bar)"
    )]
    #[case::parentheses_in_path_in_parentheses(
        "(https://en.wikipedia.org/wiki/Foo_(bar)?access_token=abc)",
        "(https://en.wikipedia.org/wiki/Foo_(bar))"
    )]
    #[case::brackets_in_query("https://example.com/a?ids[0]=1&token=abc", "https://example.com/a")]
    #[case::relative_url_carrying_a_url("/login?next=https://foo.com/cb?code=123", "/login")]
    #[case::relative_url_carrying_a_url_in_parentheses(
        "(/login?next=https://foo.com/cb?code=123)",
        "(/login)"
    )]
    #[case::key_equals_bare_url("redirect=example.com/cb?token=x", "redirect=example.com/cb")]
    #[case::key_equals_schemed_url(
        "url=https://example.com/cb?token=x",
        "url=https://example.com/cb"
    )]
    #[case::bare_host_with_nested_scheme(
        "example.com/cb?token=secret&next=https://app.example/home",
        "example.com/cb"
    )]
    #[case::bare_host_userinfo_with_nested_scheme(
        "user:pw@example.com/cb?next=https://app.example",
        "example.com/cb"
    )]
    #[case::bare_host_with_scheme_marker_in_query(
        "example.com/cb?token=secret&x=://foo",
        "example.com/cb"
    )]
    #[case::data_url("see data:text/html,<h1>secret</h1> here", "see data:text/html here")]
    #[case::data_url_in_attr(
        "<a href=\"data:text/html,<h1>secret</h1>\">",
        "<a href=\"data:text/html\">"
    )]
    #[case::data_url_angle_wrapped("<data:text/html,secret>", "<data:text/html>")]
    #[case::data_url_angle_wrapped_html("<data:text/html,<h1>secret</h1>>", "<data:text/html>")]
    #[case::data_url_angle_wrapped_followed_by_markup(
        "<data:text/html,secret><b>next</b>",
        "<data:text/html><b>next</b>"
    )]
    #[case::data_url_angle_wrapped_html_followed_by_markup(
        "<data:text/html,<h1>secret</h1>><p>after</p>",
        "<data:text/html><p>after</p>"
    )]
    #[case::uppercase_data_url("src=DATA:text/html;base64,c2VjcmV0", "src=DATA:text/html")]
    #[case::in_markup("<a href=\"https://e.com/?t=1\">", "<a href=\"https://e.com/\">")]
    #[case::two_urls(
        "https://a.com/?x=1 and https://b.org/#y=2",
        "https://a.com/ and https://b.org/"
    )]
    #[case::code("if (a?b=c) { x?.y == 1 }", "if (a?b=c) { x?.y == 1 }")]
    #[case::prose("What is this? token=x", "What is this? token=x")]
    #[case::version("v1.2/x?y=1", "v1.2/x?y=1")]
    #[case::email("mail alice@example.com today", "mail alice@example.com today")]
    #[case::mailto("mailto:alice@example.com?subject=hi", "mailto:alice@example.com?subject=hi")]
    #[case::unicode(
        "ドキュメント https://例.jp/a?t=1 終わり",
        "ドキュメント https://例.jp/a 終わり"
    )]
    #[case::empty("", "")]
    fn scrubs_urls_in_text(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(scrub_text_urls(text.to_owned()), expected);
    }

    proptest! {
        /// A scrubbed text is scrubbed again to itself, and a text without the pre-check markers
        /// stays as it is.
        #[rstest]
        fn scrubbing_text_urls_is_idempotent(text in "[a-zA-Z0-9.:/?#=@,;<> ()\\[\\]é-]{0,40}") {
            let once = scrub_text_urls(text.clone());
            if !may_hold_scrubbed_url(text.as_bytes()) {
                prop_assert_eq!(&once, &text);
            }
            prop_assert_eq!(scrub_text_urls(once.clone()), once);
        }

        #[rstest]
        fn scrubbing_urls_is_idempotent(url in "[a-zA-Z0-9.:/?#=@,;é-]{0,40}") {
            let once = scrub_url(url);
            prop_assert_eq!(scrub_url(once.clone()), once);
        }

        #[rstest]
        fn scrubbing_titles_is_idempotent(title in "[a-zA-Z0-9.:/?#=@,; é-]{0,40}") {
            let once = scrub_title(title);
            prop_assert_eq!(scrub_title(once.clone()), once);
        }

        #[rstest]
        fn scrubbing_one_time_codes_is_idempotent_and_utf8_safe(
            parts in prop::collection::vec(
                prop_oneof![
                    Just("code".to_owned()),
                    Just("PIN".to_owned()),
                    Just("login".to_owned()),
                    Just("is your".to_owned()),
                    Just("G-482913".to_owned()),
                    "[0-9]{1,9}",
                    "[a-zA-Zé]{1,6}",
                    "[ .,:;#-]{1,3}",
                ],
                0..10,
            ),
        ) {
            let text: String = parts.concat();
            let once = scrub_one_time_codes(text.clone());
            if !text.bytes().any(|b| b.is_ascii_digit()) {
                prop_assert_eq!(&once, &text);
            }
            prop_assert_eq!(scrub_one_time_codes(once.clone()), once);
        }
    }

    #[rstest]
    #[case::verification(
        "Your verification code is 482913",
        "Your verification code is [one-time code]"
    )]
    #[case::prefix(
        "G-482913 is your Google verification code",
        "[one-time code] is your Google verification code"
    )]
    #[case::split_by_space("Your code: 123 456", "Your code: [one-time code]")]
    #[case::split_by_dash(
        "Use 8842-1190 to log in. Login code expires soon",
        "Use [one-time code] to log in. Login code expires soon"
    )]
    #[case::split_by_dash_followed_by_number(
        "Your login code is 482-913 10 minutes",
        "Your login code is [one-time code] 10 minutes"
    )]
    #[case::code_followed_by_timestamp(
        "Your login code is 482913 12:30",
        "Your login code is [one-time code] 12:30"
    )]
    #[case::pin_followed_by_date(
        "Your PIN is 4829 11-30-2026",
        "Your PIN is [one-time code] 11-30-2026"
    )]
    #[case::pin_followed_by_short_date(
        "Your PIN is 4829 11-30",
        "Your PIN is [one-time code] [one-time code]"
    )]
    #[case::code_followed_by_comma_number("Code 482913 1,000", "Code [one-time code] 1,000")]
    #[case::code_followed_by_decimal("Your code is 482913 2.5", "Your code is [one-time code] 2.5")]
    #[case::code_followed_by_duration(
        "Your code is 482913 5ms",
        "Your code is [one-time code] 5ms"
    )]
    #[case::hyphenated_date_not_split("Order 4829-11-30 code", "Order 4829-11-30 code")]
    #[case::phone_number_not_scrubbed(
        "Call 555-123-4567 for login help",
        "Call 555-123-4567 for login help"
    )]
    #[case::hyphenated_trailing_four_digits("Order 11-30-4829 code", "Order 11-30-4829 code")]
    #[case::date_followed_by_code(
        "Your login code is 2026-11-30 482913",
        "Your login code is 2026-11-30 [one-time code]"
    )]
    #[case::long_hyphenated_order_id("Order 12345-6789 login", "Order 12345-6789 login")]
    #[case::space_split_code_before_timestamp(
        "Your login code is 123 456 12:30",
        "Your login code is [one-time code] 12:30"
    )]
    #[case::space_split_code_before_unit(
        "Your login code is 123 456 5m",
        "Your login code is [one-time code] 5m"
    )]
    #[case::three_space_groups_not_scrubbed(
        "Your login code is 123 456 789",
        "Your login code is 123 456 789"
    )]
    #[case::digits_followed_by_letter_commit("commit 482913a in login", "commit 482913a in login")]
    #[case::digits_followed_by_unit("verification took 1234ms", "verification took 1234ms")]
    #[case::digits_followed_by_a_sentence(
        "Your code is 482913Do not share it",
        "Your code is [one-time code]Do not share it"
    )]
    #[case::no_code_word("Meeting at 1430 in room 4021", "Meeting at 1430 in room 4021")]
    #[case::decimal("Order total 1299.00, code word: none", "Order total 1299.00, code word: none")]
    #[case::too_long("Build 20261114 finished", "Build 20261114 finished")]
    #[case::time("Your PIN is 12:30", "Your PIN is 12:30")]
    #[case::number_after_space(
        "Your code is 482913 7731",
        "Your code is [one-time code] [one-time code]"
    )]
    #[case::year_after_a_code("Your code is 482913 2026", "Your code is [one-time code] 2026")]
    #[case::year_near_a_code_word("Rust code shipped in 2016", "Rust code shipped in 2016")]
    #[case::year_right_after_a_code_word("Your Uber code: 2019", "Your Uber code: [one-time code]")]
    #[case::year_after_is("Your PIN is 1987", "Your PIN is [one-time code]")]
    #[case::year_before_is_your(
        "2019 is your Instagram code",
        "[one-time code] is your Instagram code"
    )]
    #[case::reference("Fix the login form (#4711)", "Fix the login form (#4711)")]
    #[case::reference_after_a_code_word("Use code #4711", "Use code #[one-time code]")]
    #[case::whole_words_only(
        "Codex rows in the codebase 482913",
        "Codex rows in the codebase 482913"
    )]
    #[case::zip_code("ZIP Code 10005, near the ZIP code", "ZIP Code 10005, near the ZIP code")]
    #[case::exit_code("Exited with exit-code 1234", "Exited with exit-code 1234")]
    #[case::number_after_dash("Code 482913 100 attempts", "Code [one-time code] 100 attempts")]
    #[case::plural("Backup codes: 12345678", "Backup codes: [one-time code]")]
    #[case::plural_abbreviation("OTPs 482913", "OTPs [one-time code]")]
    #[case::prefix_is_the_code_word("OTP-482913", "[one-time code]")]
    #[case::two_codes(
        "Code 111111, then code 222222",
        "Code [one-time code], then code [one-time code]"
    )]
    #[case::adjacent_codes(
        "codeéloginis yourG-482913PIN,,#G-482913G-482913",
        "codeéloginis [one-time code]PIN,,#[one-time code][one-time code]"
    )]
    #[case::code_word_within_reach_after_a_long_prefix(
        "code 771204 abcdefghijklmnopqrstuvwxyz-482913 5512",
        "code [one-time code] [one-time code] [one-time code]"
    )]
    #[case::at_start_and_end("123456 code 654321", "[one-time code] code [one-time code]")]
    #[case::mixed_case("YOUR VeRiFiCaTiOn is 482913", "YOUR VeRiFiCaTiOn is [one-time code]")]
    #[case::nine_digits("Your code is 123456789", "Your code is 123456789")]
    #[case::multibyte("Ünï code → 482913 ✓ fertig", "Ünï code → [one-time code] ✓ fertig")]
    #[case::word_40_before(
        "code___________________________________ 482913",
        "code___________________________________ [one-time code]"
    )]
    #[case::word_41_before(
        "code____________________________________ 482913",
        "code____________________________________ 482913"
    )]
    #[case::multibyte_window(
        "codeééééééééééééééééééééééééééééééééééé 482913",
        "codeééééééééééééééééééééééééééééééééééé [one-time code]"
    )]
    #[case::word_40_after(
        "482913 ___________________________________code",
        "[one-time code] ___________________________________code"
    )]
    #[case::word_41_after(
        "482913 ____________________________________code",
        "482913 ____________________________________code"
    )]
    fn one_time_codes(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(scrub_one_time_codes(text.to_owned()), expected);
    }

    #[rstest]
    fn text_without_codes_keeps_its_buffer() {
        let text = String::from("Your code is ready");
        let pointer = text.as_ptr();
        let scrubbed = scrub_one_time_codes(text);
        assert_eq!(scrubbed.as_ptr(), pointer);
    }
}
