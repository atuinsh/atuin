//! Collections that the standard library lacks.

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet, hash_map};
use std::hash::Hash;
use std::num::NonZeroUsize;
use std::time::Duration;

use tokio::time::Instant;

/// A hash map that forgets every entry once it holds `capacity` entries and a new key arrives.
///
/// It bounds the memory of a cache whose keys are never reported as gone, such as the handles
/// of windows that closed. Forgetting everything at once costs each key that comes back one
/// more miss, and doesn't require per-entry bookkeeping.
#[derive(Debug, Clone)]
pub struct ForgetfulMap<K, V> {
    entries: HashMap<K, V>,
    capacity: NonZeroUsize,
}

impl<K: Eq + Hash, V> ForgetfulMap<K, V> {
    /// An empty map that holds `capacity` entries at most.
    #[must_use]
    pub fn new(capacity: NonZeroUsize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.entries.get(key)
    }

    /// Returns the stored key that equals `key`, with its value.
    pub fn get_key_value<Q>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.entries.get_key_value(key)
    }

    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.entries.get_mut(key)
    }

    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.entries.contains_key(key)
    }

    /// Inserts `value` under `key`, and returns the value that `key` had.
    ///
    /// A new key forgets every other entry first when the map is full.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.make_room_for(&key);
        self.entries.insert(key, value)
    }

    /// Returns the value of `key`, which `value` makes when `key` has none.
    ///
    /// A new key forgets every other entry first when the map is full.
    pub fn get_or_insert_with(&mut self, key: K, value: impl FnOnce() -> V) -> &mut V {
        self.make_room_for(&key);
        self.entries.entry(key).or_insert_with(value)
    }

    /// Returns the value of `key`, creating an owned key and calling `value` only on a miss.
    ///
    /// Avoids cloning `key` when the map already holds it. A new key forgets every other entry
    /// first when the map is full.
    pub fn get_or_insert_with_cloned<Q>(&mut self, key: &Q, value: impl FnOnce() -> V) -> &mut V
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ToOwned<Owned = K> + ?Sized,
    {
        if self.entries.contains_key(key) {
            return self.entries.get_mut(key).expect("the key is present");
        }
        if self.entries.len() >= self.capacity.get() {
            self.entries.clear();
        }
        self.entries.entry(key.to_owned()).or_insert_with(value)
    }

    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.entries.remove(key)
    }

    /// Forgets every entry, and keeps the memory that the entries took.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    #[must_use]
    pub fn iter(&self) -> hash_map::Iter<'_, K, V> {
        self.entries.iter()
    }

    fn make_room_for(&mut self, key: &K) {
        if self.entries.len() >= self.capacity.get() && !self.entries.contains_key(key) {
            self.entries.clear();
        }
    }
}

/// A hash set that always holds at least one element.
///
/// It allocates only from the second element on. That saves memory where there are many sets and
/// most of them hold one element.
#[derive(Debug, Clone)]
pub enum NonEmptySet<T> {
    One(T),
    /// Boxed, so that a set that holds one element stays small.
    Many(Box<HashSet<T>>),
}

impl<T: Eq + Hash> NonEmptySet<T> {
    /// Add `value` to the set, if the set doesn't have it yet.
    pub fn insert(&mut self, value: T)
    where
        T: Copy,
    {
        match self {
            Self::One(one) if *one == value => {}
            Self::One(one) => *self = Self::Many(Box::new(HashSet::from([*one, value]))),
            Self::Many(many) => {
                many.insert(value);
            }
        }
    }

    pub fn contains(&self, value: &T) -> bool {
        match self {
            Self::One(one) => one == value,
            Self::Many(many) => many.contains(value),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        let (one, many) = match self {
            Self::One(one) => (Some(one), None),
            Self::Many(many) => (None, Some(many.iter())),
        };
        one.into_iter().chain(many.into_iter().flatten())
    }

    /// The set of what `f` returns for each element.
    #[must_use]
    pub fn map<U: Eq + Hash>(&self, mut f: impl FnMut(&T) -> U) -> NonEmptySet<U> {
        match self {
            Self::One(one) => NonEmptySet::One(f(one)),
            Self::Many(many) => NonEmptySet::Many(Box::new(many.iter().map(f).collect())),
        }
    }
}

/// How long a key stays paused after each kind of answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PausePolicy {
    /// The pause after an answer that took too long.
    pub slow: Duration,
    /// The pause after a call that wasn't answered, and after more slow answers in a row than
    /// [`max_slow`](Self::max_slow).
    pub silent: Duration,
    /// How many slow answers in a row get the [`slow`](Self::slow) pause.
    pub max_slow: u32,
}

/// The state of a paused key.
#[derive(Debug, Clone, Copy)]
struct Pause {
    until: Instant,
    /// How many answers in a row took too long.
    slow_answers: u32,
}

/// Keys that go without calls for a while after failing to answer or answering too slowly.
#[derive(Debug, Clone)]
pub struct Pauses<K> {
    policy: PausePolicy,
    paused: HashMap<K, Pause>,
}

impl<K: Eq + Hash> Pauses<K> {
    /// Creates an empty pause table governed by `policy`.
    #[must_use]
    pub fn new(policy: PausePolicy) -> Self {
        Self {
            policy,
            paused: HashMap::new(),
        }
    }

    /// Whether `key` is paused at `now`.
    #[must_use]
    pub fn is_paused<Q>(&self, key: &Q, now: Instant) -> bool
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.paused_key(key, now).is_some()
    }

    /// The stored key equal to `key` when `key` is paused at `now`.
    #[must_use]
    pub fn paused_key<Q>(&self, key: &Q, now: Instant) -> Option<&K>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.paused
            .get_key_value(key)
            .and_then(|(stored, pause)| (now < pause.until).then_some(stored))
    }

    /// Ends the pause of `key` and resets its row of slow answers.
    pub fn answered<Q>(&mut self, key: &Q)
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.paused.remove(key);
    }

    /// Pauses `key` for [`PausePolicy::silent`].
    pub fn not_answered<Q>(&mut self, key: &Q, now: Instant)
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ToOwned<Owned = K> + ?Sized,
    {
        let silent = self.policy.silent;
        self.pause(key, now, |pause| Pause {
            until: now + silent,
            ..pause
        });
    }

    /// Pauses `key` after an answer that took too long. A key that is slow again right after its
    /// pause can count as one that doesn't answer.
    pub fn answered_slowly<Q>(&mut self, key: &Q, now: Instant)
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ToOwned<Owned = K> + ?Sized,
    {
        let policy = self.policy;
        self.pause(key, now, |pause| {
            let slow_answers = pause.slow_answers.saturating_add(1);
            let length = if slow_answers > policy.max_slow {
                policy.silent
            } else {
                policy.slow
            };
            Pause {
                until: now + length,
                slow_answers,
            }
        });
    }

    /// Updates the pause of `key` with `change`, and drops pauses that ended a while ago.
    fn pause<Q>(&mut self, key: &Q, now: Instant, change: impl FnOnce(Pause) -> Pause)
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ToOwned<Owned = K> + ?Sized,
    {
        // A pause that ended within the last silence still counts the slow answers.
        let silent = self.policy.silent;
        self.paused.retain(|_, pause| now < pause.until + silent);
        if let Some(pause) = self.paused.get_mut(key) {
            *pause = change(*pause);
            return;
        }
        self.paused.insert(
            key.to_owned(),
            change(Pause {
                until: now,
                slow_answers: 0,
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::hash::{Hash, Hasher};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rstest::{fixture, rstest};

    use super::*;

    /// A key that counts how many times it is cloned.
    #[derive(Debug)]
    struct CountedKey {
        id: u32,
        clones: Arc<AtomicUsize>,
    }

    impl CountedKey {
        fn new(id: u32, clones: Arc<AtomicUsize>) -> Self {
            Self { id, clones }
        }
    }

    impl Clone for CountedKey {
        fn clone(&self) -> Self {
            self.clones.fetch_add(1, Ordering::Relaxed);
            Self {
                id: self.id,
                clones: Arc::clone(&self.clones),
            }
        }
    }

    impl PartialEq for CountedKey {
        fn eq(&self, other: &Self) -> bool {
            self.id == other.id
        }
    }

    impl Eq for CountedKey {}

    impl Hash for CountedKey {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.id.hash(state);
        }
    }

    const ONE: NonZeroUsize = NonZeroUsize::new(1).unwrap();
    const TWO: NonZeroUsize = NonZeroUsize::new(2).unwrap();

    #[rstest]
    fn a_new_key_in_a_full_map_forgets_the_others() {
        let mut map = ForgetfulMap::new(TWO);
        map.insert("a", 1);
        map.insert("b", 2);
        assert_eq!(map.insert("c", 3), None);
        assert_eq!(map.len(), 1);
        assert_eq!(map.get("a"), None);
        assert_eq!(map.get("c"), Some(&3));
    }

    #[rstest]
    fn a_known_key_in_a_full_map_keeps_the_others() {
        let mut map = ForgetfulMap::new(TWO);
        map.insert("a", 1);
        map.insert("b", 2);
        assert_eq!(map.insert("a", 10), Some(1));
        *map.get_or_insert_with("b", || 0) += 1;
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("a"), Some(&10));
        assert_eq!(map.get("b"), Some(&3));
    }

    #[rstest]
    fn clear_forgets_every_entry() {
        let mut map = ForgetfulMap::new(TWO);
        map.insert("a", 1);
        map.insert("b", 2);
        map.clear();
        assert!(map.is_empty());
        map.insert("c", 3);
        map.insert("d", 4);
        assert_eq!(map.len(), 2);
    }

    #[rstest]
    fn get_or_insert_with_makes_a_value_only_for_a_new_key() {
        let mut map = ForgetfulMap::new(ONE);
        assert_eq!(*map.get_or_insert_with("a", || 1), 1);
        assert_eq!(*map.get_or_insert_with("a", || 2), 1);
        assert_eq!(*map.get_or_insert_with("b", || 3), 3);
        assert!(!map.contains_key("a"));
    }

    #[rstest]
    fn get_or_insert_with_cloned_avoids_cloning_on_hit() {
        let clones = Arc::new(AtomicUsize::new(0));
        let key_a = CountedKey::new(1, Arc::clone(&clones));
        let key_b = CountedKey::new(2, Arc::clone(&clones));
        let mut map = ForgetfulMap::new(ONE);

        assert_eq!(*map.get_or_insert_with_cloned(&key_a, || 10), 10);
        assert_eq!(clones.load(Ordering::Relaxed), 1);

        *map.get_or_insert_with_cloned(&key_a, || 99) += 5;
        assert_eq!(clones.load(Ordering::Relaxed), 1);
        assert_eq!(map.get(&key_a), Some(&15));

        assert_eq!(*map.get_or_insert_with_cloned(&key_b, || 20), 20);
        assert_eq!(clones.load(Ordering::Relaxed), 2);
        assert!(!map.contains_key(&key_a));

        // Also supports borrowed key types such as `&str` for `ForgetfulMap<String, _>`.
        let mut strings: ForgetfulMap<String, usize> = ForgetfulMap::new(TWO);
        assert_eq!(*strings.get_or_insert_with_cloned("alpha", || 1), 1);
        assert_eq!(*strings.get_or_insert_with_cloned("alpha", || 2), 1);
    }

    #[rstest]
    #[case::one(&[1], &[1])]
    #[case::one_twice(&[1, 1], &[1])]
    #[case::many(&[1, 2, 1, 3, 2], &[1, 2, 3])]
    fn non_empty_set_holds_each_element_once(#[case] inserted: &[u32], #[case] expected: &[u32]) {
        let mut set = NonEmptySet::One(inserted[0]);
        for &value in &inserted[1..] {
            set.insert(value);
        }

        let sorted = |set: &NonEmptySet<u32>| {
            let mut elements: Vec<_> = set.iter().copied().collect();
            elements.sort_unstable();
            elements
        };
        assert_eq!(sorted(&set), expected);
        assert!(expected.iter().all(|value| set.contains(value)));
        assert!(!set.contains(&4));
        let tens: Vec<_> = expected.iter().map(|value| value * 10).collect();
        assert_eq!(sorted(&set.map(|value| value * 10)), tens);
    }

    const SLOW: Duration = Duration::from_secs(1);
    const SILENT: Duration = Duration::from_secs(5);

    #[fixture]
    fn pauses() -> Pauses<String> {
        Pauses::new(PausePolicy {
            slow: SLOW,
            silent: SILENT,
            max_slow: 1,
        })
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn a_second_slow_answer_in_a_row_silences_the_key(mut pauses: Pauses<String>) {
        pauses.answered_slowly(":1.1", Instant::now());
        assert!(pauses.is_paused(":1.1", Instant::now()));
        assert_eq!(pauses.paused_key(":1.1", Instant::now()).map(String::as_str), Some(":1.1"));
        tokio::time::advance(SLOW).await;
        assert!(!pauses.is_paused(":1.1", Instant::now()));
        assert_eq!(pauses.paused_key(":1.1", Instant::now()), None);
        pauses.answered_slowly(":1.1", Instant::now());
        tokio::time::advance(SLOW).await;
        assert!(pauses.is_paused(":1.1", Instant::now()), "the second pause is a silence");
        tokio::time::advance(SILENT - SLOW).await;
        assert!(!pauses.is_paused(":1.1", Instant::now()));
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn an_answer_in_time_ends_the_row_of_slow_answers(mut pauses: Pauses<String>) {
        pauses.answered_slowly(":1.1", Instant::now());
        tokio::time::advance(SLOW).await;
        pauses.answered(":1.1");
        pauses.answered_slowly(":1.1", Instant::now());
        tokio::time::advance(SLOW).await;
        assert!(!pauses.is_paused(":1.1", Instant::now()));
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn a_pause_that_ended_long_ago_forgets_its_slow_answers(mut pauses: Pauses<String>) {
        pauses.answered_slowly(":1.1", Instant::now());
        tokio::time::advance(SLOW + SILENT).await;
        pauses.answered_slowly(":1.1", Instant::now());
        tokio::time::advance(SLOW).await;
        assert!(!pauses.is_paused(":1.1", Instant::now()), "the second pause is a slow one");
    }

    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn updating_an_existing_pause_does_not_clone_the_key() {
        let clones = Arc::new(AtomicUsize::new(0));
        let key = CountedKey::new(7, Arc::clone(&clones));
        let mut pauses = Pauses::new(PausePolicy {
            slow: SLOW,
            silent: SILENT,
            max_slow: 2,
        });

        pauses.answered_slowly(&key, Instant::now());
        assert_eq!(clones.load(Ordering::Relaxed), 1);

        tokio::time::advance(SLOW).await;
        pauses.answered_slowly(&key, Instant::now());
        assert_eq!(clones.load(Ordering::Relaxed), 1);

        pauses.not_answered(&key, Instant::now());
        assert_eq!(clones.load(Ordering::Relaxed), 1);
        assert_eq!(pauses.paused_key(&key, Instant::now()), Some(&key));
    }
}
