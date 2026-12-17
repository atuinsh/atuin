//! Token-level grammar scanner that tracks shell compound nesting and detects `exec` statements.

use super::lexer::{Lexer, Token, is_name};

/// What a token was to the scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Followed {
    /// The token names the program of an `exec`.
    ExecProgram,
    Other,
}

/// Whether the scan's model of the nesting explains everything that the scan met.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    #[default]
    Followed,
    /// The scan met something that its model doesn't explain, such as a `then` outside an `if`,
    /// or a compound command that it doesn't follow, such as Zsh's `repeat`.
    Doubtful,
}

/// What the scan knows about the current line.
#[derive(Default)]
pub(super) struct Line {
    pub(super) start: usize,
    has_code: bool,
    has_comment: bool,
}

/// What the scan knows between tokens.
#[derive(Default)]
pub(super) struct Scanner {
    /// The compound commands that are open, innermost last.
    open: Vec<Compound>,
    /// Where the top-level statement that the scan is in starts, with its comment lines.
    pub(super) statement: Option<usize>,
    /// Where the comment lines that directly precede the next statement start.
    comments: Option<usize>,
    pub(super) line: Line,
    pub(super) reading: Reading,
    /// Whether the next word starts a command.
    command_position: bool,
    /// Whether the last token joins the next line to the statement, as `&&` does.
    continues: bool,
    /// Whether a function's name came, and its body is still to come.
    function_header: bool,
    /// What the next tokens mean.
    expecting: Expecting,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Expecting {
    #[default]
    Nothing,
    /// The last token was the first word of a simple command, which `()` makes a function name.
    CommandName,
    /// `(` after a command name, before `)` of `f()`.
    FunctionParenClose,
    /// The name after `function`.
    FunctionName,
    /// Right after `function name`, where optional `()` or a body may follow.
    OptionalFunctionParens,
    /// `(` right after `function name`, which is either empty `()` or the start of a subshell body.
    OptionalFunctionParenClose,
    /// The words after `exec`. A word that isn't a redirection names the program.
    ExecArguments,
    /// The word after the body in braces of Zsh's short form of `if`, which can be `else` or
    /// `elif`, as in `if [[ $x ]] { a } else { b }`.
    ShortElse,
}

/// Whether a compound command with a grammar of its own took a token, from
/// [`Scanner::follow_own_grammar`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Claimed {
    Taken,
    /// The token means what it means outside the compound command.
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Compound {
    If,
    /// A `case` before its `in`.
    CaseHead,
    /// A `case` where its next pattern, or its `esac`, starts.
    CasePattern,
    /// A pattern of a `case`, after its first word or its `(`, before its `)`. `esac` doesn't end
    /// the `case` here, as in the pattern `(esac)`.
    CasePatternWords,
    /// The commands of a pattern of a `case`, which end with `;;` or with `esac`.
    CaseArm,
    Loop,
    /// A conditional expression of Bash and Zsh, `[[ … ]]`, whose words don't start commands
    /// and can span lines.
    Test,
    Brace,
    Subshell,
    /// Parenthesized words outside command position, such as Zsh's short `for x (a b)` or glob
    /// qualifiers like `*(N)`.
    WordList,
    /// The body in braces of Zsh's short form of `if` or a loop.
    ShortBody,
}

impl Scanner {
    /// Creates a scanner positioned at the start of a command on the line beginning at `start`.
    pub(super) fn new(start: usize) -> Self {
        Self {
            command_position: true,
            line: Line {
                start,
                ..Line::default()
            },
            ..Self::default()
        }
    }

    /// Whether the scanner or `lexer` encountered an unexplained construct or left a construct
    /// unclosed.
    pub(super) fn is_doubtful(&self, lexer: &Lexer<'_>) -> bool {
        self.reading == Reading::Doubtful
            || lexer.is_doubtful()
            || !self.open.is_empty()
            || self.function_header
            || matches!(
                self.expecting,
                Expecting::FunctionParenClose | Expecting::OptionalFunctionParenClose
            )
    }

    /// Follows `token` of `text`.
    pub(super) fn follow(&mut self, token: Token<'_>, text: &[u8]) -> Followed {
        match token {
            Token::Comment => {
                self.line.has_comment = true;
                return Followed::Other;
            }
            Token::Newline { next_line } => {
                self.end_line(text);
                self.line.start = next_line;
                return Followed::Other;
            }
            _ => {}
        }
        self.line.has_code = true;
        if self.statement.is_none() {
            self.statement = Some(self.comments.take().unwrap_or(self.line.start));
        }
        let expecting = std::mem::take(&mut self.expecting);
        match (expecting, token) {
            (Expecting::ExecArguments, Token::Word(b"}"))
                if matches!(self.open.last(), Some(Compound::Brace | Compound::ShortBody)) =>
            {
                self.follow_command(token);
            }
            (Expecting::ExecArguments, Token::Word(_)) => return Followed::ExecProgram,
            (Expecting::ExecArguments, Token::Redirect) => self.expecting = expecting,
            (Expecting::CommandName, Token::Open) => self.expecting = Expecting::FunctionParenClose,
            (Expecting::OptionalFunctionParens, Token::Open) => {
                self.expecting = Expecting::OptionalFunctionParenClose;
            }
            // The body of `else` follows in braces, and `elif` takes a condition first.
            (Expecting::ShortElse, Token::Word(word @ (b"else" | b"elif"))) => {
                self.push(Compound::If);
                self.command_position = word == b"elif";
            }
            (
                Expecting::FunctionParenClose | Expecting::OptionalFunctionParenClose,
                Token::Close,
            ) => {
                self.function_header = true;
                self.command_position = true;
            }
            (Expecting::FunctionName, Token::Word(_)) => {
                self.function_header = true;
                self.command_position = true;
                self.expecting = Expecting::OptionalFunctionParens;
            }
            // `(` after `function name` followed by a token other than `)` starts a subshell body,
            // as in `function f ( exec sway )`.
            (Expecting::OptionalFunctionParenClose, token) => {
                self.push(Compound::Subshell);
                self.command_position = true;
                self.follow_command(token);
            }
            (Expecting::FunctionParenClose, token) => {
                self.push(Compound::WordList);
                self.follow_command(token);
            }
            (_, token) => self.follow_command(token),
        }
        self.continues = matches!(token, Token::Separator {
            continues: true,
            ..
        });
        Followed::Other
    }

    /// Follows a token outside the special cases of `follow`.
    fn follow_command(&mut self, token: Token<'_>) {
        if self.follow_own_grammar(token) == Claimed::Taken {
            return;
        }
        match token {
            Token::Open if self.command_position => self.push(Compound::Subshell),
            Token::Open => self.push(Compound::WordList),
            Token::Separator { .. } => self.command_position = true,
            Token::Close => match self.open.last() {
                Some(Compound::Subshell) => {
                    self.open.pop();
                    self.command_position = true;
                }
                Some(Compound::WordList) => {
                    self.open.pop();
                    self.command_position = false;
                }
                _ => {
                    self.reading = Reading::Doubtful;
                    self.command_position = true;
                }
            },
            Token::Word(word) if self.command_position => self.command_word(word),
            // Zsh's short forms give `if` and the loops a body in braces, as in
            // `if [[ -o login ]] { exec sway }`.
            Token::Word(b"{")
                if matches!(self.open.last(), Some(Compound::If | Compound::Loop)) =>
            {
                self.push(Compound::ShortBody);
                self.command_position = true;
            }
            // Zsh closes a body with `}` after a command, as in `f() { echo hi }`.
            Token::Word(b"}") if self.open.last() == Some(&Compound::Brace) => {
                self.open.pop();
            }
            Token::Word(b"}") if self.open.last() == Some(&Compound::ShortBody) => {
                self.close_short_body();
            }
            // A redirection can come anywhere in a command, and takes its target with it.
            Token::Redirect | Token::Comment | Token::Newline { .. } | Token::Word(_) => {}
        }
    }

    /// Follows `token` where the innermost compound command gives the token its meaning: in the
    /// head or the patterns of a `case`, and in `[[ … ]]`.
    fn follow_own_grammar(&mut self, token: Token<'_>) -> Claimed {
        let Some(top) = self.open.last_mut() else {
            return Claimed::Left;
        };
        match (*top, token) {
            // `in` ends the head, and `;;` or the like ends an arm.
            (Compound::CaseHead, Token::Word(b"in"))
            | (
                Compound::CaseArm,
                Token::Separator {
                    ends_case_arm: true,
                    ..
                },
            ) => *top = Compound::CasePattern,
            (Compound::CasePattern, Token::Word(b"esac")) => {
                self.open.pop();
                self.command_position = true;
            }
            (Compound::CasePattern, Token::Open | Token::Word(_)) => {
                *top = Compound::CasePatternWords;
            }
            (Compound::CasePattern | Compound::CasePatternWords, Token::Close) => {
                *top = Compound::CaseArm;
                self.command_position = true;
            }
            (Compound::Test, Token::Word(b"]]")) => {
                self.open.pop();
                self.command_position = false;
            }
            // The words of the head, the words and `|` of a pattern, and the words, parentheses,
            // and operators of a test don't start commands.
            (
                Compound::CaseHead
                | Compound::CasePattern
                | Compound::CasePatternWords
                | Compound::Test,
                _,
            ) => {}
            _ => return Claimed::Left,
        }
        Claimed::Taken
    }

    /// Follows `word` at the start of a command.
    fn command_word(&mut self, word: &[u8]) {
        self.command_position = true;
        match word {
            b"exec" | b"\\exec" => {
                self.command_position = false;
                self.expecting = Expecting::ExecArguments;
                // Zsh takes a simple command as the body of a function, as in `f() exec sway`.
                self.function_header = false;
            }
            b"function" => {
                self.command_position = false;
                self.expecting = Expecting::FunctionName;
            }
            b"if" => self.push(Compound::If),
            b"case" => {
                self.push(Compound::CaseHead);
                self.command_position = false;
            }
            b"for" | b"select" => {
                self.push(Compound::Loop);
                self.command_position = false;
            }
            b"while" | b"until" => self.push(Compound::Loop),
            b"[[" => {
                self.push(Compound::Test);
                self.command_position = false;
            }
            b"{" => self.push(Compound::Brace),
            b"fi" => self.close(Compound::If),
            b"esac" => self.close(Compound::CaseArm),
            b"done" => self.close(Compound::Loop),
            b"}" if self.open.last() == Some(&Compound::ShortBody) => self.close_short_body(),
            b"}" => self.close(Compound::Brace),
            b"then" | b"else" | b"elif" => self.expect_inside(Compound::If),
            b"do" => self.expect_inside(Compound::Loop),
            // Zsh's `repeat` and `foreach`, and Bash's `coproc`, start compound commands that
            // the scan doesn't follow.
            b"repeat" | b"foreach" | b"coproc" => self.reading = Reading::Doubtful,
            b"!" | b"time" | b"builtin" | b"command" => {}
            _ if is_assignment(word) => {}
            _ => {
                self.command_position = false;
                self.expecting = Expecting::CommandName;
                // Zsh takes a simple command as the body of a function, as in `f() echo hi`.
                self.function_header = false;
            }
        }
    }

    /// Closes a body of Zsh's short forms, and the `if` or loop that it belongs to.
    fn close_short_body(&mut self) {
        self.open.pop();
        if self.open.pop() == Some(Compound::If) {
            self.expecting = Expecting::ShortElse;
        }
    }

    /// Closes `compound`, which has to be the innermost compound command.
    fn close(&mut self, compound: Compound) {
        self.expect_inside(compound);
        if self.open.last() == Some(&compound) {
            self.open.pop();
        }
    }

    /// Notes a doubt unless `compound` is the innermost compound command.
    fn expect_inside(&mut self, compound: Compound) {
        if self.open.last() != Some(&compound) {
            self.reading = Reading::Doubtful;
        }
    }

    fn push(&mut self, compound: Compound) {
        self.open.push(compound);
        self.function_header = false;
    }

    /// Whether a following `)` closes the current command substitution because no open construct
    /// consumes it.
    pub(super) fn ends_substitution_at_close(&self) -> bool {
        let taken = matches!(
            self.open.last(),
            Some(
                Compound::Subshell
                    | Compound::WordList
                    | Compound::CasePattern
                    | Compound::CasePatternWords
                    | Compound::Test
            )
        );
        !taken
            && !matches!(
                self.expecting,
                Expecting::FunctionParenClose | Expecting::OptionalFunctionParenClose
            )
    }

    /// Ends the current line: a statement ends with it unless something continues the statement,
    /// and a line of comments joins the comments above the next statement.
    fn end_line(&mut self, text: &[u8]) {
        if self.expecting == Expecting::OptionalFunctionParenClose {
            // `function f (` followed by a newline starts a subshell body.
            self.push(Compound::Subshell);
            self.expecting = Expecting::Nothing;
        } else if self.expecting != Expecting::FunctionName {
            self.expecting = Expecting::Nothing;
        }
        self.command_position = true;
        if self.line.has_code {
            if self.open.is_empty() && !self.continues && !self.function_header {
                self.statement = None;
            }
        } else if self.statement.is_none() {
            // A shebang belongs to the file and stays its first line.
            let shebang = self.line.start == 0 && text.starts_with(b"#!");
            if self.line.has_comment && !shebang {
                self.comments.get_or_insert(self.line.start);
            } else {
                self.comments = None;
            }
        }
        self.line.has_code = false;
        self.line.has_comment = false;
    }
}

/// Whether `word` assigns a variable, such as `WLR_NO_HARDWARE_CURSORS=1`.
fn is_assignment(word: &[u8]) -> bool {
    let Some(equals) = word.iter().position(|&byte| byte == b'=') else {
        return false;
    };
    is_name(word[..equals].strip_suffix(b"+").unwrap_or(&word[..equals]))
}
