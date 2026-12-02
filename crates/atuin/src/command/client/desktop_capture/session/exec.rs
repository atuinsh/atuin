//! Finds the statement of a `sh` login file that replaces the shell with `exec`, such as the
//! `exec sway` that ends many console logins.
//!
//! The scan reads the file as bytes. It knows enough of the shell's grammar to tell the nesting
//! of compound commands, function definitions, and the words that a command starts with:
//! comments, quotes that span lines, `$(…)`, arithmetic, redirections, here-documents, and
//! continued lines. It doesn't parse the shell fully.

mod fallback;
mod lexer;
mod scanner;

use self::fallback::line_of_exec_word;
use self::lexer::Lexer;
use self::scanner::{Followed, Scanner};

/// Where setup's block goes in a file so that the block runs before the first `exec` of the file
/// that replaces the shell.
///
/// An `exec` with only redirections, such as `exec >log 2>&1`, keeps the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecPlacement {
    /// No `exec` of the file replaces the shell.
    NoExec,
    /// The top-level statement that holds the `exec` starts at this offset, or the comment lines
    /// directly above that statement start there.
    Before(usize),
    /// The scan couldn't tell where the top-level statement that holds the `exec` starts.
    ///
    /// For example, the scan doesn't follow Zsh's `repeat` loop.
    Unknown {
        /// The start of the line that holds the `exec`.
        ///
        /// A scan that misreads the file can miss the first `exec`. This offset is the start of
        /// the first line containing an `exec` word that may start a command.
        exec_line: usize,
    },
}

/// Where the first `exec` that replaces the shell is.
struct Found {
    /// The start of its top-level statement, with the comment lines above it.
    statement: Option<usize>,
    /// The start of its line.
    line: usize,
}

/// Finds where setup's block goes in `text` so that the block runs before the first `exec` of
/// `text` that replaces the shell.
///
/// The result is [`ExecPlacement::Before`] only when the scan read the nesting of the whole file
/// without a doubt, because a block inside a compound command can break the file. For example,
/// a block before the line `then exec sway` joins the condition of the `if`.
pub fn statement_before_exec(text: &[u8]) -> ExecPlacement {
    let mut scanner = Scanner::new(0);
    let mut lexer = Lexer::new(text, 0);
    let mut found = None;
    while let Some(token) = lexer.next_token() {
        if scanner.follow(token, text) == Followed::ExecProgram && found.is_none() {
            found = Some(Found {
                statement: scanner.statement,
                line: scanner.line.start,
            });
        }
    }
    if !scanner.is_doubtful(&lexer) {
        return match found {
            None => ExecPlacement::NoExec,
            Some(Found {
                statement: Some(statement),
                ..
            }) => ExecPlacement::Before(statement),
            Some(Found { line, .. }) => ExecPlacement::Unknown { exec_line: line },
        };
    }
    // A misread can hide an `exec` from the scan, as when the scan takes the rest of the file
    // for the head of a `case`.
    let lines = found.map(|found| found.line).into_iter().chain(line_of_exec_word(text));
    lines.min().map_or(ExecPlacement::NoExec, |exec_line| ExecPlacement::Unknown { exec_line })
}

/// Finds the first `exec` of `text`, a file of a shell whose grammar the scan doesn't follow,
/// such as Nushell.
///
/// The result is [`ExecPlacement::Unknown`] for a file that has a word `exec` before a program,
/// and [`ExecPlacement::NoExec`] for any other file.
pub fn exec_without_grammar(text: &[u8]) -> ExecPlacement {
    line_of_exec_word(text)
        .map_or(ExecPlacement::NoExec, |exec_line| ExecPlacement::Unknown { exec_line })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    /// The offset of the statement is shown as the text that follows it.
    #[rstest]
    #[case::none("export A=1\n", None)]
    #[case::empty("", None)]
    #[case::alone("export A=1\nexec sway\n", Some("exec sway\n"))]
    #[case::arch(
        "[[ -f ~/.bashrc ]] && . ~/.bashrc\n[ -z \"$WAYLAND_DISPLAY\" ] && [ \"$XDG_VTNR\" = 1 ] \
         && exec sway\n",
        Some("[ -z \"$WAYLAND_DISPLAY\" ] && [ \"$XDG_VTNR\" = 1 ] && exec sway\n")
    )]
    #[case::if_with_a_comment(
        "export A=1\n\n# Start X on tty1.\nif [ \"$(tty)\" = /dev/tty1 ]; then\n  exec \
         startx\nfi\n",
        Some("# Start X on tty1.\nif [ \"$(tty)\" = /dev/tty1 ]; then\n  exec startx\nfi\n")
    )]
    #[case::case(
        "export A=1\ncase \"$(cat ~/session)\" in\n  sway) exec sway ;;\n  i3) exec startx \
         ;;\nesac\n",
        Some("case \"$(cat ~/session)\" in\n  sway) exec sway ;;\n  i3) exec startx ;;\nesac\n")
    )]
    #[case::after_a_closed_if("if true; then\n  :\nfi\nexec sway\n", Some("exec sway\n"))]
    #[case::in_a_function("f() {\n  exec sway\n}\nf\n", Some("f() {\n  exec sway\n}\nf\n"))]
    #[case::continued(
        "export A=1\n[ -n \"$X\" ] \\\n  && exec sway\n",
        Some("[ -n \"$X\" ] \\\n  && exec sway\n")
    )]
    #[case::only_in_a_comment("# exec sway\nexport A=1 # exec sway\n", None)]
    #[case::part_of_a_word("execute\nexport exec_path=1\necho $exec_path\nnoexec sway\n", None)]
    #[case::an_argument("echo exec sway\n", None)]
    #[case::quoted("echo 'a; exec sway'\necho \"$(echo exec)\"\n", None)]
    #[case::in_a_here_document("cat <<EOF\nexec sway\nEOF\nexport A=1\n", None)]
    #[case::after_a_here_document("cat <<'EOF'\nx\nEOF\nexec sway\n", Some("exec sway\n"))]
    #[case::after_a_shebang("#!/bin/sh\nexec sway\n", Some("exec sway\n"))]
    #[case::after_a_blank_comment_gap("# about A\n\nexec sway\n", Some("exec sway\n"))]
    #[case::after_and_and(
        "[ -n \"$X\" ] &&\n  exec sway\n",
        Some("[ -n \"$X\" ] &&\n  exec sway\n")
    )]
    #[case::redirected("echo a >/dev/null 2>&1\nexec sway <x\n", Some("exec sway <x\n"))]
    #[case::in_a_loop(
        "for s in sway; do\n  exec \"$s\"\ndone\n",
        Some("for s in sway; do\n  exec \"$s\"\ndone\n")
    )]
    #[case::after_an_assignment(
        "[ \"$(tty)\" = /dev/tty1 ] && WLR_NO_HARDWARE_CURSORS=1 exec sway\n",
        Some("[ \"$(tty)\" = /dev/tty1 ] && WLR_NO_HARDWARE_CURSORS=1 exec sway\n")
    )]
    #[case::after_an_assignment_in_an_if(
        "if true; then\n  XDG_CURRENT_DESKTOP=sway exec sway\nfi\n",
        Some("if true; then\n  XDG_CURRENT_DESKTOP=sway exec sway\nfi\n")
    )]
    #[case::escaped("export A=1\n\\exec sway\n", Some("\\exec sway\n"))]
    #[case::builtin("export A=1\nbuiltin exec sway\n", Some("builtin exec sway\n"))]
    #[case::command("export A=1\ncommand exec sway\n", Some("command exec sway\n"))]
    #[case::function_header_on_its_own_line(
        "export A=1\nstart_wm()\n{\n  exec sway\n}\n[ \"$XDG_VTNR\" = 1 ] && start_wm\n",
        Some("start_wm()\n{\n  exec sway\n}\n[ \"$XDG_VTNR\" = 1 ] && start_wm\n")
    )]
    #[case::function_header_with_a_space(
        "f ()\n{\n  exec sway\n}\n",
        Some("f ()\n{\n  exec sway\n}\n")
    )]
    #[case::function_keyword(
        "export A=1\nfunction start_wm {\n  exec sway\n}\nstart_wm\n",
        Some("function start_wm {\n  exec sway\n}\nstart_wm\n")
    )]
    #[case::function_keyword_on_its_own_line(
        "function f\n{\n  exec sway\n}\n",
        Some("function f\n{\n  exec sway\n}\n")
    )]
    #[case::function_keyword_with_parens(
        "function f() {\n  exec sway\n}\n",
        Some("function f() {\n  exec sway\n}\n")
    )]
    #[case::function_keyword_with_subshell_body(
        "export A=1\nfunction f (\n  echo hi\n  exec sway\n)\nf\n",
        Some("function f (\n  echo hi\n  exec sway\n)\nf\n")
    )]
    #[case::function_keyword_with_inline_subshell_body(
        "export A=1\nfunction f ( echo hi; exec sway )\nf\n",
        Some("function f ( echo hi; exec sway )\nf\n")
    )]
    #[case::function_keyword_with_parens_and_subshell_body(
        "export A=1\nfunction f() (\n  echo hi\n  exec sway\n)\nf\n",
        Some("function f() (\n  echo hi\n  exec sway\n)\nf\n")
    )]
    #[case::nested_double_quotes_in_parameter_expansion(
        "export GREETING=\"${GREETING:-\"don't\"}\"\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::nested_double_quotes_with_heredoc_like_text(
        "export X=\"${FOO:-\"a <<EOF\"}\"\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::parenthesis_and_apostrophe_in_quoted_parameter_expansion(
        "export X=\"${FOO:-(don't)}\"\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::closing_paren_inside_parameter_expansion(
        "x=${var#a)b}\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::only_redirections("exec >\"$HOME/.xsession.log\" 2>&1\nexport A=1\n", None)]
    #[case::a_descriptor_then_exec("exec 3>&1\nexec sway\n", Some("exec sway\n"))]
    #[case::stdin_then_exec("exec </dev/null\nexec sway\n", Some("exec sway\n"))]
    #[case::a_redirection_before_the_program(
        "exec 2>/dev/null sway\n",
        Some("exec 2>/dev/null sway\n")
    )]
    #[case::attached_redirection_before_the_program(
        "exec>/dev/null sway\n",
        Some("exec>/dev/null sway\n")
    )]
    #[case::in_a_multi_line_double_quote("export MSG=\"hello\nexec sway\"\n", None)]
    #[case::in_a_multi_line_single_quote("alias wm='\nexec sway\n'\n", None)]
    #[case::in_a_multi_line_array("arr=(\n  exec\n)\n", None)]
    #[case::after_a_shift("(( x = 1 << 2 ))\nexec sway\n", Some("exec sway\n"))]
    #[case::arithmetic_condition(
        "if (( XDG_VTNR == 1 )); then exec sway; fi\n",
        Some("if (( XDG_VTNR == 1 )); then exec sway; fi\n")
    )]
    #[case::an_indented_delimiter_in_a_here_document(
        "cat <<EOF\n  EOF\nexec sway\nEOF\nexport A=1\n",
        None
    )]
    #[case::a_here_document_without_tabs(
        "cat <<-EOF\n\texec sway\n\tEOF\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::crlf("export A=1\r\nexec sway\r\n", Some("exec sway\r\n"))]
    #[case::subshell_group("[ x ] && {\n  exec sway\n}\n", Some("[ x ] && {\n  exec sway\n}\n"))]
    #[case::exec_in_a_zsh_short_if(
        "export A=1\nif [[ $XDG_VTNR = 1 ]] { exec sway }\n",
        Some("if [[ $XDG_VTNR = 1 ]] { exec sway }\n")
    )]
    #[case::exec_in_a_zsh_short_for(
        "export A=1\nfor x (a) { exec sway }\n",
        Some("for x (a) { exec sway }\n")
    )]
    #[case::after_a_zsh_short_if_with_exec(
        "if [[ -o x ]] { echo hi }\nexport A=1\nif [[ -o login ]] { exec sway }\nexport B=1\n",
        Some("if [[ -o login ]] { exec sway }\nexport B=1\n")
    )]
    #[case::a_shift_in_a_multi_line_substitution(
        "x=$(\n  y=$(( 1 << 2 ))\n  echo $y\n)\nexport A=1\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::zsh_short_function("f() { echo hi }\nexport A=1\nexec sway\n", Some("exec sway\n"))]
    #[case::zsh_short_if(
        "if [[ -o login ]] { echo hi }\nexport A=1\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::zsh_short_for("for x (a b) { echo $x }\nexport A=1\nexec sway\n", Some("exec sway\n"))]
    #[case::zsh_function_without_braces(
        "f() echo hi\nexport A=1\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::a_named_descriptor("exec {fd}>/dev/null\nexport A=1\n", None)]
    #[case::an_escaped_quote_in_ansi_c("x=$'it\\'s'\nexec sway\n", Some("exec sway\n"))]
    #[case::a_here_document_in_a_substitution(
        "x=$(cat <<EOF\nit's\nEOF\n)\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::exec_in_a_here_document_in_a_substitution("x=$(cat <<EOF\nexec sway\nEOF\n)\n", None)]
    #[case::then_on_the_line_of_the_exec(
        "if [ \"$XDG_VTNR\" = 1 ]\nthen exec sway\nfi\n",
        Some("if [ \"$XDG_VTNR\" = 1 ]\nthen exec sway\nfi\n")
    )]
    #[case::a_case_arm(
        "export A=1\ncase \"$XDG_VTNR\" in\n  1) exec sway ;;\nesac\n",
        Some("case \"$XDG_VTNR\" in\n  1) exec sway ;;\nesac\n")
    )]
    #[case::else_on_the_line_of_the_exec(
        "if [ \"$XDG_VTNR\" != 1 ]\nthen :\nelse exec sway\nfi\n",
        Some("if [ \"$XDG_VTNR\" != 1 ]\nthen :\nelse exec sway\nfi\n")
    )]
    #[case::after_a_posix_case_pattern(
        "case \"$TERM\" in (for) echo ;; esac\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::after_a_case_in_a_substitution(
        "x=$( case a in a) echo b;; esac )\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::after_a_case_in_a_quoted_substitution(
        "x=\"$(case a in a) echo \")\";; esac)\"\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::after_a_subshell_in_a_substitution("x=$( (echo a) )\nexec sway\n", Some("exec sway\n"))]
    #[case::after_a_function_in_a_substitution(
        "x=$(f() { echo a; }; f)\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::exec_in_a_substitution("x=$(exec sway)\nexport A=1\n", None)]
    #[case::an_arm_after_reserved_word_patterns(
        "case \"$XDG_VTNR\" in\n  done|fi) echo odd ;;\n  (esac) : ;;\n  1) exec sway ;;\nesac\n",
        Some(
            "case \"$XDG_VTNR\" in\n  done|fi) echo odd ;;\n  (esac) : ;;\n  1) exec sway \
             ;;\nesac\n"
        )
    )]
    #[case::an_arm_after_a_fallthrough(
        "case \"$XDG_VTNR\" in\n  0) : ;&\n  1) exec sway ;;\nesac\nexport A=1\n",
        Some("case \"$XDG_VTNR\" in\n  0) : ;&\n  1) exec sway ;;\nesac\nexport A=1\n")
    )]
    #[case::a_last_arm_without_a_terminator(
        "case \"$XDG_VTNR\" in\n  1) exec sway\nesac\nexport A=1\n",
        Some("case \"$XDG_VTNR\" in\n  1) exec sway\nesac\nexport A=1\n")
    )]
    #[case::in_on_its_own_line(
        "case \"$XDG_VTNR\"\nin\n  1) exec sway ;;\nesac\n",
        Some("case \"$XDG_VTNR\"\nin\n  1) exec sway ;;\nesac\n")
    )]
    #[case::after_a_test_with_a_reserved_word(
        "[[ $x =~ (for) ]] && echo\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::after_a_test_with_case(
        "[[ $TERM =~ (case|linux) ]] && echo\nif [ \"$XDG_VTNR\" = 1 ]; then\n  exec sway\nfi\n",
        Some("if [ \"$XDG_VTNR\" = 1 ]; then\n  exec sway\nfi\n")
    )]
    #[case::a_test_on_two_lines(
        "export A=1\n[[ -z $DISPLAY\n   && $XDG_VTNR -eq 1 ]] && exec sway\n",
        Some("[[ -z $DISPLAY\n   && $XDG_VTNR -eq 1 ]] && exec sway\n")
    )]
    #[case::a_test_in_a_substitution(
        "x=$( [[ $TERM =~ (a|b) ]] && echo y )\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::exec_as_a_word_of_a_test("[[ exec == $x ]] && echo\n", None)]
    #[case::after_an_array_with_a_comment(
        "path=(\n  $path\n  # Homebrew's binaries\n  /usr/bin\n)\nexec sway\n",
        Some("exec sway\n")
    )]
    #[case::exec_in_a_comment_of_an_array("path=(\n  # exec sway\n  /usr/bin\n)\n", None)]
    #[case::exec_in_zsh_short_else(
        "export A=1\nif [[ $XDG_VTNR != 1 ]] { echo other } else { exec sway }\n",
        Some("if [[ $XDG_VTNR != 1 ]] { echo other } else { exec sway }\n")
    )]
    #[case::exec_in_zsh_short_elif(
        "if [[ $XDG_VTNR = 0 ]] { echo } elif [[ $XDG_VTNR = 1 ]] { exec sway }\nexport A=1\n",
        Some(
            "if [[ $XDG_VTNR = 0 ]] { echo } elif [[ $XDG_VTNR = 1 ]] { exec sway }\nexport A=1\n"
        )
    )]
    #[case::zsh_brace_with_redirect_only_exec("{ exec >log }\nexport A=1\n", None)]
    #[case::zsh_short_if_with_redirect_only_exec(
        "if [[ -o login ]] { exec >log }\nexport A=1\n",
        None
    )]
    #[case::zsh_function_with_exec_body("export A=1\nf() exec sway\n", Some("f() exec sway\n"))]
    #[case::zsh_function_keyword_with_parens_and_exec_body(
        "export A=1\nfunction f () exec sway\n",
        Some("function f () exec sway\n")
    )]
    fn finds_the_statement_with_exec(#[case] text: &str, #[case] expected: Option<&str>) {
        let expected = expected.map_or(Shown::NoExec, Shown::Before);
        assert_eq!(shown(text), expected);
    }

    /// A scan that misreads the nesting, or that meets something that it doesn't follow, leaves
    /// the place of the statement unknown. The case shows the line that holds the `exec`.
    #[rstest]
    #[case::then_on_the_line_of_the_exec(
        "coproc true\nif [ \"$XDG_VTNR\" = 1 ]\nthen exec sway\nfi\n",
        "then exec sway\nfi\n"
    )]
    #[case::a_case_arm(
        "coproc true\ncase \"$XDG_VTNR\" in\n  1) exec sway ;;\nesac\n",
        "  1) exec sway ;;\nesac\n"
    )]
    #[case::do_on_the_line_of_the_exec(
        "coproc true\nwhile [ \"$XDG_VTNR\" = 1 ]\ndo exec sway\ndone\n",
        "do exec sway\ndone\n"
    )]
    #[case::after_and_and("coproc true\n[ \"$XDG_VTNR\" = 1 ] &&\n  exec sway\n", "  exec sway\n")]
    #[case::on_its_own_line("coproc true\nexport A=1\nexec sway\n", "exec sway\n")]
    #[case::then_outside_an_if("then\nexec sway\n", "exec sway\n")]
    #[case::fi_outside_an_if("fi\nexec sway\n", "exec sway\n")]
    #[case::a_closing_brace_outside_braces("}\nexec sway\n", "exec sway\n")]
    #[case::unmatched_close_paren(")\nexec sway\n", "exec sway\n")]
    #[case::zsh_repeat("repeat 3\ndo exec sway\ndone\n", "do exec sway\ndone\n")]
    #[case::zsh_foreach("foreach x (a)\n  exec sway\nend\n", "  exec sway\nend\n")]
    #[case::a_doubt_after_the_exec(
        "exec sway\ncoproc { true; }\n",
        "exec sway\ncoproc { true; }\n"
    )]
    #[case::a_function_header_at_the_end("exec sway\nf()\n", "exec sway\nf()\n")]
    #[case::an_open_substitution("exec sway\nx=$(echo\n", "exec sway\nx=$(echo\n")]
    #[case::a_doubt_in_a_substitution("x=$(fi)\nexec sway\n", "exec sway\n")]
    #[case::unclosed_if_in_a_substitution("x=$(if true; then echo hi)\nexec sway\n", "exec sway\n")]
    #[case::unterminated_here_document("cat <<EOF\nexec sway\n", "exec sway\n")]
    #[case::zsh_case_with_braces(
        "case $TERM {\n  (linux) export A=1 ;;\n}\n[ \"$XDG_VTNR\" = 1 ] && exec sway\n",
        "[ \"$XDG_VTNR\" = 1 ] && exec sway\n"
    )]
    #[case::an_exec_that_the_misread_hides(
        "case $TERM {\n  (linux) exec startx ;;\n}\nexec sway\n",
        "  (linux) exec startx ;;\n}\nexec sway\n"
    )]
    #[case::zsh_case_with_attached_redirect_exec(
        "case $TERM {\n  (linux) exec>/dev/null sway ;;\n}\n",
        "  (linux) exec>/dev/null sway ;;\n}\n"
    )]
    #[case::zsh_case_with_param_length_before_exec(
        "case $TERM { (linux) [ \"${#DISPLAY}\" = 0 ] && exec sway ;; }\n",
        "case $TERM { (linux) [ \"${#DISPLAY}\" = 0 ] && exec sway ;; }\n"
    )]
    #[case::zsh_glob_flags_in_a_substitution(
        "x=$(print -l (#i)/usr/BIN)\n[ \"$XDG_VTNR\" = 1 ] && exec sway\n",
        "[ \"$XDG_VTNR\" = 1 ] && exec sway\n"
    )]
    #[case::zsh_glob_flags_before_exec_on_same_line(
        "x=$(print (#i)a) && exec sway\n",
        "x=$(print (#i)a) && exec sway\n"
    )]
    #[case::zsh_glob_flags_on_one_line(
        "x=$(print (#i)a) y=$(echo b)\n[ \"$XDG_VTNR\" = 1 ] && exec sway\n",
        "[ \"$XDG_VTNR\" = 1 ] && exec sway\n"
    )]
    #[case::a_parenthesis_in_a_parameter_expansion(
        "x=${PWD%(}\n[ \"$XDG_VTNR\" = 1 ] && exec sway\n",
        "[ \"$XDG_VTNR\" = 1 ] && exec sway\n"
    )]
    #[case::a_quote_that_doesnt_end("echo \"a\nexec sway\n", "exec sway\n")]
    #[case::an_arithmetic_command_that_doesnt_end("(( x = 1\nexec sway\n", "exec sway\n")]
    fn leaves_the_place_unknown_when_it_misreads(#[case] text: &str, #[case] exec_line: &str) {
        assert_eq!(shown(text), Shown::Unknown(exec_line));
    }

    /// In a file that the scan misreads, every line that holds a word `exec` before a program
    /// counts as the line of the `exec`.
    ///
    /// The case shows the line, after a coprocess that the scan doesn't follow.
    #[rstest]
    #[case::a_program("exec sway\n", Some("exec sway\n"))]
    #[case::after_a_separator("export A=1; exec sway\n", Some("export A=1; exec sway\n"))]
    #[case::after_and_and("[ x ] &&exec sway\n", Some("[ x ] &&exec sway\n"))]
    #[case::escaped("\\exec sway\n", Some("\\exec sway\n"))]
    #[case::in_a_quote("echo 'exec sway'\n", Some("echo 'exec sway'\n"))]
    #[case::after_redirections(
        "exec 2>/dev/null {fd}>x &> log sway\n",
        Some("exec 2>/dev/null {fd}>x &> log sway\n")
    )]
    #[case::after_redirect_only_exec_on_same_line(
        "exec >log 2>&1; exec sway\n",
        Some("exec >log 2>&1; exec sway\n")
    )]
    #[case::the_second_line("export A=1\n  exec sway\n", Some("  exec sway\n"))]
    #[case::only_redirections("exec >log 2>&1\nexec 3<&- ; echo\n", None)]
    #[case::repeated_redirect_only_execs("exec >a; exec >b; exec >c\n", None)]
    #[case::alone("exec\nexec &\n", None)]
    #[case::in_a_comment("# exec sway\necho a # exec sway\n", None)]
    #[case::in_a_word("noexec sway\nexec_path=1\necho $exec\n", None)]
    fn finds_an_exec_word_in_a_misread_file(#[case] text: &str, #[case] expected: Option<&str>) {
        let text = format!("coproc true\n{text}");
        let expected = expected.map_or(Shown::NoExec, Shown::Unknown);
        assert_eq!(shown(&text), expected);
    }

    /// The fallback line scan handles `#` inside words/quotes, descriptor-closing redirections,
    /// and attached redirections without relying on the grammar scanner.
    #[rstest]
    #[case::hash_after_open_paren(
        "x=$(print (#i)a) && exec sway\n",
        Some("x=$(print (#i)a) && exec sway\n")
    )]
    #[case::hash_after_open_brace(
        "case $TERM { (linux) [ \"${#DISPLAY}\" = 0 ] && exec sway ;; }\n",
        Some("case $TERM { (linux) [ \"${#DISPLAY}\" = 0 ] && exec sway ;; }\n")
    )]
    #[case::hash_in_double_quotes(
        "let color = \"#fff\"; exec sway\n",
        Some("let color = \"#fff\"; exec sway\n")
    )]
    #[case::hash_in_single_quotes("echo '#'; exec sway\n", Some("echo '#'; exec sway\n"))]
    #[case::hash_in_backticks("echo `#`; exec sway\n", Some("echo `#`; exec sway\n"))]
    #[case::close_fd_out_with_program("exec 3>&- sway", Some("exec 3>&- sway"))]
    #[case::close_fd_in_with_program("exec 2<&- sway", Some("exec 2<&- sway"))]
    #[case::close_stdout_with_program("exec >&- sway", Some("exec >&- sway"))]
    #[case::close_fd_only("exec 3>&-", None)]
    #[case::heredoc_strip_tabs_only("exec <<-EOF\n", None)]
    #[case::heredoc_strip_tabs_with_program("exec <<-EOF sway\n", Some("exec <<-EOF sway\n"))]
    #[case::attached_stdout_redirect("exec>/dev/null sway", Some("exec>/dev/null sway"))]
    #[case::attached_stdin_redirect("exec</dev/null sway", Some("exec</dev/null sway"))]
    #[case::attached_combined_redirect("exec&>log sway", Some("exec&>log sway"))]
    #[case::attached_background_only("exec&", None)]
    #[case::attached_redirect_only("exec>/dev/null", None)]
    #[case::comment_after_separator("echo a;# exec sway\n", None)]
    #[case::comment_after_space("echo a # exec sway\n", None)]
    fn finds_an_exec_word_without_grammar(#[case] text: &str, #[case] expected: Option<&str>) {
        let actual = match exec_without_grammar(text.as_bytes()) {
            ExecPlacement::NoExec => None,
            ExecPlacement::Unknown { exec_line } => Some(&text[exec_line..]),
            ExecPlacement::Before(_) => panic!("exec_without_grammar never returns Before"),
        };
        assert_eq!(actual, expected);
    }

    proptest! {
        /// Neither the grammar scan nor the fallback scan panics or returns an out-of-bounds
        /// offset on arbitrary bytes.
        #[rstest]
        fn scan_never_panics_and_stays_in_bounds(bytes in prop::collection::vec(any::<u8>(), 0..256)) {
            for placement in [statement_before_exec(&bytes), exec_without_grammar(&bytes)] {
                match placement {
                    ExecPlacement::NoExec => {}
                    ExecPlacement::Before(at) | ExecPlacement::Unknown { exec_line: at } => {
                        prop_assert!(at <= bytes.len());
                    }
                }
            }
        }
    }

    /// What [`statement_before_exec`] found in a text, with offsets shown as the text that
    /// follows them.
    #[derive(Debug, PartialEq, Eq)]
    enum Shown<'a> {
        NoExec,
        Before(&'a str),
        Unknown(&'a str),
    }

    fn shown(text: &str) -> Shown<'_> {
        match statement_before_exec(text.as_bytes()) {
            ExecPlacement::NoExec => Shown::NoExec,
            ExecPlacement::Before(at) => Shown::Before(&text[at..]),
            ExecPlacement::Unknown { exec_line } => Shown::Unknown(&text[exec_line..]),
        }
    }
}
