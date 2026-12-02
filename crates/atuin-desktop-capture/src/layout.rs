//! The geometry of a window's elements: the order in which a person reads them, and whether
//! two pieces of text leave room for a blank between them.

/// Where an element is on the screen, in whole pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    /// The area in square pixels. A rectangle with a negative side has none.
    #[must_use]
    pub fn area(self) -> i64 {
        i64::from(self.width.max(0)) * i64::from(self.height.max(0))
    }

    // Applications report the extents, so the sums saturate instead of overflowing.
    const fn right(self) -> i32 {
        self.x.saturating_add(non_negative(self.width))
    }

    const fn bottom(self) -> i32 {
        self.y.saturating_add(non_negative(self.height))
    }
}

const fn non_negative(n: i32) -> i32 {
    if n > 0 {
        n
    } else {
        0
    }
}

/// Where an element is on the screen, in the platform's screen coordinates, which can fall
/// between pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Frame {
    /// How far apart two pieces of text may be and still touch. Platforms that place text
    /// between pixels round the frames of adjacent runs differently.
    const TOUCH_TOLERANCE: f64 = 0.5;

    #[must_use]
    pub fn has_area(self) -> bool {
        self.width > 0.0 && self.height > 0.0
    }

    #[must_use]
    pub fn intersects(self, other: Self) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Whether `next`, the frame of the text after this one, leaves room between the two.
    ///
    /// Two pieces of text that touch on one line are one word in two styles, such as a bold
    /// first letter. Any other pair is two words.
    #[must_use]
    pub fn leaves_room_for(self, next: Self) -> bool {
        !self.shares_line(next) || next.x > self.right() + Self::TOUCH_TOLERANCE
    }

    /// Whether the two frames overlap vertically, as two pieces of one line of text do.
    #[must_use]
    pub fn shares_line(self, other: Self) -> bool {
        other.y < self.bottom() && self.y < other.bottom()
    }

    /// The frame rounded to whole pixels.
    #[must_use]
    #[expect(clippy::cast_possible_truncation, reason = "screen coordinates fit in an i32")]
    pub fn on_pixels(self) -> Rect {
        Rect {
            x: self.x.round() as i32,
            y: self.y.round() as i32,
            width: self.width.round() as i32,
            height: self.height.round() as i32,
        }
    }

    fn right(self) -> f64 {
        self.x + self.width
    }

    fn bottom(self) -> f64 {
        self.y + self.height
    }
}

impl From<Rect> for Frame {
    fn from(rect: Rect) -> Self {
        Self {
            x: rect.x.into(),
            y: rect.y.into(),
            width: rect.width.into(),
            height: rect.height.into(),
        }
    }
}

/// The deepest that [`order_region`] cuts before it falls back to [`order_rows`], which keeps
/// the stack and the time bounded on stepped layouts that alternate rows and columns.
const MAX_CUT_DEPTH: usize = 64;

/// Returns the indices of `rects` in reading order: rows from top to bottom, and each row from
/// left to right.
///
/// A region that doesn't split into rows splits into columns, such as a sidebar beside the
/// rest of a page. Adjacent columns whose elements line up in rows stay together, so a
/// two-column form beside a sidebar reads row by row. Elements without a position keep their
/// relative order and follow the positioned ones.
#[must_use]
pub fn reading_order(rects: &[Option<Rect>]) -> Vec<usize> {
    let mut order = Vec::with_capacity(rects.len());
    order.extend((0..rects.len()).filter(|&i| rects[i].is_some()));
    let positioned = order.len();
    order.extend((0..rects.len()).filter(|&i| rects[i].is_none()));
    order_region(&mut order[..positioned], rects, 0);
    order
}

/// Returns the rectangle of a positioned index.
fn rect_of(rects: &[Option<Rect>], index: usize) -> Rect {
    rects[index].expect("only positioned indices enter layout partitioning")
}

/// Orders the positioned indices of `region` in place: by rows if the region has several,
/// or else by groups of columns.
fn order_region(region: &mut [usize], rects: &[Option<Rect>], depth: usize) {
    if region.len() <= 1 {
        return;
    }
    if depth >= MAX_CUT_DEPTH {
        order_rows(region, rects);
        return;
    }
    sort_by_rows(region, rects);
    if row_len(region, rects) < region.len() {
        for row in runs(region, |rest| row_len(rest, rects)) {
            order_region(row, rects, depth + 1);
        }
        return;
    }
    sort_by_columns(region, rects);
    if column_len(region, rects) < region.len() {
        let mut union = Vec::new();
        for group in runs(region, |rest| column_group_len(rest, rects, &mut union)) {
            order_region(group, rects, depth + 1);
        }
        return;
    }
    order_rows(region, rects);
}

/// Splits `slice` into consecutive runs, each as long as `run_len` says for the rest of the
/// slice.
fn runs(
    mut slice: &mut [usize],
    mut run_len: impl FnMut(&[usize]) -> usize,
) -> impl Iterator<Item = &mut [usize]> {
    std::iter::from_fn(move || {
        if slice.is_empty() {
            return None;
        }
        let current = std::mem::take(&mut slice);
        let len = run_len(current);
        let (run, rest) = current.split_at_mut(len);
        slice = rest;
        Some(run)
    })
}

/// Sorts `slice` top to bottom, and elements at the same height left to right.
fn sort_by_rows(slice: &mut [usize], rects: &[Option<Rect>]) {
    slice.sort_by_key(|&i| {
        let r = rect_of(rects, i);
        (r.y, r.x)
    });
}

/// Sorts `slice` left to right, and elements at the same position top to bottom.
fn sort_by_columns(slice: &mut [usize], rects: &[Option<Rect>]) {
    slice.sort_by_key(|&i| {
        let r = rect_of(rects, i);
        (r.x, r.y)
    });
}

/// Returns the length of the first row in `slice`, which is sorted by rows.
///
/// An element starts a new row unless it overlaps the row above by more than half of its own
/// height and more than half of the row's height. For example, a sidebar that starts in the
/// first row of a form stays in that row, and a field that sits a few pixels lower than the
/// last field of the row above starts a row of its own.
fn row_len(slice: &[usize], rects: &[Option<Rect>]) -> usize {
    let first = rect_of(rects, slice[0]);
    let top = i64::from(first.y);
    let mut bottom = i64::from(first.bottom());
    for (offset, &i) in slice.iter().enumerate().skip(1) {
        let r = rect_of(rects, i);
        let overlap = bottom - i64::from(r.y);
        let height = i64::from(non_negative(r.height)).min(bottom - top);
        if overlap * 2 <= height {
            return offset;
        }
        bottom = bottom.max(r.bottom().into());
    }
    slice.len()
}

/// Returns the length of the first column in `slice`, which is sorted by columns. A column ends
/// where a vertical line can pass between its elements and the rest.
fn column_len(slice: &[usize], rects: &[Option<Rect>]) -> usize {
    let first = rect_of(rects, slice[0]);
    let column_x = first.x;
    let mut right = first.right();
    for (offset, &i) in slice.iter().enumerate().skip(1) {
        let r = rect_of(rects, i);
        if r.x >= right && (r.x > column_x || right > column_x) {
            return offset;
        }
        right = right.max(r.right());
    }
    slice.len()
}

/// Returns the length of the first group of columns in `slice`, which is sorted by columns.
///
/// The group takes each next column as long as the group's elements together still split into
/// rows. `union` is a buffer for the group's elements in row order.
fn column_group_len(slice: &[usize], rects: &[Option<Rect>], union: &mut Vec<usize>) -> usize {
    let mut len = column_len(slice, rects);
    union.clear();
    union.extend_from_slice(&slice[..len]);
    sort_by_rows(union, rects);
    while len < slice.len() {
        let next = len + column_len(&slice[len..], rects);
        union.extend_from_slice(&slice[len..next]);
        sort_by_rows(union, rects);
        if row_len(union, rects) == union.len() {
            break;
        }
        len = next;
    }
    len
}

/// Orders `slice` by rows, and each row left to right.
fn order_rows(slice: &mut [usize], rects: &[Option<Rect>]) {
    sort_by_rows(slice, rects);
    for row in runs(slice, |rest| row_len(rest, rects)) {
        row.sort_by_key(|&i| rect_of(rects, i).x);
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[expect(
        clippy::unnecessary_wraps,
        reason = "the test tables mix located and unlocated elements"
    )]
    const fn rect(x: i32, y: i32, width: i32, height: i32) -> Option<Rect> {
        Some(Rect {
            x,
            y,
            width,
            height,
        })
    }

    #[rstest]
    #[case::already_ordered(&[rect(0, 0, 100, 20), rect(0, 30, 100, 20)], &[0, 1])]
    #[case::reversed_rows(&[rect(0, 60, 100, 20), rect(0, 30, 100, 20), rect(0, 0, 100, 20)], &[2, 1, 0])]
    // A grid row: the field starts higher than its label, and comes after it.
    #[case::label_beside_a_taller_field(
        &[rect(120, 26, 80, 34), rect(0, 32, 100, 20), rect(0, 0, 100, 20)],
        &[2, 1, 0]
    )]
    #[case::sidebar_beside_rows(
        &[rect(200, 0, 300, 20), rect(200, 30, 300, 20), rect(0, 0, 180, 600)],
        &[2, 0, 1]
    )]
    #[case::sidebar_beside_two_column_form(
        &[
            rect(0, 0, 180, 600),
            rect(200, 0, 100, 20),
            rect(320, 0, 100, 20),
            rect(200, 30, 100, 20),
            rect(320, 30, 100, 20),
        ],
        &[0, 1, 2, 3, 4]
    )]
    #[case::right_sidebar_beside_two_column_form(
        &[
            rect(0, 0, 100, 20),
            rect(120, 0, 100, 20),
            rect(0, 30, 100, 20),
            rect(120, 30, 100, 20),
            rect(240, 0, 180, 600),
        ],
        &[0, 1, 2, 3, 4]
    )]
    #[case::indented_sub_items_beside_sidebar(
        &[
            rect(220, 60, 280, 20),
            rect(200, 0, 300, 20),
            rect(0, 0, 180, 600),
            rect(220, 30, 280, 20),
        ],
        &[2, 1, 3, 0]
    )]
    #[case::tall_widget_beside_two_column_rows_above_footer(
        &[
            rect(0, 70, 280, 20),
            rect(180, 30, 80, 20),
            rect(80, 0, 80, 20),
            rect(0, 0, 60, 50),
            rect(180, 0, 80, 20),
            rect(80, 30, 80, 20),
        ],
        &[3, 2, 4, 5, 1, 0]
    )]
    #[case::slightly_overlapping_rows(&[rect(300, 0, 100, 20), rect(0, 15, 100, 20)], &[0, 1])]
    #[case::sidebar_starting_below_the_first_row(
        &[rect(200, 0, 300, 20), rect(200, 30, 300, 20), rect(0, 5, 180, 600)],
        &[2, 0, 1]
    )]
    #[case::negative_height_clamps_to_zero(
        &[rect(0, 30, 100, -10), rect(0, 0, 100, -20)],
        &[1, 0]
    )]
    #[case::overlapping_at_i32_min(
        &[rect(50, i32::MIN, 100, 20), rect(0, i32::MIN, 80, 20)],
        &[1, 0]
    )]
    #[case::unpositioned_keep_their_order_at_the_end(
        &[None, rect(0, 30, 10, 10), None, rect(0, 0, 10, 10)],
        &[3, 1, 0, 2]
    )]
    #[case::nothing(&[], &[])]
    #[case::extents_at_the_limits(
        &[rect(0, i32::MAX, 10, i32::MAX), rect(i32::MAX, 0, i32::MAX, 10), rect(0, i32::MIN, 10, 10)],
        &[2, 1, 0]
    )]
    fn elements_are_ordered_by_rows_then_columns(
        #[case] rects: &[Option<Rect>],
        #[case] expected: &[usize],
    ) {
        assert_eq!(reading_order(rects), expected);
    }

    #[rstest]
    fn adversarial_stepped_and_wide_layouts_stay_fast_and_bounded() {
        // 2,000 L-shaped / stepped rectangles that recursively alternate horizontal and vertical
        // cuts on every step.
        let mut stepped = Vec::with_capacity(2_000);
        for i in 0..1_000_i32 {
            // Vertical bar spanning the remaining height on the left of step `i`.
            stepped.push(rect(i * 10, i * 10, 5, (1_000 - i) * 10));
            // Horizontal bar spanning the remaining width on the top of step `i`.
            stepped.push(rect(i * 10 + 6, i * 10, (1_000 - i) * 10, 5));
        }
        let order = reading_order(&stepped);
        assert_eq!(order.len(), stepped.len());
        let mut sorted = order;
        sorted.sort_unstable();
        assert_eq!(sorted, (0..stepped.len()).collect::<Vec<_>>());

        // A tall sidebar beside a grid of 500 columns and 2 rows merges many columns into one group.
        let mut wide = vec![rect(0, 0, 50, 100)];
        for col in 0..500_i32 {
            wide.push(rect(60 + col * 20, 0, 10, 20));
            wide.push(rect(60 + col * 20, 30, 10, 20));
        }
        let wide_order = reading_order(&wide);
        assert_eq!(wide_order[0], 0);
        // Row 1 (odd indices 1, 3, 5, ...) comes before Row 2 (even indices 2, 4, 6, ...).
        let expected_row1: Vec<usize> = (0..500).map(|c| 1 + c * 2).collect();
        let expected_row2: Vec<usize> = (0..500).map(|c| 2 + c * 2).collect();
        assert_eq!(&wide_order[1..501], expected_row1.as_slice());
        assert_eq!(&wide_order[501..1001], expected_row2.as_slice());
    }

    const fn text_box(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[rstest]
    #[case::touching(text_box(0, 0, 9, 19), text_box(9, 0, 9, 19), false)]
    #[case::overlapping(text_box(0, 0, 9, 19), text_box(8, 0, 9, 19), false)]
    #[case::a_blank_apart(text_box(0, 0, 9, 19), text_box(13, 0, 9, 19), true)]
    #[case::next_line(text_box(300, 0, 9, 19), text_box(0, 22, 9, 19), true)]
    #[case::raised_on_one_line(text_box(0, 4, 9, 15), text_box(9, 0, 6, 10), false)]
    #[case::extents_at_the_limits(
        text_box(10, 10, i32::MAX, i32::MAX),
        text_box(i32::MAX, 20, 1, 1),
        false
    )]
    fn room_between_text_boxes(#[case] before: Rect, #[case] after: Rect, #[case] expected: bool) {
        assert_eq!(Frame::from(before).leaves_room_for(Frame::from(after)), expected);
    }

    const fn frame(x: f64, width: f64) -> Frame {
        Frame {
            x,
            y: 0.0,
            width,
            height: 19.0,
        }
    }

    #[rstest]
    #[case::rounded_apart(frame(0.0, 9.3), frame(9.7, 9.0), false)]
    #[case::at_the_tolerance(frame(0.0, 9.0), frame(9.5, 9.0), false)]
    #[case::beyond_the_tolerance(frame(0.0, 9.0), frame(9.6, 9.0), true)]
    fn runs_between_pixels_touch_within_half_a_pixel(
        #[case] before: Frame,
        #[case] after: Frame,
        #[case] expected: bool,
    ) {
        assert_eq!(before.leaves_room_for(after), expected);
    }

    #[rstest]
    #[case::inside(frame(10.0, 5.0), true)]
    #[case::touching_the_edge(frame(100.0, 5.0), false)]
    #[case::beside(frame(200.0, 5.0), false)]
    fn frames_intersect_only_when_they_overlap(#[case] other: Frame, #[case] expected: bool) {
        assert_eq!(frame(0.0, 100.0).intersects(other), expected);
    }
}
