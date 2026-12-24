"""Turns a picture of quadrants into terminal cells: a glyph and two colors per cell.

A picture gives every quadrant a color in Oklab. A cell can show only two colors, so each cell
splits its four quadrants into the two groups that its colors approximate best.
"""

from dataclasses import dataclass

import color
from glyphs import FULL, QUADRANTS

# The unordered splits of a cell's quadrants into two groups, as the mask of one group.
SPLITS = [mask for mask in range(16) if mask < (FULL ^ mask)]


@dataclass
class Cell:
    """A cell: the quadrants of `mask` show `ink`, and the rest show `paper`.

    `ink` is the color farther from the stage. A cell of one color has `mask` 15 (ink) or 0
    (paper) and the same `ink` and `paper`.
    """

    mask: int
    ink: object
    paper: object


def _quadrants(picture, cell_x, cell_y):
    return [picture[2 * cell_y + dy][2 * cell_x + dx] for dx, dy in QUADRANTS]


def _extremeness(lab):
    """How far `lab` is from both the stage and the brand blue; 0 for either of them."""
    return min(color.distance(lab, color.STAGE), color.distance(lab, color.BRAND))


def _group_color(group):
    """The color of the group's own targets that is nearest to all of them.

    Taking a target's own color keeps a quadrant of the bare stage from taking on a tint that
    belongs to its neighbor. On a tie, the stage or the brand blue wins over a tint.
    """
    return min(
        group,
        key=lambda c: (round(sum(color.distance(c, t) for t in group), 9), _extremeness(c)),
    )


def _fit_truecolor(targets, shape_mask):
    """The cell whose two colors approximate the four Oklab `targets` best.

    Among splits that are as good, the split of `shape_mask` (the letters' own outline) wins, so
    that the shape stays put.
    """
    best = None
    for mask in SPLITS:
        groups = [[t for bit, t in enumerate(targets) if (mask >> bit & 1) == side] for side in (1, 0)]
        picks = [_group_color(group) if group else None for group in groups]
        error = sum(
            color.distance(t, picks[0 if mask >> bit & 1 else 1]) for bit, t in enumerate(targets)
        )
        preferred = mask in (shape_mask, FULL ^ shape_mask)
        key = (round(error, 9) - (1e-9 if preferred else 0.0), mask)
        if best is None or key < best[0]:
            best = (key, mask, picks)
    _, mask, (inside, outside) = best
    inside = outside if inside is None else inside
    outside = inside if outside is None else outside
    if color.distance(inside, outside) < 1e-7:
        if color.distance(inside, color.STAGE) < color.distance(inside, color.BRAND):
            return Cell(0, inside, inside)
        return Cell(FULL, inside, inside)
    if color.distance(inside, color.STAGE) >= color.distance(outside, color.STAGE):
        return Cell(mask, inside, outside)
    return Cell(FULL ^ mask, outside, inside)


def cells_truecolor(picture, shape):
    """The cells of `picture` with RGB colors."""
    rows = []
    for cell_y in range(len(picture) // 2):
        row = []
        for cell_x in range(len(picture[0]) // 2):
            targets = _quadrants(picture, cell_x, cell_y)
            inked = _quadrants(shape, cell_x, cell_y)
            shape_mask = sum(1 << bit for bit, value in enumerate(inked) if value)
            cell = _fit_truecolor(targets, shape_mask)
            row.append(Cell(cell.mask, color.to_srgb(cell.ink), color.to_srgb(cell.paper)))
        rows.append(row)
    return rows


def quantized(rows):
    """Truecolor cells with their colors mapped to xterm-256 as the film maps them, one by one.

    A cell whose two colors map to the same index becomes a cell of one color.
    """
    stage = color.nearest_ansi256(color.STAGE_RGB)
    result = []
    for row in rows:
        line = []
        for cell in row:
            ink = color.nearest_ansi256(cell.ink)
            paper = color.nearest_ansi256(cell.paper)
            if ink != paper:
                line.append(Cell(cell.mask, ink, paper))
            elif cell.mask == 0 or ink == stage:
                line.append(Cell(0, ink, ink))
            else:
                line.append(Cell(FULL, ink, ink))
        result.append(line)
    return result
