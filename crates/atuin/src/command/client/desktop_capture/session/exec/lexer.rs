//! Byte-level shell lexer handling quotes, parameter expansions, command substitutions,
//! arithmetic, arrays, redirections, and here-documents.

use super::scanner::{Reading, Scanner};

/// A piece of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Token<'a> {
    Word(&'a [u8]),
    /// `;`, `&`, `|`, `&&`, `||`, `;;`, or the like.
    ///
    /// `continues` is true for the ones after which a statement goes on in the next line, and
    /// `ends_case_arm` for the ones that end the commands of a pattern of `case`, such as `;;`.
    Separator {
        continues: bool,
        ends_case_arm: bool,
    },
    Open,
    Close,
    /// A redirection with its target, such as `2>&1` or `<<EOF`.
    Redirect,
    Comment,
    /// The end of a line, and where the next line that holds code starts, after the bodies of
    /// here-documents.
    Newline {
        next_line: usize,
    },
}

/// A here-document whose body comes after the current line.
struct HereDocument {
    delimiter: Vec<u8>,
    tabs: Tabs,
}

/// What a here-document does with the leading tabs of its body's lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tabs {
    Kept,
    /// The lines lose their leading tabs, as with `<<-`.
    Stripped,
}

/// Splits a file into tokens.
pub(super) struct Lexer<'a> {
    text: &'a [u8],
    pub(super) at: usize,
    here_documents: Vec<HereDocument>,
    /// Where the last `(` that the lexer split off ends.
    open_end: Option<usize>,
    /// Whether the scans of the words, and of the command substitutions in them, explain what
    /// they met.
    reading: Reading,
}

impl<'a> Lexer<'a> {
    /// Splits `text` into tokens from the offset `at` on.
    pub(super) const fn new(text: &'a [u8], at: usize) -> Self {
        Self {
            text,
            at,
            here_documents: Vec::new(),
            open_end: None,
            reading: Reading::Followed,
        }
    }

    /// Whether the lexer encountered an unclosed or ambiguous construct, including a pending
    /// here-document whose body never started.
    pub(super) fn is_doubtful(&self) -> bool {
        self.reading == Reading::Doubtful || !self.here_documents.is_empty()
    }

    pub(super) fn next_token(&mut self) -> Option<Token<'a>> {
        let text = self.text;
        loop {
            match text.get(self.at)? {
                b' ' | b'\t' | b'\r' => self.at += 1,
                b'\\' if text.get(self.at + 1) == Some(&b'\n') => self.at += 2,
                _ => break,
            }
        }
        let start = self.at;
        let rest = &text[start..];
        let token = match rest[0] {
            b'\n' => {
                self.at += 1;
                self.skip_here_documents();
                Token::Newline { next_line: self.at }
            }
            b'#' => {
                // Zsh reads the `(#i)` of a word as glob flags where Bash reads a comment.
                if self.open_end == Some(start) {
                    self.reading = Reading::Doubtful;
                }
                self.at += rest.iter().position(|&byte| byte == b'\n').unwrap_or(rest.len());
                Token::Comment
            }
            b'&' if rest.get(1) == Some(&b'>') => self.redirect(),
            b'<' | b'>' => self.redirect(),
            b';' | b'&' | b'|' => {
                let length =
                    rest.iter().take_while(|byte| matches!(byte, b';' | b'&' | b'|')).count();
                self.at += length;
                let separator = &rest[..length];
                Token::Separator {
                    continues: matches!(separator, b"&&" | b"||" | b"|" | b"|&"),
                    ends_case_arm: matches!(separator, b";;" | b";&" | b";;&" | b";|"),
                }
            }
            b'(' if rest.starts_with(b"((") => {
                self.at = arithmetic_end(text, start, &mut self.reading);
                Token::Word(&text[start..self.at])
            }
            b'(' => {
                self.at += 1;
                self.open_end = Some(self.at);
                Token::Open
            }
            b')' => {
                self.at += 1;
                Token::Close
            }
            _ => {
                self.at = word_end(text, start, &mut self.reading);
                let word = &text[start..self.at];
                // A number, or a name in braces, right before `<` or `>` is the descriptor of a
                // redirection, as in `2>&1` and `{fd}>log`.
                let named = word
                    .strip_prefix(b"{")
                    .and_then(|word| word.strip_suffix(b"}"))
                    .is_some_and(|name| !name.is_empty() && is_name(name));
                let descriptor = (word.iter().all(u8::is_ascii_digit) || named)
                    && matches!(text.get(self.at), Some(b'<' | b'>'));
                if descriptor {
                    self.redirect()
                } else {
                    Token::Word(word)
                }
            }
        };
        Some(token)
    }

    /// Reads the redirection operator at the current offset, and its target.
    fn redirect(&mut self) -> Token<'a> {
        const OPERATORS: [&[u8]; 12] =
            [b"<<<", b"<<-", b"&>>", b"<<", b"<>", b"<&", b">>", b">&", b">|", b"&>", b"<", b">"];
        let rest = &self.text[self.at..];
        let operator = OPERATORS.iter().find(|operator| rest.starts_with(operator)).copied();
        let operator = operator.unwrap_or(b">");
        self.at += operator.len();
        while matches!(self.text.get(self.at), Some(b' ' | b'\t')) {
            self.at += 1;
        }
        let start = self.at;
        self.at = word_end(self.text, start, &mut self.reading);
        if let Some(tabs) = match operator {
            b"<<" => Some(Tabs::Kept),
            b"<<-" => Some(Tabs::Stripped),
            _ => None,
        } {
            self.here_documents.push(HereDocument::new(&self.text[start..self.at], tabs));
        }
        Token::Redirect
    }

    /// Skips the bodies of the here-documents that the last line started.
    fn skip_here_documents(&mut self) {
        let here_documents = std::mem::take(&mut self.here_documents);
        self.at = skip_bodies(self.text, self.at, &here_documents, &mut self.reading);
    }
}

/// Whether `name` is the name of a shell variable.
pub(super) fn is_name(name: &[u8]) -> bool {
    name.first().is_some_and(|&byte| byte.is_ascii_alphabetic() || byte == b'_')
        && name.iter().all(|&byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

impl HereDocument {
    /// The here-document whose delimiter `word` names.
    fn new(word: &[u8], tabs: Tabs) -> Self {
        let delimiter =
            word.iter().copied().filter(|&byte| !matches!(byte, b'\'' | b'"' | b'\\')).collect();
        Self { delimiter, tabs }
    }
}

/// The offset after the bodies of `here_documents` in `text`, which start at `at`.
///
/// Marks `reading` as [`Reading::Doubtful`] when EOF is reached before a delimiter is found.
fn skip_bodies(
    text: &[u8],
    mut at: usize,
    here_documents: &[HereDocument],
    reading: &mut Reading,
) -> usize {
    for here_document in here_documents {
        let mut closed = false;
        while at < text.len() {
            let rest = &text[at..];
            let length =
                rest.iter().position(|&byte| byte == b'\n').map_or(rest.len(), |end| end + 1);
            let line = &rest[..length];
            at += length;
            let mut line = line.strip_suffix(b"\n").unwrap_or(line);
            line = line.strip_suffix(b"\r").unwrap_or(line);
            if here_document.tabs == Tabs::Stripped {
                let tabs = line.iter().take_while(|&&byte| byte == b'\t').count();
                line = &line[tabs..];
            }
            if line == here_document.delimiter.as_slice() {
                closed = true;
                break;
            }
        }
        if !closed {
            *reading = Reading::Doubtful;
        }
    }
    at
}

/// The offset after the arithmetic command `((…))` that starts at `start`. An arithmetic
/// command that doesn't end is a doubt, which goes to `reading`.
fn arithmetic_end(text: &[u8], start: usize, reading: &mut Reading) -> usize {
    let mut depth = 0_usize;
    for (at, &byte) in text.iter().enumerate().skip(start) {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return at + 1;
                }
            }
            _ => {}
        }
    }
    *reading = Reading::Doubtful;
    text.len()
}

/// The offset after the command substitution whose commands start at `start`, after its `$(`.
///
/// The commands go through the scan, which tells the `)` that ends the substitution from the
/// `)` of a pattern of `case` or of a subshell. A doubt of the scan goes to `reading`.
fn substitution_end(text: &[u8], start: usize, reading: &mut Reading) -> usize {
    let mut scanner = Scanner::new(start);
    let mut lexer = Lexer::new(text, start);
    let end = loop {
        let Some(token) = lexer.next_token() else {
            // The substitution doesn't end.
            scanner.reading = Reading::Doubtful;
            break text.len();
        };
        if token == Token::Close && scanner.ends_substitution_at_close() {
            break lexer.at;
        }
        scanner.follow(token, text);
    };
    if scanner.is_doubtful(&lexer) {
        *reading = Reading::Doubtful;
    }
    end
}

/// A non-nesting quote that a word is inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SimpleQuote {
    Single,
    Back,
    /// `$'…'`, in which a backslash escapes the next byte.
    AnsiC,
}

impl SimpleQuote {
    /// The byte that ends the quote.
    const fn end(self) -> u8 {
        match self {
            Self::Single | Self::AnsiC => b'\'',
            Self::Back => b'`',
        }
    }
}

/// A nesting delimiter inside a shell word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordOpen {
    /// `"..."`, which allows `$((…))`, `$(…)`, `${…}`, backticks, and `\` escapes.
    DoubleQuote,
    /// `${…}` outside double quotes.
    Param,
    /// `${…}` inside double quotes, where `"` opens a nested double quote.
    QuotedParam,
    /// `=(…)` array assignment; comments after whitespace run to the end of the line.
    Array,
    /// `(…)` nested inside an unquoted `${…}` or an array.
    Paren,
}

/// The offset after the word that starts at `start` in `text`.
///
/// Quotes, `$(…)`, `${…}`, and an array after `=` can span lines, and stay in the word, and so do
/// here-documents inside `$(…)` and comments inside an array. A doubt of the scan of a `$(…)` goes
/// to `reading`, and so does a quote or a bracket that doesn't end.
fn word_end(text: &[u8], start: usize, reading: &mut Reading) -> usize {
    let mut at = start;
    let mut quote: Option<SimpleQuote> = None;
    let mut open: Vec<WordOpen> = Vec::new();
    while let Some(&byte) = text.get(at) {
        if let Some(simple) = quote {
            if byte == simple.end() {
                quote = None;
            } else if byte == b'\\' && simple != SimpleQuote::Single {
                at += 1;
            }
            at += 1;
            continue;
        }
        let in_double_quote = open.last() == Some(&WordOpen::DoubleQuote);
        let in_quoted_param = open.last() == Some(&WordOpen::QuotedParam);
        if byte == b'$' {
            // In an arithmetic expansion, `<<` is a shift and doesn't start a here-document.
            if text[at + 1..].starts_with(b"((") {
                at = arithmetic_end(text, at + 1, reading);
                continue;
            }
            if text.get(at + 1) == Some(&b'(') {
                at = substitution_end(text, at + 2, reading);
                continue;
            }
            if text.get(at + 1) == Some(&b'{') {
                open.push(if in_double_quote || in_quoted_param {
                    WordOpen::QuotedParam
                } else {
                    WordOpen::Param
                });
                at += 2;
                continue;
            }
            if !in_double_quote && !in_quoted_param && text.get(at + 1) == Some(&b'\'') {
                quote = Some(SimpleQuote::AnsiC);
                at += 2;
                continue;
            }
        }
        if byte == b'\\' {
            at += 2;
            continue;
        }
        if byte == b'"' {
            if in_double_quote {
                open.pop();
            } else {
                open.push(WordOpen::DoubleQuote);
            }
            at += 1;
            continue;
        }
        if byte == b'`' {
            quote = Some(SimpleQuote::Back);
            at += 1;
            continue;
        }
        if in_double_quote {
            at += 1;
            continue;
        }
        match byte {
            b'\'' if !in_quoted_param => quote = Some(SimpleQuote::Single),
            b'(' if open.is_empty() && at > start && text[at - 1] == b'=' => {
                open.push(WordOpen::Array);
            }
            b'(' if !open.is_empty() && !in_quoted_param => open.push(WordOpen::Paren),
            // A comment in an array ends at the end of its line.
            b'#' if open.last() == Some(&WordOpen::Array)
                && at > 0
                && text[at - 1].is_ascii_whitespace() =>
            {
                at += text[at..].iter().position(|&byte| byte == b'\n').unwrap_or(text.len() - at);
                continue;
            }
            b')' if matches!(open.last(), Some(WordOpen::Array | WordOpen::Paren)) => {
                open.pop();
            }
            b'}' if matches!(open.last(), Some(WordOpen::Param | WordOpen::QuotedParam)) => {
                open.pop();
            }
            _ if !open.is_empty() => {}
            b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' => break,
            _ if byte.is_ascii_whitespace() => break,
            _ => {}
        }
        at += 1;
    }
    if at >= text.len() && (quote.is_some() || !open.is_empty()) {
        *reading = Reading::Doubtful;
    }
    at.min(text.len()).max(start + 1).min(text.len())
}
