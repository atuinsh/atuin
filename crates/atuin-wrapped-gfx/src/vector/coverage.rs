//! The chars the atlas holds, shared with build.rs, which bakes their outlines.

use std::ops::RangeInclusive;

/// The chars the atlas holds when a face maps them (design 07 §7.3): Latin to Extended-A,
/// punctuation, arrows, check marks; `·` is in the first range.
pub(crate) const COVERAGE: [RangeInclusive<char>; 5] = [
    ' '..='\u{17F}',
    '\u{2010}'..='\u{203A}',
    '\u{2190}'..='\u{2193}',
    '\u{2713}'..='\u{2713}',
    '\u{2717}'..='\u{2717}',
];
