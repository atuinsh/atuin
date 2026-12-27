//! Fallback line scan used when the grammar scan is doubtful or doesn't know the shell's syntax.

/// The start of the first line of `text` that holds the word `exec`, outside a comment, before a
/// word that isn't a redirection.
///
/// The search doesn't follow the grammar, so it finds every `exec` that the scan can miss when
/// the scan misreads the file. It also finds an `exec` in a quote or a here-document.
pub(super) fn line_of_exec_word(text: &[u8]) -> Option<usize> {
    let mut start = 0;
    for line in text.split_inclusive(|&byte| byte == b'\n') {
        if holds_exec_word(line) {
            return Some(start);
        }
        start += line.len();
    }
    None
}

/// Whether `line` holds the word `exec`, outside a comment, before a word that isn't a
/// redirection.
fn holds_exec_word(line: &[u8]) -> bool {
    let mut at = 0;
    while at < line.len() {
        if line[at] == b'#' && starts_comment(line, at) {
            return false;
        }
        if !starts_word(line, at) {
            at += 1;
            continue;
        }
        let rest = &line[at..];
        let word = rest.strip_prefix(b"\\").unwrap_or(rest);
        if let Some(arguments) = word.strip_prefix(b"exec")
            && arguments.first().is_none_or(|&byte| {
                byte.is_ascii_whitespace() || matches!(byte, b'<' | b'>' | b'&')
            })
        {
            match names_program(arguments) {
                ExecArgs::Program => return true,
                ExecArgs::RedirectionsOnly { remaining } => {
                    at = line.len() - remaining.len();
                    continue;
                }
            }
        }
        at += 1;
    }
    false
}

/// Whether a `#` at byte offset `at` starts a shell comment in `line`.
fn starts_comment(line: &[u8], at: usize) -> bool {
    at == 0 || line[at - 1].is_ascii_whitespace() || matches!(line[at - 1], b';' | b'&' | b'|')
}

/// Whether byte offset `at` starts a new word in `line`.
fn starts_word(line: &[u8], at: usize) -> bool {
    starts_comment(line, at)
        || matches!(line[at - 1], b'(' | b')' | b'{' | b'}' | b'`' | b'\'' | b'"')
}

/// What follows an `exec` word on one line.
enum ExecArgs<'a> {
    /// The arguments name a program to replace the shell.
    Program,
    /// Only redirections came before the command ended; `remaining` starts at the token that
    /// ended the command.
    RedirectionsOnly {
        remaining: &'a [u8],
    },
}

/// Inspects the words of `arguments`, which follow an `exec` in a line, to determine whether they
/// name a program before the command ends.
fn names_program(mut arguments: &[u8]) -> ExecArgs<'_> {
    const OPERATORS: [&[u8]; 12] =
        [b"<<<", b"<<-", b"&>>", b"<<", b"<>", b"<&", b">>", b">&", b">|", b"&>", b"<", b">"];

    loop {
        arguments = arguments.trim_ascii_start();
        let descriptor = match arguments.first() {
            None | Some(b';' | b'|' | b')' | b'#') => {
                return ExecArgs::RedirectionsOnly {
                    remaining: arguments,
                };
            }
            Some(b'&') if !arguments.starts_with(b"&>") => {
                return ExecArgs::RedirectionsOnly {
                    remaining: arguments,
                };
            }
            Some(b'{') => arguments.iter().position(|&byte| byte == b'}').map_or(0, |end| end + 1),
            Some(_) => arguments.iter().take_while(|byte| byte.is_ascii_digit()).count(),
        };
        let redirection = &arguments[descriptor..];
        let operator = OPERATORS.iter().copied().find(|operator| {
            redirection.starts_with(operator) && (descriptor == 0 || !operator.starts_with(b"&"))
        });
        let Some(operator) = operator else {
            return ExecArgs::Program;
        };
        let target = redirection[operator.len()..].trim_ascii_start();
        let length = target
            .iter()
            .take_while(|&&byte| {
                !byte.is_ascii_whitespace()
                    && !matches!(byte, b';' | b'&' | b'|' | b')' | b'<' | b'>')
            })
            .count();
        arguments = &target[length..];
    }
}
