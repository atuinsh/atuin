"""Tests of the wordmark's path parser and its coverage.

Run them from the repository's root:

    python3 -m unittest discover -s crates/atuin/assets/wrapped/logotype
"""

import unittest

import wordmark


def rounded(subpaths):
    return [[(round(x, 6), round(y, 6)) for x, y in points] for points in subpaths]


class ParserTest(unittest.TestCase):
    def test_parser_rejects_unknown_commands(self):
        for d in ["M0,0Q1,1,2,2Z", "M0,0T2,2Z", "M0,0A1,1,0,0,1,2,2Z", "M0,0X1,1Z"]:
            with self.subTest(d=d), self.assertRaises(ValueError):
                wordmark.subpaths(d)

    def test_parser_rejects_malformed_data(self):
        for d in ["1,2L3,4", "M0,0L1", "M0,0Z1", "M0,0L1,1;Z"]:
            with self.subTest(d=d), self.assertRaises(ValueError):
                wordmark.subpaths(d)

    def test_relative_commands_start_from_the_current_point(self):
        self.assertEqual(
            wordmark.subpaths("m1,2h3v4l-3,0z"),
            [[(1, 2), (4, 2), (4, 6), (1, 6)]],
        )

    def test_absolute_commands_ignore_the_current_point(self):
        self.assertEqual(
            wordmark.subpaths("M1,2H4V6L1,6Z"),
            [[(1, 2), (4, 2), (4, 6), (1, 6)]],
        )

    def test_pairs_after_a_moveto_are_linetos(self):
        self.assertEqual(wordmark.subpaths("m1,1 2,0 0,2z"), [[(1, 1), (3, 1), (3, 3)]])

    def test_moveto_after_a_close_starts_from_the_closed_subpath(self):
        self.assertEqual(
            wordmark.subpaths("M1,1H5V5Zm1,1h1v1z"),
            [[(1, 1), (5, 1), (5, 5)], [(2, 2), (3, 2), (3, 3)]],
        )

    def test_numbers_can_run_together(self):
        self.assertEqual(wordmark.subpaths("M0,0L2.5.5-1-1Z"), [[(0, 0), (2.5, 0.5), (-1, -1)]])

    def test_relative_curve_matches_its_absolute_form(self):
        self.assertEqual(
            rounded(wordmark.subpaths("M1,1c0,1,1,2,2,2Z")),
            rounded(wordmark.subpaths("M1,1C1,2,2,3,3,3Z")),
        )

    def test_smooth_curve_reflects_the_last_control_point(self):
        self.assertEqual(
            rounded(wordmark.subpaths("M0,0c0,1,1,2,2,2s2,-1,2,-2Z")),
            rounded(wordmark.subpaths("M0,0C0,1,1,2,2,2C3,2,4,1,4,0Z")),
        )

    def test_smooth_curve_after_a_line_starts_at_the_current_point(self):
        self.assertEqual(
            rounded(wordmark.subpaths("M0,0L1,0S2,1,3,0Z")),
            rounded(wordmark.subpaths("M0,0L1,0C1,0,2,1,3,0Z")),
        )

    def test_letters_need_every_subpath(self):
        with self.assertRaises(ValueError):
            wordmark.letters("M0,0H1V1Z")

    def test_wordmark_has_every_letter(self):
        self.assertEqual(list(wordmark.letters(wordmark.wordmark_path())), wordmark.LETTERS)


class CoverageTest(unittest.TestCase):
    def test_square_covers_its_quadrants(self):
        square = [[(1, 0), (3, 0), (3, 2), (1, 2)]]
        self.assertEqual(wordmark.coverage(square, 4, 2, 8), [[0, 1, 1, 0], [0, 1, 1, 0]])

    def test_half_covered_quadrant(self):
        half = [[(0.5, 0), (1, 0), (1, 1), (0.5, 1)]]
        self.assertEqual(wordmark.coverage(half, 1, 1, 8), [[0.5]])

    def test_counter_wound_the_other_way_is_a_hole(self):
        outer = [(0, 0), (4, 0), (4, 2), (0, 2)]
        inner = [(1, 0), (1, 2), (3, 2), (3, 0)]
        self.assertEqual(wordmark.coverage([outer, inner], 4, 2, 8), [[1, 0, 0, 1], [1, 0, 0, 1]])

    def test_overlap_wound_the_same_way_stays_filled(self):
        first = [(0, 0), (3, 0), (3, 1), (0, 1)]
        second = [(1, 0), (4, 0), (4, 1), (1, 1)]
        self.assertEqual(wordmark.coverage([first, second], 4, 1, 8), [[1, 1, 1, 1]])


if __name__ == "__main__":
    unittest.main()
