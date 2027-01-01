//! Numeric utilities.

use std::fmt::{self, Display};

use easy_cast::Conv;

/// An integer with a comma between each group of three digits, such as `4,021`.
///
/// The formatter's width, fill and alignment apply, so `{:>8}` right-aligns the number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grouped(pub u64);

impl Grouped {
    /// The most characters that a `u64` takes up: 20 digits and 6 commas.
    const MAX_WIDTH: usize = 26;

    /// The number of characters that the number takes up, commas included.
    #[must_use]
    pub const fn width(self) -> usize {
        let digits = match self.0.checked_ilog10() {
            Some(log) => log as usize + 1,
            None => 1,
        };
        digits + (digits - 1) / 3
    }
}

impl Display for Grouped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The digits are written from the right, so that the commas fall between groups of three.
        let mut text = [0; Self::MAX_WIDTH];
        let mut start = text.len();
        let mut rest = self.0;
        let mut digits = 0;
        loop {
            if digits > 0 && digits % 3 == 0 {
                start -= 1;
                text[start] = b',';
            }
            start -= 1;
            text[start] = b'0' + u8::try_from(rest % 10).expect("a digit fits in a byte");
            rest /= 10;
            digits += 1;
            if rest == 0 {
                break;
            }
        }
        f.pad(str::from_utf8(&text[start..]).map_err(|_| fmt::Error)?)
    }
}

/// A count shortened to a unit of a thousand, such as `9.8M`, or in full below 1,000.
///
/// The units are `K`, `M`, `B` and `T`. Below 100 of a unit, the count shows one decimal place,
/// without a trailing `.0`. The count rounds to the nearest value that it can show, and a count
/// that would round to 1,000 of a unit reads in the next unit. Past 999T, the count stays in
/// trillions, with commas.
///
/// The formatter's options, such as its width, don't apply to the count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Abbreviated(pub u64);

/// A unit of [`Abbreviated`]: a power of a thousand, and the letter that stands for it.
struct Unit {
    size: u64,
    letter: char,
}

impl Abbreviated {
    const UNITS: [Unit; 4] = [
        Unit {
            size: 1_000,
            letter: 'K',
        },
        Unit {
            size: 1_000_000,
            letter: 'M',
        },
        Unit {
            size: 1_000_000_000,
            letter: 'B',
        },
        Unit {
            size: 1_000_000_000_000,
            letter: 'T',
        },
    ];
}

impl Display for Abbreviated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        /// `count / size`, rounded to the nearest whole number, with halves rounded up.
        fn rounded(count: u128, size: u64) -> u128 {
            let size = u128::from(size);
            (count + size / 2) / size
        }

        let count = u128::from(self.0);
        if count < 1_000 {
            return write!(f, "{count}");
        }
        let [.., largest] = &Self::UNITS;
        let unit =
            Self::UNITS.iter().find(|unit| rounded(count, unit.size) < 1_000).unwrap_or(largest);
        let tenths = rounded(count * 10, unit.size);
        if tenths >= 1_000 {
            let whole = u64::try_from(rounded(count, unit.size)).unwrap_or(u64::MAX);
            return write!(f, "{}{}", Grouped(whole), unit.letter);
        }
        match tenths % 10 {
            0 => write!(f, "{}{}", tenths / 10, unit.letter),
            tenth => write!(f, "{}.{tenth}{}", tenths / 10, unit.letter),
        }
    }
}

/// Returned by [`DisplayCompactExt::display_compact`] when `max_width` is below the minimum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("max_width is {0}, but the minimum is {min}", min = CompactDisplay::MIN_WIDTH)]
pub struct MaxWidthTooSmall(pub usize);

/// Compact rendering of unsigned integers.
pub trait DisplayCompactExt {
    /// Render the number in at most `max_width` columns, such as `7590`, `75K` or `1.5M` in four.
    ///
    /// The number is exact if all its digits fit. Otherwise it rounds down to as many decimal
    /// places as fit, without trailing zeros.
    ///
    /// The minimum max_width is 3.
    fn display_compact(self, max_width: usize) -> Result<CompactDisplay, MaxWidthTooSmall>;
}

/// Implements [`DisplayCompactExt`] for each `$t`, which must fit in a [`u64`].
macro_rules! impl_display_compact {
    ($($t:ty),* $(,)?) => {$(
        impl DisplayCompactExt for $t {
            fn display_compact(self, max_width: usize) -> Result<CompactDisplay, MaxWidthTooSmall> {
                if max_width < CompactDisplay::MIN_WIDTH {
                    return Err(MaxWidthTooSmall(max_width));
                }
                Ok(CompactDisplay {
                    number: u64::conv(self),
                    max_width,
                })
            }
        }
    )*};
}

impl_display_compact!(u8, u16, u32, u64, usize);

/// [`Display`] adapter produced by [`DisplayCompactExt::display_compact`].
///
/// The formatter's options, such as its width, don't apply to the number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactDisplay {
    number: u64,
    max_width: usize,
}

impl CompactDisplay {
    /// The fewest columns that every number fits in.
    const MIN_WIDTH: usize = 3;

    /// The letters for a thousand, a million and so on, up to the largest unit in a [`u64`].
    const SUFFIXES: [char; 6] = ['K', 'M', 'B', 'T', 'P', 'E'];
}

impl Display for CompactDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.number.to_string();
        if digits.len() <= self.max_width {
            return f.write_str(&digits);
        }

        let room = self.max_width - 1; // The suffix takes one column.
        let mut thousands = (digits.len() - 1) / 3;
        if digits.len() - 3 * thousands > room {
            thousands += 1; // `759K` is too wide for three columns, but `.7M` fits.
        }
        let suffix = Self::SUFFIXES[thousands - 1];
        let (whole, rest) = digits.split_at(digits.len() - 3 * thousands);

        let places = (room - whole.len()).saturating_sub(1).min(rest.len());
        let fraction = rest[..places].trim_end_matches('0');
        if fraction.is_empty() {
            write!(f, "{whole}{suffix}")
        } else {
            write!(f, "{whole}.{fraction}{suffix}")
        }
    }
}

/// Multiplication into a wider type, which never overflows.
pub trait WideningMul {
    /// A type wide enough for the product of any two `Self`s.
    type Wide;

    /// `self * rhs`, exact.
    #[must_use]
    fn widening_mul(self, rhs: Self) -> Self::Wide;
}

/// Multiplication then division, which overflows only in the result.
pub trait SaturatingMulDiv {
    /// `self * mul / div`, rounded toward zero as `/` is, saturating at the bounds of `Self`.
    #[must_use]
    fn saturating_mul_div(self, mul: Self, div: Self) -> Self;
}

/// Implements [`WideningMul`] and [`SaturatingMulDiv`] for each `$t`, widening into `$wide`.
macro_rules! impl_mul_div {
    ($($t:ty => $wide:ty),* $(,)?) => {$(
        const _: () = assert!(size_of::<$wide>() >= 2 * size_of::<$t>());

        impl WideningMul for $t {
            type Wide = $wide;

            fn widening_mul(self, rhs: Self) -> $wide {
                <$wide>::conv(self) * <$wide>::conv(rhs)
            }
        }

        impl SaturatingMulDiv for $t {
            fn saturating_mul_div(self, mul: Self, div: Self) -> Self {
                let quotient = <Self as WideningMul>::widening_mul(self, mul) / <$wide>::conv(div);
                Self::conv(quotient.clamp(<$wide>::conv(Self::MIN), <$wide>::conv(Self::MAX)))
            }
        }
    )*};
}

/// The unsigned integer twice as wide as `usize`.
#[cfg(target_pointer_width = "16")]
type WideUsize = u32;
#[cfg(target_pointer_width = "32")]
type WideUsize = u64;
#[cfg(target_pointer_width = "64")]
type WideUsize = u128;

/// The signed integer twice as wide as `isize`.
#[cfg(target_pointer_width = "16")]
type WideIsize = i32;
#[cfg(target_pointer_width = "32")]
type WideIsize = i64;
#[cfg(target_pointer_width = "64")]
type WideIsize = i128;

impl_mul_div!(
    u8 => u16,
    u16 => u32,
    u32 => u64,
    u64 => u128,
    usize => WideUsize,
    i8 => i16,
    i16 => i32,
    i32 => i64,
    i64 => i128,
    isize => WideIsize,
);

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::zero(0, "0")]
    #[case::three_digits(999, "999")]
    #[case::four_digits(4_021, "4,021")]
    #[case::six_digits(100_000, "100,000")]
    fn grouped_cases(#[case] number: u64, #[case] expected: &str) {
        assert_eq!(Grouped(number).to_string(), expected);
        assert_eq!(Grouped(number).width(), expected.len());
    }

    #[rstest]
    fn grouped_follows_the_width_and_alignment() {
        assert_eq!(format!("{:_^9}", Grouped(4_021)), "__4,021__");
    }

    proptest! {
        #[test]
        fn grouped_splits_the_digits_into_groups_of_three(number: u64) {
            let grouped = Grouped(number).to_string();
            prop_assert_eq!(grouped.replace(',', ""), number.to_string());
            let mut groups = grouped.split(',');
            let first = groups.next().unwrap_or_default();
            prop_assert!((1..=3).contains(&first.len()), "{}", grouped);
            prop_assert!(groups.all(|group| group.len() == 3), "{}", grouped);
            prop_assert_eq!(Grouped(number).width(), grouped.len());
        }
    }

    #[rstest]
    #[case::below_a_thousand(999, "999")]
    #[case::a_thousand(1_000, "1K")]
    #[case::rounds_down(1_949, "1.9K")]
    #[case::rounds_half_up(1_950, "2K")]
    #[case::last_tenth_below_a_hundred(99_949, "99.9K")]
    #[case::rounds_up_to_a_hundred(99_950, "100K")]
    #[case::last_thousand(999_499, "999K")]
    #[case::rounds_up_to_the_next_unit(999_500, "1M")]
    #[case::millions(9_800_000, "9.8M")]
    #[case::billions(6_300_000_000, "6.3B")]
    #[case::a_trillion(1_000_000_000_000, "1T")]
    #[case::largest(u64::MAX, "18,446,744T")]
    fn abbreviated_cases(#[case] count: u64, #[case] expected: &str) {
        assert_eq!(Abbreviated(count).to_string(), expected);
    }

    /// An abbreviated count as the number that it shows: its tenths of its unit.
    struct Shown {
        tenths: u128,
        unit: u128,
    }

    impl Shown {
        fn parse(text: &str) -> Self {
            let (number, unit) = match text.char_indices().last() {
                Some((at, 'K')) => (&text[..at], 1_000),
                Some((at, 'M')) => (&text[..at], 1_000_000),
                Some((at, 'B')) => (&text[..at], 1_000_000_000),
                Some((at, 'T')) => (&text[..at], 1_000_000_000_000),
                _ => (text, 1),
            };
            let number = number.replace(',', "");
            let tenths = match number.split_once('.') {
                Some((whole, tenth)) => {
                    assert_eq!(tenth.len(), 1, "{text}");
                    whole.parse::<u128>().unwrap() * 10 + tenth.parse::<u128>().unwrap()
                }
                None => number.parse::<u128>().unwrap() * 10,
            };
            Self { tenths, unit }
        }

        fn value(&self) -> u128 {
            self.tenths * self.unit / 10
        }

        /// The difference between two neighboring counts that the text can show.
        fn step(&self) -> u128 {
            if self.unit > 1 && self.tenths < 1_000 {
                self.unit / 10
            } else {
                self.unit
            }
        }
    }

    /// A count of any magnitude, with as many draws in the thousands as in the trillions.
    ///
    /// A uniform draw over `u64` is almost always in the thousands of trillions, where every count
    /// reads as whole trillions.
    fn any_count() -> impl Strategy<Value = u64> {
        prop_oneof![
            (any::<u64>(), 0u32..64).prop_map(|(bits, shift)| bits >> shift),
            near_a_power_of_ten(),
        ]
    }

    /// A count within 0.2% of a power of ten from 1,000 up.
    ///
    /// The rounding carries near those counts: 99,950 reads "100K" without a tenth, and 999,500
    /// reads "1M" in the next unit.
    fn near_a_power_of_ten() -> impl Strategy<Value = u64> {
        (3u32..=19, -2_000i64..=2_000).prop_map(|(exponent, millionths)| {
            let power = 10u128.pow(exponent);
            let offset = power * u128::from(millionths.unsigned_abs()) / 1_000_000;
            let count = if millionths < 0 {
                power - offset
            } else {
                power + offset
            };
            u64::try_from(count).unwrap_or(u64::MAX)
        })
    }

    proptest! {
        #[test]
        fn abbreviated_is_the_nearest_count_that_it_can_show(count in any_count()) {
            let text = Abbreviated(count).to_string();
            let shown = Shown::parse(&text);
            let off = u128::from(count).abs_diff(shown.value());
            prop_assert!(2 * off <= shown.step(), "{} reads {}", count, text);
        }

        #[test]
        fn abbreviated_stays_below_a_thousand_of_its_unit(count in any_count()) {
            let text = Abbreviated(count).to_string();
            let shown = Shown::parse(&text);
            let trillions = shown.unit == 1_000_000_000_000;
            prop_assert!(trillions || shown.tenths < 10_000, "{} reads {}", count, text);
            prop_assert!(shown.unit == 1 || shown.tenths >= 10, "{} reads {}", count, text);
        }

        #[test]
        fn abbreviated_shows_a_tenth_only_below_a_hundred(count in any_count()) {
            let text = Abbreviated(count).to_string();
            let shown = Shown::parse(&text);
            let tenth = text.contains('.');
            prop_assert!(!text.contains(".0"), "{} reads {}", count, text);
            prop_assert!(!tenth || shown.tenths < 1_000, "{} reads {}", count, text);
            prop_assert_eq!(tenth, !shown.tenths.is_multiple_of(10), "{} reads {}", count, text);
        }

        #[test]
        fn abbreviated_keeps_the_order(a in any_count(), b in any_count()) {
            let [low, high] = if a <= b { [a, b] } else { [b, a] };
            let shown = |count| Shown::parse(&Abbreviated(count).to_string()).value();
            prop_assert!(shown(low) <= shown(high), "{} and {}", low, high);
        }

        #[test]
        fn abbreviated_counts_below_a_thousand_in_full(count in 0..1_000u64) {
            prop_assert_eq!(Abbreviated(count).to_string(), count.to_string());
        }
    }

    #[rstest]
    #[case::zero(0, 4, "0")]
    #[case::exact_at_the_limit(9999, 4, "9999")]
    #[case::shortened_past_the_limit(10_000, 4, "10K")]
    #[case::rounds_down(999_999, 4, "999K")]
    #[case::drops_trailing_zeros(1_000_000, 4, "1M")]
    #[case::one_decimal_place(1_590_000, 4, "1.5M")]
    #[case::no_room_for_a_decimal_place(10_900_000, 4, "10M")]
    #[case::largest(u64::MAX, 4, "18E")]
    #[case::more_room_shows_more_places(12_345_678, 7, "12.345M")]
    #[case::keeps_zeros_after_the_point(1_050_000, 5, "1.05M")]
    #[case::three_columns(7590, 3, "7K")]
    #[case::three_columns_below_one_unit(759_000, 3, ".7M")]
    #[case::largest_in_full(u64::MAX, 20, "18446744073709551615")]
    fn compact_cases(#[case] number: u64, #[case] max_width: usize, #[case] expected: &str) {
        assert_eq!(number.display_compact(max_width).unwrap().to_string(), expected);
    }

    #[rstest]
    fn compact_rejects_a_width_below_three(#[values(0, 2)] max_width: usize) {
        assert_eq!(7_u64.display_compact(max_width), Err(MaxWidthTooSmall(max_width)));
    }

    proptest! {
        /// The shift draws as many small numbers as large ones.
        #[test]
        fn compact_fits_in_the_width(
            bits: u64,
            shift in 0_u32..64,
            max_width in CompactDisplay::MIN_WIDTH..=20,
        ) {
            let text = (bits >> shift).display_compact(max_width).unwrap().to_string();
            prop_assert!(text.len() <= max_width, "{} is wider than {}", text, max_width);
        }
    }

    #[rstest]
    fn saturating_mul_div_is_exact_arithmetic_saturated_for_every_u8() {
        for value in u8::MIN..=u8::MAX {
            for mul in u8::MIN..=u8::MAX {
                for div in 1..=u8::MAX {
                    let exact = u32::from(value) * u32::from(mul) / u32::from(div);
                    assert_eq!(
                        u32::from(value.saturating_mul_div(mul, div)),
                        exact.min(u32::from(u8::MAX)),
                        "{value} * {mul} / {div}"
                    );
                }
            }
        }
    }

    #[rstest]
    fn saturating_mul_div_is_exact_arithmetic_saturated_for_every_i8() {
        for value in i8::MIN..=i8::MAX {
            for mul in i8::MIN..=i8::MAX {
                for div in (i8::MIN..=i8::MAX).filter(|div| *div != 0) {
                    let exact = i32::from(value) * i32::from(mul) / i32::from(div);
                    assert_eq!(
                        i32::from(value.saturating_mul_div(mul, div)),
                        exact.clamp(i32::from(i8::MIN), i32::from(i8::MAX)),
                        "{value} * {mul} / {div}"
                    );
                }
            }
        }
    }

    /// Properties of each type too wide to test exhaustively, against std's own arithmetic.
    macro_rules! properties {
        ($module:ident: $t:ty { $($widening_mul:tt)* }) => {
            mod $module {
                use easy_cast::Conv;
                use proptest::prelude::*;

                use crate::num::{SaturatingMulDiv, WideningMul};

                proptest! {
                    #[test]
                    fn saturating_mul_div_by_one_is_saturating_mul(value: $t, mul: $t) {
                        prop_assert_eq!(value.saturating_mul_div(mul, 1), value.saturating_mul(mul));
                    }

                    #[test]
                    fn saturating_mul_div_cancels_a_mul_it_divides_by(
                        value: $t,
                        mul in any::<$t>().prop_filter("a divisor", |mul| *mul != 0),
                    ) {
                        prop_assert_eq!(value.saturating_mul_div(mul, mul), value);
                    }

                    $($widening_mul)*
                }
            }
        };
    }

    macro_rules! unsigned_properties {
        ($($module:ident: $t:ty => $wide:ty),* $(,)?) => {$(
            properties!($module: $t {
                #[test]
                fn widening_mul_is_carrying_mul_without_a_carry(a: $t, b: $t) {
                    let (low, high) = a.carrying_mul(b, 0);
                    let product = <$wide>::conv(high) << <$t>::BITS | <$wide>::conv(low);
                    prop_assert_eq!(WideningMul::widening_mul(a, b), product);
                }
            });
        )*};
    }

    macro_rules! signed_properties {
        ($($module:ident: $t:ty => $wide:ty),* $(,)?) => {$(
            properties!($module: $t {
                #[test]
                fn widening_mul_is_the_product_of_the_magnitudes_signed(a: $t, b: $t) {
                    let product = WideningMul::widening_mul(a, b);
                    prop_assert_eq!(
                        product.unsigned_abs(),
                        WideningMul::widening_mul(a.unsigned_abs(), b.unsigned_abs())
                    );
                    prop_assert_eq!(product.signum(), <$wide>::conv(a.signum() * b.signum()));
                }
            });
        )*};
    }

    unsigned_properties!(for_usize: usize => crate::num::WideUsize);

    signed_properties!(for_isize: isize => crate::num::WideIsize);
}
