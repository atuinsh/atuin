"""A picture of the logotype with one Oklab color per quadrant, and the effects that paint it.

A canvas holds the letters' shape (which quadrants are inked), the wordmark's coverage of each
quadrant, and the picture. Each effect repaints some quadrants of the picture. A quadrant is half
a cell wide and half a cell tall.
"""

import math

import color
import wordmark

HEIGHT = 12
# The blank quadrant columns on each side of the shape, for effects that reach past the letters.
MARGIN = 4
# The samples of each row of quadrants that the coverage takes.
SAMPLES = 64
# The row of quadrants that the wordmark's x-height lands on. The baseline lands on the bottom edge
# of the last row.
X_HEIGHT_ROW = 4
# A terminal's cell is about twice as tall as it's wide, so a quadrant is too.
CELL_ASPECT = 2.0


def placed(letters):
    """`letters` in quadrants, with the wordmark `MARGIN` quadrants from the left.

    The x-height and the baseline land on the edges of quadrant rows, as a font's hinting puts
    them on pixel edges, so that the tops and bottoms of the lowercase letters stay crisp. The
    lowercase letters keep their proportions, and the parts above the x-height squeeze slightly
    to fit the rows above it.
    """
    points = [point for polygon in letters.values() for point in polygon]
    left = min(x for x, _ in points)
    top = min(y for _, y in points)
    stem = [y for _, y in letters["i_stem"]]
    x_height, baseline = min(stem), max(stem)
    scale = (HEIGHT - X_HEIGHT_ROW) / (baseline - x_height)

    def row(y):
        if y < x_height:
            return (y - top) * X_HEIGHT_ROW / (x_height - top)
        return X_HEIGHT_ROW + (y - x_height) * scale

    return {
        name: [((x - left) * scale * CELL_ASPECT + MARGIN, row(y)) for x, y in polygon]
        for name, polygon in letters.items()
    }


def bounds(polygon):
    """The quadrants that `polygon` touches, as (left, top, right, bottom) with exclusive ends."""
    xs = [x for x, _ in polygon]
    ys = [y for _, y in polygon]
    return (
        math.floor(min(xs)),
        math.floor(min(ys)),
        math.ceil(max(xs)),
        math.ceil(max(ys)),
    )


class Canvas:
    """The wordmark's coverage of each quadrant, the letters' shape, and the picture."""

    def __init__(self):
        letters = placed(wordmark.letters(wordmark.wordmark_path()))
        right = max(x for polygon in letters.values() for x, _ in polygon)
        self.width = math.ceil(right) + MARGIN
        self.coverage = wordmark.coverage(letters.values(), self.width, HEIGHT, SAMPLES)
        # The letters ink each quadrant that the wordmark covers at least half of.
        self.shape = [[1 if value >= 0.5 else 0 for value in line] for line in self.coverage]
        self.dot = bounds(letters["i_dot"])
        self.picture = [
            [color.BRAND if self.shape[y][x] else color.STAGE for x in range(self.width)]
            for y in range(HEIGHT)
        ]

    def quads(self):
        for y in range(HEIGHT):
            for x in range(self.width):
                yield x, y

    def inked(self, x, y):
        return 0 <= y < HEIGHT and 0 <= x < self.width and self.shape[y][x] == 1


def snapped(coverage):
    """`coverage`, with the slivers of a stem's slightly uneven edge read as full or empty."""
    if coverage > 0.9:
        return 1.0
    if coverage < 0.1:
        return 0.0
    return coverage


def antialias(canvas, strength):
    """Blends each edge quadrant `strength` of the way toward the wordmark's coverage of it.

    Inside the letters, a quadrant that the wordmark covers partway darkens toward the stage.
    Outside, a quadrant that the wordmark covers partway lightens toward the blue. A strength of
    1 is full coverage blending.

    The i's dot stays crisp. Its bottom third shares a row of cells with the blank row below it,
    and a cell has only two colors, so its bottom corners can't take the tints that its top
    corners take. A softened dot comes out lopsided.
    """
    left, top, right, bottom = canvas.dot
    for x, y in canvas.quads():
        if left <= x < right and top <= y < bottom:
            continue
        c = snapped(canvas.coverage[y][x])
        here = canvas.picture[y][x]
        if canvas.inked(x, y):
            if c < 1:
                canvas.picture[y][x] = color.mix(here, color.STAGE, strength * (1 - c))
        elif c > 0:
            canvas.picture[y][x] = color.mix(here, color.BRAND, strength * c)


def vertical_gradient(canvas, top, bottom):
    """Moves the lightness of the letters from `top` at the top row to `bottom` at the last."""
    for x, y in canvas.quads():
        if canvas.inked(x, y):
            t = y / (HEIGHT - 1)
            canvas.picture[y][x] = color.shade(canvas.picture[y][x], top + (bottom - top) * t)


def shadow(canvas, dx, dy, tone):
    """Paints `tone` where the letters, moved by (dx, dy) quadrants, cover a blank quadrant."""
    for x, y in canvas.quads():
        if not canvas.inked(x, y) and canvas.inked(x - dx, y - dy):
            canvas.picture[y][x] = tone
