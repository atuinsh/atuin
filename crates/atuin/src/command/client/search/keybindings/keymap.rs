use std::collections::HashMap;

use super::actions::Action;
use super::conditions::{ConditionExpr, EvalContext};
use super::key::{KeyInput, SingleKey};

/// A single rule within a keybinding: an optional condition and an action.
/// If the condition is `None`, the rule always matches.
#[derive(Debug, Clone)]
pub struct KeyRule {
    pub condition: Option<ConditionExpr>,
    pub action: Action,
}

/// A keybinding is an ordered list of rules. The first rule whose condition
/// matches (or has no condition) wins.
#[derive(Debug, Clone)]
pub struct KeyBinding {
    pub rules: Vec<KeyRule>,
}

/// A keymap is a collection of keybindings indexed by key input.
#[derive(Debug, Clone)]
pub struct Keymap {
    pub bindings: HashMap<KeyInput, KeyBinding>,
}

impl KeyRule {
    /// Create an unconditional rule.
    pub fn always(action: Action) -> Self {
        KeyRule {
            condition: None,
            action,
        }
    }

    /// Create a conditional rule. Accepts any type convertible to `ConditionExpr`,
    /// including bare `ConditionAtom` values.
    pub fn when(condition: impl Into<ConditionExpr>, action: Action) -> Self {
        KeyRule {
            condition: Some(condition.into()),
            action,
        }
    }
}

impl KeyBinding {
    /// Create a simple (unconditional) binding.
    pub fn simple(action: Action) -> Self {
        KeyBinding {
            rules: vec![KeyRule::always(action)],
        }
    }

    /// Create a conditional binding from a list of rules.
    pub fn conditional(rules: Vec<KeyRule>) -> Self {
        KeyBinding { rules }
    }
}

impl Keymap {
    /// Create an empty keymap.
    pub fn new() -> Self {
        Keymap {
            bindings: HashMap::new(),
        }
    }

    /// Bind a key input to a simple (unconditional) action.
    pub fn bind(&mut self, key: KeyInput, action: Action) {
        self.bindings.insert(key, KeyBinding::simple(action));
    }

    /// Bind a key input to a conditional set of rules.
    pub fn bind_conditional(&mut self, key: KeyInput, rules: Vec<KeyRule>) {
        self.bindings.insert(key, KeyBinding::conditional(rules));
    }

    /// Resolve a key input to an action given the current evaluation context.
    /// Returns `None` if the key has no binding or no rule's condition matches.
    pub fn resolve(&self, key: &KeyInput, ctx: &EvalContext) -> Option<Action> {
        let binding = self.bindings.get(key)?;
        for rule in &binding.rules {
            match &rule.condition {
                None => return Some(rule.action.clone()),
                Some(cond) if cond.evaluate(ctx) => return Some(rule.action.clone()),
                Some(_) => {}
            }
        }
        None
    }

    /// Check whether any non-noop binding starts with the given single key as
    /// the first key of a multi-key sequence. Sequences whose rules all map to
    /// `Action::Noop` are ignored so that disabling a sequence frees its first
    /// key.
    pub fn has_sequence_starting_with(&self, prefix: &SingleKey) -> bool {
        self.bindings.iter().any(|(ki, binding)| match ki {
            KeyInput::Sequence(keys) => {
                keys.first() == Some(prefix)
                    && binding.rules.iter().any(|rule| rule.action != Action::Noop)
            }
            KeyInput::Single(_) => false,
        })
    }

    /// Merge another keymap into this one. Keys from `other` override keys in `self`.
    #[allow(dead_code)]
    pub fn merge(&mut self, other: &Keymap) {
        for (key, binding) in &other.bindings {
            self.bindings.insert(key.clone(), binding.clone());
        }
    }
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::super::conditions::ConditionAtom;
    use super::*;

    fn make_ctx(cursor: usize, width: usize, selected: usize, len: usize) -> EvalContext {
        EvalContext {
            cursor_position: cursor,
            input_width: width,
            input_byte_len: width,
            selected_index: selected,
            results_len: len,
            original_input_empty: false,
            has_context: false,
            shell_up_key_binding: false,
        }
    }

    #[rstest]
    fn conditional_no_condition_matches_returns_none() {
        let mut keymap = Keymap::new();
        let key = KeyInput::parse("left").unwrap();
        // Only one rule with a condition that won't match
        keymap.bind_conditional(key.clone(), vec![KeyRule::when(
            ConditionAtom::CursorAtStart,
            Action::Exit,
        )]);

        // Cursor not at start → no match
        let ctx = make_ctx(3, 5, 0, 10);
        assert_eq!(keymap.resolve(&key, &ctx), None);
    }

    #[rstest]
    fn has_sequence_starting_with() {
        let mut keymap = Keymap::new();
        let seq = KeyInput::parse("g g").unwrap();
        keymap.bind(seq, Action::ScrollToTop);

        let g = SingleKey::parse("g").unwrap();
        assert!(keymap.has_sequence_starting_with(&g));

        let h = SingleKey::parse("h").unwrap();
        assert!(!keymap.has_sequence_starting_with(&h));
    }

    #[rstest]
    fn has_sequence_starting_with_ignores_noop_only_sequence() {
        let mut keymap = Keymap::new();
        keymap.bind(KeyInput::parse("d d").unwrap(), Action::Noop);
        keymap.bind(KeyInput::parse("d").unwrap(), Action::Delete);

        let d = SingleKey::parse("d").unwrap();
        assert!(!keymap.has_sequence_starting_with(&d));

        let ctx = make_ctx(0, 0, 0, 10);
        assert_eq!(keymap.resolve(&KeyInput::parse("d").unwrap(), &ctx), Some(Action::Delete));
    }

    #[rstest]
    fn has_sequence_starting_with_keeps_active_sibling_sequence() {
        let mut keymap = Keymap::new();
        keymap.bind(KeyInput::parse("d").unwrap(), Action::Delete);
        keymap.bind(KeyInput::parse("d d").unwrap(), Action::Noop);
        keymap.bind(KeyInput::parse("d w").unwrap(), Action::DeleteWordAfter);

        let d = SingleKey::parse("d").unwrap();
        assert!(keymap.has_sequence_starting_with(&d));

        let ctx = make_ctx(0, 0, 0, 10);
        assert_eq!(keymap.resolve(&KeyInput::parse("d d").unwrap(), &ctx), Some(Action::Noop));
        assert_eq!(
            keymap.resolve(&KeyInput::parse("d w").unwrap(), &ctx),
            Some(Action::DeleteWordAfter)
        );
    }

    #[rstest]
    fn has_sequence_starting_with_multiple_prefixes() {
        let mut keymap = Keymap::new();
        keymap.bind(KeyInput::parse("d d").unwrap(), Action::Noop);
        keymap.bind(KeyInput::parse("g g").unwrap(), Action::ScrollToTop);

        assert!(!keymap.has_sequence_starting_with(&SingleKey::parse("d").unwrap()));
        assert!(keymap.has_sequence_starting_with(&SingleKey::parse("g").unwrap()));
    }

    #[rstest]
    fn has_sequence_starting_with_conditional_noop() {
        let mut keymap = Keymap::new();
        keymap.bind_conditional(KeyInput::parse("d d").unwrap(), vec![
            KeyRule::when(ConditionAtom::ListAtStart, Action::Noop),
            KeyRule::always(Action::Noop),
        ]);
        keymap.bind_conditional(KeyInput::parse("g g").unwrap(), vec![
            KeyRule::when(ConditionAtom::ListAtStart, Action::Noop),
            KeyRule::always(Action::ScrollToTop),
        ]);

        assert!(!keymap.has_sequence_starting_with(&SingleKey::parse("d").unwrap()));
        assert!(keymap.has_sequence_starting_with(&SingleKey::parse("g").unwrap()));
    }

    #[rstest]
    fn single_key_noop_still_resolves() {
        let mut keymap = Keymap::new();
        let d = KeyInput::parse("d").unwrap();
        keymap.bind(d.clone(), Action::Noop);

        let ctx = make_ctx(0, 0, 0, 10);
        assert_eq!(keymap.resolve(&d, &ctx), Some(Action::Noop));
    }

    #[rstest]
    fn merge_preserves_unoverridden() {
        let mut base = Keymap::new();
        let key1 = KeyInput::parse("ctrl-c").unwrap();
        let key2 = KeyInput::parse("ctrl-d").unwrap();
        base.bind(key1.clone(), Action::ReturnOriginal);
        base.bind(key2.clone(), Action::DeleteCharAfter);

        let mut overlay = Keymap::new();
        overlay.bind(key1.clone(), Action::Exit);

        base.merge(&overlay);

        let ctx = make_ctx(0, 0, 0, 0);
        assert_eq!(base.resolve(&key1, &ctx), Some(Action::Exit));
        assert_eq!(base.resolve(&key2, &ctx), Some(Action::DeleteCharAfter));
    }
}
