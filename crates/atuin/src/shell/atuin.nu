# Source this in your ~/.config/nushell/config.nu
# minimum supported version = 0.93.0
module compat {
  export def --wrapped "random uuid -v 7" [...rest] { atuin uuid }
}
use (if not (
    (version).major > 0 or
    (version).minor >= 103
) { "compat" }) *

if 'ATUIN_SESSION' not-in $env or ('ATUIN_SHLVL' not-in $env) or ($env.ATUIN_SHLVL != ($env.SHLVL? | default "")) {
    $env.ATUIN_SESSION = (random uuid -v 7 | str replace -a "-" "")
    $env.ATUIN_SHLVL = ($env.SHLVL? | default "")
}
hide-env -i ATUIN_HISTORY_ID

if '__atuin_pty_proxy' not-in $env and 'ATUIN_PTY_PROXY_ACTIVE' in $env {
    # The pty-proxy preamble also sets this variable, but make sure it's set here,
    # so a manually started proxy still functions when `pty_proxy.enabled` is false.
    let status = (do -i { atuin __internal pty-proxy-active } | complete)
    let answer = if $status.exit_code == 0 {
        $status.stdout | str trim
    } else {
        ""
    }

    # Use a record rather than a plain string so the variable doesn't get exported
    # to child processes -- we want each child shell to perform its own detection.
    $env.__atuin_pty_proxy = { owns_tty: (
        if $answer == "1" {
            true
        } else if $answer == "0" {
            false
        } else {
            null
        }
    ) }
}

def _atuin_mark_output_start [] {
    if $env.__atuin_pty_proxy?.owns_tty? != true {
        return
    }

    if $env.__atuin_pty_proxy.needs_osc133_reset? == true {
        $env.__atuin_pty_proxy.needs_osc133_reset = false
        # Old pty-proxy will reset an in-progress capture on a `B` marker.
        # Always reset, even if there's no history ID, to avoid capturing a
        # filtered command.
        print -n $"(char -u '1b')]133;B(char bel)"
    }

    if 'ATUIN_HISTORY_ID' not-in $env or ($env.ATUIN_HISTORY_ID | is-empty) {
        return
    }

    if $env.ATUIN_PTY_PROXY_ACTIVE? == 1 {
        # Current pty-proxy is an older version that expects OSC 133; new
        # pty-proxy sets ATUIN_PTY_PROXY_ACTIVE to 2.
        print -n $"(char -u '1b')]133;C(char bel)"
    } else {
        print -n $"(char -u '1b')]18188735;C;($env.ATUIN_HISTORY_ID)(char bel)"
    }
}

def _atuin_mark_output_end [exit_code: int] {
    if $env.__atuin_pty_proxy?.owns_tty? != true {
        return
    }
    if 'ATUIN_HISTORY_ID' not-in $env or ($env.ATUIN_HISTORY_ID | is-empty) {
        return
    }

    if $env.ATUIN_PTY_PROXY_ACTIVE? == 1 {
        print -n $"(char -u '1b')]133;D;($exit_code);history_id=($env.ATUIN_HISTORY_ID)(char bel)"
    } else {
        print -n $"(char -u '1b')]18188735;D;($env.ATUIN_HISTORY_ID)(char bel)"
    }
}

# Magic token to make sure we don't record commands run by keybindings
let ATUIN_KEYBINDING_TOKEN = $"# (random uuid)"

# Nushell 0.115 added helix mode. This variable is used by the keybinding snippets.
let _atuin_has_helix_mode = (version).minor >= 115 or (version).major > 0

let _atuin_pre_execution = {||
    if ($nu | get history-enabled?) == false {
        return
    }
    let cmd = (commandline)
    if ($cmd | is-empty) {
        return
    }
    if not ($cmd | str starts-with $ATUIN_KEYBINDING_TOKEN) {
        $env.ATUIN_HISTORY_ID = (with-env { ATUIN_SHELL: nu } {
            atuin history start --hook -- $cmd | complete | get stdout | str trim
        })
        _atuin_mark_output_start
    }
}

let _atuin_pre_prompt = {||
    let last_exit = $env.LAST_EXIT_CODE
    if 'ATUIN_HISTORY_ID' not-in $env {
        return
    }
    _atuin_mark_output_end $last_exit
    if (version).minor >= 104 or (version).major > 0 {
        job spawn {
            ^atuin history end --hook $'--exit=($env.LAST_EXIT_CODE)' -- $env.ATUIN_HISTORY_ID | complete
        } | ignore
    } else {
        do { atuin history end --hook $'--exit=($last_exit)' -- $env.ATUIN_HISTORY_ID } | complete
    }
    hide-env -i ATUIN_HISTORY_ID
}

# Moves the cursor to column 0 of the prompt's first row after a search.
#
# A search that scrolls the screen leaves reedline to start a new prompt at the cursor, which is on
# the prompt's last row. Rows come from newlines in `PROMPT_COMMAND` and the command line, so a
# wrapped line or a multi-line indicator errs low: the prompt lands a row down, not over output.
def _atuin_cursor_to_prompt_start [
    before_cursor: string # The command line up to the cursor when the search started.
] {
    let prompt = match ($env.PROMPT_COMMAND? | describe) {
        "closure" => (try { do $env.PROMPT_COMMAND | into string } catch { "" }),
        "string" => $env.PROMPT_COMMAND,
        _ => "",
    }
    let rows = ($prompt + $before_cursor | split row "\n" | length) - 1
    if $rows > 0 {
        print -n $"(ansi --escape $'($rows)A')\r"
    }
}

def _atuin_search_cmd [...flags: string] {
    if (version).minor >= 106 or (version).major > 0 {
        [
            $ATUIN_KEYBINDING_TOKEN,
            ([
                `with-env { ATUIN_QUERY: (commandline), ATUIN_SHELL: nu } {`,
                    'let before_cursor = (commandline | split chars --grapheme-clusters | first (commandline get-cursor) | str join)',
                    ([
                        'let output = (run-external atuin search',
                        ($flags | append [--interactive] | each {|e| $'"($e)"'}),
                        'e>| str trim)',
                    ] | flatten | str join ' '),
                    # An empty result (return-original) keeps the command line as typed.
                    'if ($output | is-empty) {',
                    '} else if ($output | str starts-with "__atuin_accept__:") {',
                    'commandline edit --accept ($output | str replace "__atuin_accept__:" "")',
                    '} else {',
                    'commandline edit $output',
                    '}',
                    '_atuin_cursor_to_prompt_start $before_cursor',
                `}`,
            ] | flatten | str join "\n"),
        ]
    } else {
        [
            $ATUIN_KEYBINDING_TOKEN,
            ([
                `with-env { ATUIN_QUERY: (commandline) } {`,
                    'let before_cursor = (commandline | split chars --grapheme-clusters | first (commandline get-cursor) | str join);',
                    'commandline edit',
                    '(run-external atuin search',
                        ($flags | append [--interactive] | each {|e| $'"($e)"'}),
                    ' e>| str trim);',
                    '_atuin_cursor_to_prompt_start $before_cursor',
                `}`,
            ] | flatten | str join ' '),
        ]
    } | str join "\n"
}

$env.config = ($env | default {} config).config
$env.config = ($env.config | default {} hooks)
$env.config = (
    $env.config | upsert hooks (
        $env.config.hooks
        | upsert pre_execution (
            $env.config.hooks | get pre_execution? | default [] | append $_atuin_pre_execution)
        | upsert pre_prompt (
            $env.config.hooks | get pre_prompt? | default [] | append $_atuin_pre_prompt)
    )
)

$env.config = ($env.config | default [] keybindings)

if (version).minor >= 104 or (version).major > 0 {
    with-env { ATUIN_SHELL: nu } {
        job spawn {
            atuin __internal prepare-search-index | complete
        } | ignore
    }
}

if $env.__atuin_pty_proxy?.owns_tty? == true and $env.ATUIN_PTY_PROXY_ACTIVE? == 1 {
    # We're running in an old pty-proxy that expects OSC 133 markers. The outer
    # shell may have already sent a `C` marker, causing the proxy to start
    # capturing output. We need to clear this state before the first command's
    # output starts, or else the prompt and command itself will be erroneously
    # included in the output.
    $env.__atuin_pty_proxy.needs_osc133_reset = true
}
