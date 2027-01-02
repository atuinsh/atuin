//! Multi-literal prefilter that locates candidate secret patterns with SIMD packed searchers and
//! Aho-Corasick automata.

use std::collections::BTreeMap;
use std::ops::ControlFlow;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind, packed};

use super::{Literals, Pattern};

/// Teddy's `packed::Searcher` skips construction above 64 patterns.
const TEDDY_MAX_PATTERNS: usize = 64;

/// Shorter needles use 2-byte or 3-byte Teddy masks, which stay faster with fewer needles per
/// searcher on both x86-64 and aarch64.
const TEDDY_SHORT_MAX_PATTERNS: usize = 32;

/// Separating needles shorter than 4 bytes allows the larger buckets to use 4-byte SIMD masks.
const TEDDY_LONG_MIN_LEN: usize = 4;

/// Inline bitset capacity in 64-bit words, covering up to 256 patterns without heap allocation.
const INLINE_WORDS: usize = 4;

/// A candidate pattern reached by matching one prefilter needle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    pattern_idx: usize,
    /// True when the matched needle is a shorter substring of the pattern's declared literal.
    /// Callers check [`Literals::could_match`] before compiling the pattern's regex so near-misses
    /// never trigger extra regex compilation.
    verify_literal: bool,
}

/// Bitset of pattern indices already visited during one scan.
enum PatternSet {
    Inline([u64; INLINE_WORDS]),
    Heap(Vec<u64>),
}

impl PatternSet {
    fn new(pattern_count: usize) -> Self {
        let words = pattern_count.div_ceil(64);
        if words <= INLINE_WORDS {
            Self::Inline([0; INLINE_WORDS])
        } else {
            Self::Heap(vec![0; words])
        }
    }

    fn insert(&mut self, index: usize) -> bool {
        let word = index / 64;
        let bit = 1u64 << (index % 64);
        let slot = match self {
            Self::Inline(words) => &mut words[word],
            Self::Heap(words) => &mut words[word],
        };
        let fresh = (*slot & bit) == 0;
        *slot |= bit;
        fresh
    }
}

struct PackedBucket {
    searcher: packed::Searcher,
    targets: Vec<Box<[Target]>>,
}

enum ExactMatcher {
    Empty,
    Packed(Vec<PackedBucket>),
    AhoCorasick {
        searcher: AhoCorasick,
        targets: Vec<Box<[Target]>>,
    },
}

struct CiMatcher {
    searcher: AhoCorasick,
    targets: Vec<Box<[usize]>>,
}

/// Compiled multi-literal prefilter over a fixed slice of [`Pattern`]s.
pub(super) struct LiteralPrefilter {
    pattern_count: usize,
    exact: ExactMatcher,
    ci: Option<CiMatcher>,
    always: Box<[usize]>,
}

impl LiteralPrefilter {
    /// Builds a prefilter from `patterns`, preserving exact pattern indices in iteration order.
    pub(super) fn new<'a>(patterns: impl IntoIterator<Item = &'a Pattern>) -> Self {
        Self::build(patterns, true)
    }

    fn build<'a>(patterns: impl IntoIterator<Item = &'a Pattern>, allow_packed: bool) -> Self {
        let mut pattern_count = 0usize;
        let mut exact_entries: Vec<(&'static str, usize)> = Vec::new();
        let mut ci_map: BTreeMap<&'static str, Vec<usize>> = BTreeMap::new();
        let mut always: Vec<usize> = Vec::new();

        for (pattern_idx, pattern) in patterns.into_iter().enumerate() {
            pattern_count = pattern_idx + 1;
            match pattern.literals {
                Literals::Exact(needles) => {
                    if needles.is_empty() || needles.contains(&"") {
                        always.push(pattern_idx);
                    } else {
                        for &needle in needles {
                            exact_entries.push((needle, pattern_idx));
                        }
                    }
                }
                Literals::AsciiCaseInsensitive(needles) => {
                    if needles.is_empty() || needles.contains(&"") {
                        always.push(pattern_idx);
                    } else {
                        for &needle in needles {
                            let list = ci_map.entry(needle).or_default();
                            if !list.contains(&pattern_idx) {
                                list.push(pattern_idx);
                            }
                        }
                    }
                }
                Literals::None => always.push(pattern_idx),
            }
        }

        let exact = build_exact_matcher(&exact_entries, allow_packed);
        let ci = build_ci_matcher(ci_map);

        Self {
            pattern_count,
            exact,
            ci,
            always: always.into_boxed_slice(),
        }
    }

    /// Calls `visit(pattern_idx, verify_literal)` at most once for every pattern whose literal can
    /// occur in `haystack`.
    ///
    /// Stops immediately if `visit` returns [`ControlFlow::Break`].
    pub(super) fn find_candidates<B>(
        &self,
        haystack: &str,
        mut visit: impl FnMut(usize, bool) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        let mut seen = PatternSet::new(self.pattern_count);

        for &pattern_idx in &self.always {
            if seen.insert(pattern_idx)
                && let ControlFlow::Break(value) = visit(pattern_idx, false)
            {
                return ControlFlow::Break(value);
            }
        }

        match &self.exact {
            ExactMatcher::Empty => {}
            ExactMatcher::Packed(buckets) => {
                let bytes = haystack.as_bytes();
                for bucket in buckets {
                    let mut pos = 0;
                    while pos < bytes.len() {
                        let Some(mat) = bucket.searcher.find_in(bytes, (pos..bytes.len()).into())
                        else {
                            break;
                        };
                        for &target in &bucket.targets[mat.pattern().as_usize()] {
                            if seen.insert(target.pattern_idx)
                                && let ControlFlow::Break(value) =
                                    visit(target.pattern_idx, target.verify_literal)
                            {
                                return ControlFlow::Break(value);
                            }
                        }
                        // Minimal needles are substring-free, so no other needle in this bucket
                        // can begin at `mat.start()`. Advancing by one byte preserves overlapping
                        // matches that start inside `mat`.
                        pos = mat.start() + 1;
                    }
                }
            }
            ExactMatcher::AhoCorasick { searcher, targets } => {
                for mat in searcher.find_overlapping_iter(haystack) {
                    for &target in &targets[mat.pattern().as_usize()] {
                        if seen.insert(target.pattern_idx)
                            && let ControlFlow::Break(value) =
                                visit(target.pattern_idx, target.verify_literal)
                        {
                            return ControlFlow::Break(value);
                        }
                    }
                }
            }
        }

        if let Some(ci) = &self.ci {
            for mat in ci.searcher.find_overlapping_iter(haystack) {
                for &pattern_idx in &ci.targets[mat.pattern().as_usize()] {
                    if seen.insert(pattern_idx)
                        && let ControlFlow::Break(value) = visit(pattern_idx, false)
                    {
                        return ControlFlow::Break(value);
                    }
                }
            }
        }

        ControlFlow::Continue(())
    }
}

/// A minimal exact literal paired with the patterns it can trigger.
type NeedleEntry = (&'static str, Box<[Target]>);

/// Necessary byte-presence bitmask for fast substring rejection.
///
/// If `needle.contains(shorter)`, every byte `b` in `shorter` occurs in `needle`, so
/// `(byte_mask(shorter) & !byte_mask(needle)) == 0`.
fn byte_mask(s: &str) -> u128 {
    let mut mask = 0u128;
    for b in s.bytes() {
        mask |= 1u128 << (b & 0x7f);
    }
    mask
}

/// Deduplicates `exact_entries` and collapses any needle that contains a shorter exact needle.
///
/// The returned `(needle, targets)` list is substring-free, so two needles never match at the same
/// starting offset.
fn minimize_exact_needles(exact_entries: &[(&'static str, usize)]) -> Vec<NeedleEntry> {
    let mut unique: Vec<&'static str> = exact_entries.iter().map(|&(needle, _)| needle).collect();
    unique.sort_unstable_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
    unique.dedup();

    let mut minimal: Vec<(&'static str, u128)> = Vec::with_capacity(unique.len());
    let mut needle_map: BTreeMap<&'static str, (usize, bool)> = BTreeMap::new();
    for needle in unique {
        let mask = byte_mask(needle);
        let subsuming = minimal.iter().position(|&(shorter, shorter_mask)| {
            shorter.len() < needle.len() && (shorter_mask & !mask) == 0 && needle.contains(shorter)
        });
        let mapping = if let Some(minimal_idx) = subsuming {
            (minimal_idx, true)
        } else {
            let minimal_idx = minimal.len();
            minimal.push((needle, mask));
            (minimal_idx, false)
        };
        needle_map.insert(needle, mapping);
    }

    let mut grouped: Vec<Vec<Target>> = vec![Vec::new(); minimal.len()];
    for &(needle, pattern_idx) in exact_entries {
        let &(minimal_idx, verify_literal) =
            needle_map.get(needle).expect("every exact needle is covered by a minimal needle");
        let targets = &mut grouped[minimal_idx];
        if let Some(existing) = targets.iter_mut().find(|t| t.pattern_idx == pattern_idx) {
            existing.verify_literal &= verify_literal;
        } else {
            targets.push(Target {
                pattern_idx,
                verify_literal,
            });
        }
    }

    minimal
        .into_iter()
        .zip(grouped)
        .map(|((needle, _), targets)| (needle, targets.into_boxed_slice()))
        .collect()
}

fn build_exact_matcher(
    exact_entries: &[(&'static str, usize)],
    allow_packed: bool,
) -> ExactMatcher {
    if exact_entries.is_empty() {
        return ExactMatcher::Empty;
    }

    let minimal = minimize_exact_needles(exact_entries);
    if allow_packed && let Some(buckets) = build_packed_buckets(&minimal) {
        return ExactMatcher::Packed(buckets);
    }

    let (needles, targets): (Vec<&'static str>, Vec<Box<[Target]>>) = minimal.into_iter().unzip();
    let searcher = AhoCorasickBuilder::new()
        .match_kind(MatchKind::Standard)
        .build(needles)
        .expect("exact literal prefilter automaton builds");
    ExactMatcher::AhoCorasick { searcher, targets }
}

/// Splits minimal exact needles into Teddy-sized buckets.
///
/// Short needles go in their own buckets so longer needles keep 4-byte SIMD masks. Long needles
/// are sorted lexicographically and dealt round-robin across buckets so shared prefixes and case
/// ranges spread evenly across Teddy's hash buckets.
fn build_packed_buckets(minimal: &[NeedleEntry]) -> Option<Vec<PackedBucket>> {
    let mut short: Vec<NeedleEntry> = Vec::new();
    let mut long: Vec<NeedleEntry> = Vec::new();

    for (needle, targets) in minimal {
        if needle.len() < TEDDY_LONG_MIN_LEN {
            short.push((*needle, targets.clone()));
        } else {
            long.push((*needle, targets.clone()));
        }
    }

    let mut raw_buckets: Vec<Vec<NeedleEntry>> = Vec::new();

    if !short.is_empty() {
        short.sort_unstable_by_key(|&(needle, _)| needle);
        let count = short.len().div_ceil(TEDDY_SHORT_MAX_PATTERNS);
        let mut split: Vec<Vec<NeedleEntry>> = vec![Vec::new(); count];
        for (i, item) in short.into_iter().enumerate() {
            split[i % count].push(item);
        }
        raw_buckets.extend(split);
    }

    if !long.is_empty() {
        long.sort_unstable_by_key(|&(needle, _)| needle);
        let count = long.len().div_ceil(TEDDY_MAX_PATTERNS);
        let mut split: Vec<Vec<NeedleEntry>> = vec![Vec::new(); count];
        for (i, item) in long.into_iter().enumerate() {
            split[i % count].push(item);
        }
        raw_buckets.extend(split);
    }

    let mut buckets = Vec::with_capacity(raw_buckets.len());
    for entries in raw_buckets {
        let (needles, targets): (Vec<&'static str>, Vec<Box<[Target]>>) =
            entries.into_iter().unzip();
        let searcher = packed::Searcher::new(needles)?;
        buckets.push(PackedBucket { searcher, targets });
    }
    Some(buckets)
}

fn build_ci_matcher(ci_map: BTreeMap<&'static str, Vec<usize>>) -> Option<CiMatcher> {
    if ci_map.is_empty() {
        return None;
    }
    let (needles, targets): (Vec<&'static str>, Vec<Box<[usize]>>) =
        ci_map.into_iter().map(|(needle, ids)| (needle, ids.into_boxed_slice())).unzip();
    let searcher = AhoCorasickBuilder::new()
        .ascii_case_insensitive(true)
        .match_kind(MatchKind::Standard)
        .build(needles)
        .expect("case-insensitive literal prefilter automaton builds");
    Some(CiMatcher { searcher, targets })
}

#[cfg(test)]
mod tests {
    use std::ops::ControlFlow;

    use rstest::rstest;

    use super::{ExactMatcher, LiteralPrefilter};
    use crate::secrets::{Literals, Pattern, SECRET_PATTERNS, vendors};

    fn collect_verified(
        prefilter: &LiteralPrefilter,
        patterns: &[&Pattern],
        haystack: &str,
    ) -> Vec<usize> {
        let mut matched = Vec::new();
        let _ = prefilter.find_candidates::<()>(haystack, |idx, verify_literal| {
            if !verify_literal || patterns[idx].literals.could_match(haystack) {
                matched.push(idx);
            }
            ControlFlow::Continue(())
        });
        matched.sort_unstable();
        matched
    }

    fn collect_linear(patterns: &[&Pattern], haystack: &str) -> Vec<usize> {
        patterns
            .iter()
            .enumerate()
            .filter_map(|(idx, pattern)| pattern.literals.could_match(haystack).then_some(idx))
            .collect()
    }

    #[rstest]
    #[case::empty("")]
    #[case::single_byte("a")]
    #[case::ordinary("cargo test --workspace")]
    #[case::overlap_short_and_long(":AAKIAIOSFODNN7EXAMPLE")]
    #[case::overlap_same_length(concat!("dap", "ico-", "4pj8YwmQ1P8hhcyacWj8fByFWR92QCYX"))]
    #[case::overlap_xox_xai("xoxai-abc")]
    #[case::overlap_xox_xapp("xoxapp-1")]
    #[case::subsumed_after_near_miss("flask-restful then sk-ant-api03-xyz")]
    #[case::subsumed_xoxb_after_xox("xox then xoxb-123")]
    #[case::subsumed_v1_0("v1.0-abc")]
    #[case::subsumed_atlas("abc.atlasv1.def")]
    #[case::mixed_case_ci_header("curl -H 'X-VaUlT-tOkEn: s.abc123456' :8200")]
    #[case::upper_ci_header("X-CONSUL-TOKEN: 00000000")]
    #[case::lower_ci_header("x-nomad-token: 00000000")]
    #[case::near_miss_flask("pip install flask-restful-swagger")]
    #[case::repeated_short_needle(&"/B".repeat(256))]
    fn prefilter_matches_linear_scan_on_both_backends(
        #[values(true, false)] allow_packed: bool,
        #[case] input: &str,
    ) {
        let patterns: Vec<&Pattern> =
            SECRET_PATTERNS.iter().chain(vendors::VENDOR_PATTERNS).collect();
        let prefilter = LiteralPrefilter::build(patterns.iter().copied(), allow_packed);
        assert_eq!(
            collect_verified(&prefilter, &patterns, input),
            collect_linear(&patterns, input),
            "allow_packed={allow_packed} input={input:?}"
        );
    }

    #[rstest]
    fn packed_and_fallback_both_cover_every_history_pattern_test(
        #[values(true, false)] allow_packed: bool,
    ) {
        let patterns: Vec<&Pattern> =
            SECRET_PATTERNS.iter().chain(vendors::VENDOR_PATTERNS).collect();
        let prefilter = LiteralPrefilter::build(patterns.iter().copied(), allow_packed);
        for (idx, pattern) in patterns.iter().enumerate() {
            for test in pattern.tests {
                let got = collect_verified(&prefilter, &patterns, test.input);
                assert!(
                    got.contains(&idx),
                    "allow_packed={allow_packed} missed pattern {} on {:?}",
                    pattern.name,
                    test.input
                );
                assert_eq!(got, collect_linear(&patterns, test.input));
            }
        }
    }

    #[rstest]
    fn same_bucket_overlapping_needles_are_both_found(#[values(true, false)] allow_packed: bool) {
        static PATTERNS: &[Pattern] = &[
            Pattern {
                name: "first",
                regex: "(?<secret>abcd)",
                prefilter: None,
                literals: Literals::Exact(&["abcd"]),
                tests: &[],
            },
            Pattern {
                name: "second",
                regex: "(?<secret>cdef)",
                prefilter: None,
                literals: Literals::Exact(&["cdef"]),
                tests: &[],
            },
        ];
        let refs: Vec<&Pattern> = PATTERNS.iter().collect();
        let prefilter = LiteralPrefilter::build(refs.iter().copied(), allow_packed);
        if !allow_packed {
            assert!(matches!(prefilter.exact, ExactMatcher::AhoCorasick { .. }));
        }
        assert_eq!(collect_verified(&prefilter, &refs, "abcdef"), vec![0, 1]);
        assert_eq!(collect_verified(&prefilter, &refs, "xxabcdefyy"), vec![0, 1]);
        assert_eq!(collect_verified(&prefilter, &refs, "abcefg"), Vec::<usize>::new());
    }

    #[rstest]
    fn subsumed_pattern_requests_verification_on_near_miss(
        #[values(true, false)] allow_packed: bool,
    ) {
        let patterns: Vec<&Pattern> =
            SECRET_PATTERNS.iter().chain(vendors::VENDOR_PATTERNS).collect();
        let prefilter = LiteralPrefilter::build(patterns.iter().copied(), allow_packed);
        let anthropic_idx = patterns
            .iter()
            .position(|p| p.name == "Anthropic API key")
            .expect("Anthropic pattern exists");

        let mut saw_anthropic = None;
        let _ =
            prefilter.find_candidates::<()>("pip install flask-restful", |idx, verify_literal| {
                if idx == anthropic_idx {
                    saw_anthropic = Some(verify_literal);
                }
                ControlFlow::Continue(())
            });
        assert_eq!(saw_anthropic, Some(true));
        assert!(!patterns[anthropic_idx].literals.could_match("pip install flask-restful"));
    }

    #[rstest]
    fn pattern_set_tracks_distinct_words_without_aliasing() {
        let mut inline = super::PatternSet::new(256);
        assert!(matches!(inline, super::PatternSet::Inline(_)));
        for idx in [0, 64, 128, 192, 255] {
            assert!(inline.insert(idx), "fresh inline bit {idx}");
            assert!(!inline.insert(idx), "duplicate inline bit {idx}");
        }

        let mut heap = super::PatternSet::new(300);
        assert!(matches!(heap, super::PatternSet::Heap(_)));
        for idx in [0, 64, 128, 256, 299] {
            assert!(heap.insert(idx), "fresh heap bit {idx}");
            assert!(!heap.insert(idx), "duplicate heap bit {idx}");
        }
    }

    #[rstest]
    fn direct_and_subsumed_needles_for_same_pattern_skip_extra_verification(
        #[values(true, false)] allow_packed: bool,
    ) {
        static PATTERNS: &[Pattern] = &[Pattern {
            name: "both",
            regex: "(?<secret>foo(?:bar)?)",
            prefilter: None,
            literals: Literals::Exact(&["foobar", "foo"]),
            tests: &[],
        }];
        let refs: Vec<&Pattern> = PATTERNS.iter().collect();
        let prefilter = LiteralPrefilter::build(refs.iter().copied(), allow_packed);
        let mut saw = None;
        let _ = prefilter.find_candidates::<()>("prefix foo suffix", |idx, verify_literal| {
            saw = Some((idx, verify_literal));
            ControlFlow::Continue(())
        });
        assert_eq!(saw, Some((0, false)));
    }

    #[rstest]
    fn control_flow_break_short_circuits_immediately(#[values(true, false)] allow_packed: bool) {
        let patterns: Vec<&Pattern> =
            SECRET_PATTERNS.iter().chain(vendors::VENDOR_PATTERNS).collect();
        let prefilter = LiteralPrefilter::build(patterns.iter().copied(), allow_packed);
        let mut calls = 0usize;
        let res = prefilter.find_candidates("AKIAIOSFODNN7EXAMPLE ghp_1234", |_, _| {
            calls += 1;
            ControlFlow::Break(42usize)
        });
        assert_eq!(res, ControlFlow::Break(42));
        assert_eq!(calls, 1);
    }
}
