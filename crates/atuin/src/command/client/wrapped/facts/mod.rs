//! Facts that Wrapped scenes are built from.

use atuin_client::settings::Settings;
use atuin_history::stats::{interesting_command, strip_leading_env_vars};

use self::activity::Activity;
use self::history::HistoryFacts;
use self::manners::{MannersTally, SlangTally};
use self::threads::ThreadFacts;
use super::period::WrappedYear;

pub mod activity;
pub mod counted;
pub mod history;
pub mod load;
pub mod manners;
#[cfg(feature = "ai")]
mod prompt_text;
pub mod sample;
#[cfg(feature = "ai")]
pub mod thread_commands;
#[cfg(feature = "ai")]
mod thread_title;
pub mod threads;
pub mod typo;

/// Everything that the scenes show, computed once.
#[derive(Debug, Clone)]
pub struct Facts {
    pub year: WrappedYear,
    pub history: HistoryFacts,
    /// `None` without the `ai` feature, without a threads database, or without threads in the year.
    pub threads: Option<ThreadFacts>,
    pub manners: Option<MannersTally>,
    pub slang: Option<SlangTally>,
    /// When in the day the user ran commands and wrote prompts.
    pub activity: Activity,
}

/// The exit code of a command whose exit wasn't recorded.
const UNKNOWN_EXIT: i64 = -1;

/// The program that `command` runs, past any leading `FOO=bar` assignments and any
/// `stats.common_prefix`, or an empty string if `command` doesn't start with a program.
fn program<'a>(settings: &Settings, command: &'a str) -> &'a str {
    let word = interesting_command(settings, strip_leading_env_vars(command.trim()))
        .split_whitespace()
        .next()
        .unwrap_or_default();
    // A shell ends a word at an unquoted operator. For example, `git;` runs `git`.
    word.split(['|', '&', ';', '<', '>', '(', ')']).next().unwrap_or_default()
}

/// The program of `command` with its subcommand when the program is one of
/// `stats.common_subcommands`, past any leading `FOO=bar` assignments.
fn program_with_subcommand<'a>(settings: &Settings, command: &'a str) -> &'a str {
    interesting_command(settings, strip_leading_env_vars(command.trim()))
}
