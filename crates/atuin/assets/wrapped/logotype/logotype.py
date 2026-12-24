"""The logotype that the film draws at each color depth: the effects that paint it, and its cells.

Both depths start from the same shape and cast the same shadow: a dark blue half a cell to the
right and down.

- In truecolor, the edges blend 30% of the way toward the wordmark's coverage, and the letters run
  from a lighter blue at the top to a darker blue at the bottom.
- In 256 colors, the edges blend only 15% of the way, and the letters keep one blue. The palette
  has no gentle steps between the stage and the blue, so a gradient bands into stripes and
  stronger antialiasing turns into specks. The film's matcher turns the shadow into the gray 235.
"""

from dataclasses import dataclass

import canvas
import cells
import color
from glyphs import FULL, GLYPHS


def _blend(t):
    """The color `t` of the way from the stage to the blue."""
    return color.mix(color.STAGE, color.BRAND, t)


def gradient(picture):
    canvas.vertical_gradient(picture, 0.06, -0.07)


def drop_shadow(picture):
    canvas.shadow(picture, 1, 1, _blend(0.2))


def antialiasing(strength):
    return lambda picture: canvas.antialias(picture, strength)


# The effects of each depth, in the order in which they paint.
TRUECOLOR = [gradient, drop_shadow, antialiasing(0.30)]
ANSI256 = [drop_shadow, antialiasing(0.15)]


@dataclass(frozen=True)
class Styled:
    """A cell as the film draws it: a glyph, a foreground and a background.

    `None` is the stage for a background, and no foreground for a space.
    """

    glyph: str
    fg: object
    bg: object

    def is_blank(self):
        return self.glyph == " " and self.bg is None


@dataclass(frozen=True)
class Logotype:
    """The cells of the logotype at each depth, row by row.

    The colors are RGB triples in truecolor and xterm-256 indices in 256 colors.
    """

    truecolor: list
    ansi256: list


def paint(effects):
    """The picture of the logotype with `effects`, one Oklab color per quadrant."""
    picture = canvas.Canvas()
    for effect in effects:
        effect(picture)
    return picture


def _cells(effects):
    picture = paint(effects)
    return cells.cells_truecolor(picture.picture, picture.shape)


def _solid(cell, stage):
    """`cell` as the film draws it.

    A cell of one color is a space on that background, which leaves no seam between rows in
    terminals that draw block elements with the font.
    """
    paper = None if cell.paper == stage else cell.paper
    if cell.mask == FULL:
        return Styled(" ", None, cell.ink)
    if cell.mask == 0:
        return Styled(" ", None, paper)
    return Styled(GLYPHS[cell.mask], cell.ink, paper)


def build():
    """The logotype's cells at both depths, without the columns that are blank at both."""
    truecolor = [[_solid(cell, color.STAGE_RGB) for cell in row] for row in _cells(TRUECOLOR)]
    stage = color.nearest_ansi256(color.STAGE_RGB)
    ansi256 = [
        [_solid(cell, stage) for cell in row] for row in cells.quantized(_cells(ANSI256))
    ]
    rows = truecolor + ansi256
    used = [x for x in range(len(rows[0])) if any(not row[x].is_blank() for row in rows)]
    left, right = used[0], used[-1] + 1
    return Logotype(
        truecolor=[row[left:right] for row in truecolor],
        ansi256=[row[left:right] for row in ansi256],
    )
