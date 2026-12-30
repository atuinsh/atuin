//! Provides a patched version of bash-preexec.
//!
//! Certain versions of VTE break bash-preexec on Bash >= 5.3 due to an issue with PS0 handling.
//! This module provides a patched version of bash-preexec that uses the old, non-PS0 mechanism with
//! these broken VTE versions. See <https://github.com/atuinsh/atuin/issues/3456>.

const VENDORED: &str = include_trimmed!("../../vendor/bash-preexec/bash-preexec.sh");

/// The part of bash-preexec that picks the PS0 hook on Bash >= 5.3.
const ANCHOR: &str = r"
if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 3) )); then
    __bp_hook_preexec_proc=__bp_hook_preexec_into_ps0
";

/// Spliced in right after [`ANCHOR`].
///
/// The `TERM` patterns are the ones `vte.sh` checks before doing anything, unchanged across every
/// VTE release from 0.77.0 through 0.84.1.
const PATCH: &str = r"
    # atuin patch: use the DEBUG trap instead on VTE versions that break bash-preexec's PS0 hook
    # (https://github.com/atuinsh/atuin/issues/3456). Only do this for `$TERM`s that vte.sh runs on.
    if [[ ${TERM-} == xterm* || ${TERM-} == vte* || ${TERM-} == gnome* ]] &&
       [[ ${VTE_VERSION-} =~ ^[1-9][0-9]*$ ]] &&
       (( VTE_VERSION >= 7790 && VTE_VERSION < 8401 &&
          !(VTE_VERSION >= 8204 && VTE_VERSION < 8300) ))
    then
        __bp_hook_preexec_proc=__bp_hook_preexec_into_debug
    fi
";

/// The script before and after [`ANCHOR`].
const PARTS: [&str; 2] = const_format::str_split!(VENDORED, ANCHOR);

/// The patched version of bash-preexec.
pub const PATCHED: &str = const_format::concatcp!(PARTS[0], ANCHOR, PATCH, PARTS[1]);

#[cfg(all(test, unix))]
mod tests {
    use rstest::rstest;

    use super::PATCH;

    /// Runs [`PATCH`] as it would run in bash-preexec's bash >= 5.3 branch. The test doesn't
    /// include the [`super::ANCHOR`] itself, since it opens that branch and the host bash may be
    /// < 5.3.
    #[rstest]
    #[case::unset(Some("xterm-256color"), None, "ps0")]
    #[case::empty(Some("xterm-256color"), Some(""), "ps0")]
    #[case::garbage(Some("xterm-256color"), Some("a[$(echo pwned >&2)]"), "ps0")]
    #[case::before_termprops(Some("xterm-256color"), Some("7600"), "ps0")]
    #[case::first_broken(Some("xterm-256color"), Some("7790"), "debug")]
    #[case::broken_0_80(Some("xterm-256color"), Some("8005"), "debug")]
    #[case::last_broken_0_82(Some("xterm-256color"), Some("8203"), "debug")]
    #[case::fixed_0_82(Some("xterm-256color"), Some("8204"), "ps0")]
    #[case::dev_0_83(Some("xterm-256color"), Some("8391"), "debug")]
    #[case::broken_0_84(Some("xterm-256color"), Some("8400"), "debug")]
    #[case::fixed_0_84(Some("xterm-256color"), Some("8401"), "ps0")]
    #[case::newer(Some("xterm-256color"), Some("8600"), "ps0")]
    #[case::vte_term(Some("vte-256color"), Some("8400"), "debug")]
    #[case::gnome_term(Some("gnome"), Some("8400"), "debug")]
    #[case::tmux_term(Some("tmux-256color"), Some("8400"), "ps0")]
    #[case::screen_term(Some("screen"), Some("8400"), "ps0")]
    #[case::empty_term(Some(""), Some("8400"), "ps0")]
    #[case::unset_term(None, Some("8400"), "ps0")]
    fn old_vte_uses_debug_trap(
        #[case] term: Option<&str>,
        #[case] vte_version: Option<&str>,
        #[case] expected: &str,
    ) {
        let script = format!(
            "__bp_hook_preexec_proc=__bp_hook_preexec_into_ps0\n{PATCH}echo \
             \"$__bp_hook_preexec_proc\""
        );
        let mut cmd = std::process::Command::new("bash");
        cmd.args(["--norc", "--noprofile", "-c", &script]);
        for (name, value) in [("VTE_VERSION", vte_version), ("TERM", term)] {
            match value {
                Some(v) => cmd.env(name, v),
                None => cmd.env_remove(name),
            };
        }
        let out = cmd.output().expect("failed to run bash");
        assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("__bp_hook_preexec_into_{expected}\n")
        );
    }
}
