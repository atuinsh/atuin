//! The kinds of hook that Atuin gives a harness, and the changes that setup makes to them.

/// Which of Atuin's hooks a harness runs, or should run. The default is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HookSet {
    /// The hooks that record what the agent runs and tell Atuin about its sessions.
    pub history: bool,
    /// The hook that runs for each prompt that the user submits, which adds recent desktop
    /// activity to the prompt.
    ///
    /// The plugins for Amp, Hermes, OpenCode, and Pi carry a prompt hook of their own, which comes
    /// and goes with [`Self::history`]. `prompt` is false for those harnesses.
    pub prompt: bool,
}

impl HookSet {
    pub const NONE: Self = Self {
        history: false,
        prompt: false,
    };

    pub const HISTORY: Self = Self {
        history: true,
        prompt: false,
    };

    pub const PROMPT: Self = Self {
        history: false,
        prompt: true,
    };

    pub const ALL: Self = Self {
        history: true,
        prompt: true,
    };

    #[must_use]
    pub const fn is_empty(self) -> bool {
        !self.history && !self.prompt
    }

    /// The hooks that are in both `self` and `other`.
    #[must_use]
    pub const fn within(self, other: Self) -> Self {
        Self {
            history: self.history && other.history,
            prompt: self.prompt && other.prompt,
        }
    }
}

/// What [`Harness::change_hooks`](super::Harness::change_hooks) does to one of Atuin's hooks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookChange {
    /// Puts the hook in, written for this `atuin`. A hook that another `atuin` wrote is replaced.
    Install,
    Remove,
    /// Leaves the hook as it is, whether it's in or out.
    Keep,
}

/// What [`Harness::change_hooks`](super::Harness::change_hooks) does to each of Atuin's hooks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HookChanges {
    pub history: HookChange,
    pub prompt: HookChange,
}

impl HookChanges {
    /// The changes that leave both hooks as they are.
    pub const KEEP: Self = Self {
        history: HookChange::Keep,
        prompt: HookChange::Keep,
    };

    /// The changes that make a harness run exactly `hooks`, each written for this `atuin`.
    #[must_use]
    pub const fn exactly(hooks: HookSet) -> Self {
        Self {
            history: if hooks.history {
                HookChange::Install
            } else {
                HookChange::Remove
            },
            prompt: if hooks.prompt {
                HookChange::Install
            } else {
                HookChange::Remove
            },
        }
    }

    /// The hooks that a harness runs after these changes, if it ran `before` and offers both
    /// hooks.
    #[must_use]
    pub const fn after(self, before: HookSet) -> HookSet {
        HookSet {
            history: match self.history {
                HookChange::Install => true,
                HookChange::Remove => false,
                HookChange::Keep => before.history,
            },
            prompt: match self.prompt {
                HookChange::Install => true,
                HookChange::Remove => false,
                HookChange::Keep => before.prompt,
            },
        }
    }
}
