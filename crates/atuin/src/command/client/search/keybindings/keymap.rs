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

    /// Resolve a key press: the key's own binding first, then, for a key that types a character,
    /// the `printable` wildcard binding. Returns `None` if neither has a rule whose condition
    /// matches.
    pub fn resolve_press(&self, key: &SingleKey, ctx: &EvalContext) -> Option<Action> {
        self.resolve(&KeyInput::Single(key.clone()), ctx).or_else(|| {
            key.text()?;
            self.resolve(&KeyInput::Single(SingleKey::printable()), ctx)
        })
    }

    /// Check if any binding starts with the given single key as the first key
    /// of a multi-key sequence. Used to detect pending multi-key sequences.
    pub fn has_sequence_starting_with(&self, prefix: &SingleKey) -> bool {
        self.bindings.keys().any(|ki| match ki {
            KeyInput::Sequence(keys) => keys.first() == Some(prefix),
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
    use rstest::{fixture, rstest};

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

    fn typed(s: &str) -> SingleKey {
        SingleKey::parse(s).unwrap()
    }

    #[fixture]
    fn printable_keymap() -> Keymap {
        let mut km = Keymap::new();
        km.bind(KeyInput::parse("printable").unwrap(), Action::ReturnSelectionWithKey);
        km
    }

    #[rstest]
    #[case::letter("a")]
    #[case::uppercase("Z")]
    #[case::punctuation("?")]
    #[case::space("space")]
    fn printable_binding_catches_keys_without_a_binding(
        printable_keymap: Keymap,
        #[case] key: &str,
    ) {
        assert_eq!(
            printable_keymap.resolve_press(&typed(key), &make_ctx(0, 0, 0, 10)),
            Some(Action::ReturnSelectionWithKey)
        );
    }

    #[rstest]
    #[case::ctrl("ctrl-a")]
    #[case::alt("alt-a")]
    #[case::super_key("super-a")]
    #[case::enter("enter")]
    #[case::tab("tab")]
    #[case::arrow("up")]
    #[case::function("f1")]
    fn printable_binding_leaves_other_keys_alone(printable_keymap: Keymap, #[case] key: &str) {
        assert_eq!(printable_keymap.resolve_press(&typed(key), &make_ctx(0, 0, 0, 10)), None);
    }

    #[rstest]
    fn a_key_with_its_own_binding_beats_printable(mut printable_keymap: Keymap) {
        printable_keymap.bind(KeyInput::parse("q").unwrap(), Action::Exit);
        let ctx = make_ctx(0, 0, 0, 10);

        assert_eq!(printable_keymap.resolve_press(&typed("q"), &ctx), Some(Action::Exit));
        assert_eq!(
            printable_keymap.resolve_press(&typed("w"), &ctx),
            Some(Action::ReturnSelectionWithKey)
        );
    }

    #[rstest]
    #[case::own_rule_matches(0, Action::Exit)]
    #[case::own_rule_does_not_match(3, Action::ReturnSelectionWithKey)]
    fn printable_falls_back_when_the_keys_own_rules_do_not_match(
        mut printable_keymap: Keymap,
        #[case] selected: usize,
        #[case] expected: Action,
    ) {
        printable_keymap.bind_conditional(KeyInput::parse("q").unwrap(), vec![KeyRule::when(
            ConditionAtom::ListAtStart,
            Action::Exit,
        )]);

        assert_eq!(
            printable_keymap.resolve_press(&typed("q"), &make_ctx(0, 0, selected, 10)),
            Some(expected)
        );
    }

    #[rstest]
    #[case::at_start(0, None)]
    #[case::moved(1, Some(Action::ReturnSelectionWithKey))]
    fn printable_binding_follows_its_condition(
        #[case] selected: usize,
        #[case] expected: Option<Action>,
    ) {
        let mut km = Keymap::new();
        km.bind_conditional(KeyInput::parse("printable").unwrap(), vec![KeyRule::when(
            ConditionExpr::Not(Box::new(ConditionAtom::ListAtStart.into())),
            Action::ReturnSelectionWithKey,
        )]);

        assert_eq!(km.resolve_press(&typed("a"), &make_ctx(0, 0, selected, 10)), expected);
    }
}
