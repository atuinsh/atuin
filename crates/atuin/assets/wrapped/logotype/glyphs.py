"""The quadrant block elements, as 4-bit masks of the quadrants that they ink."""

TOP_LEFT = 1
TOP_RIGHT = 2
BOTTOM_LEFT = 4
BOTTOM_RIGHT = 8
FULL = 15

# Every mask has a glyph in U+2580–U+259F.
GLYPHS = {
    0: " ",
    TOP_LEFT: "▘",
    TOP_RIGHT: "▝",
    TOP_LEFT | TOP_RIGHT: "▀",
    BOTTOM_LEFT: "▖",
    TOP_LEFT | BOTTOM_LEFT: "▌",
    TOP_RIGHT | BOTTOM_LEFT: "▞",
    TOP_LEFT | TOP_RIGHT | BOTTOM_LEFT: "▛",
    BOTTOM_RIGHT: "▗",
    TOP_LEFT | BOTTOM_RIGHT: "▚",
    TOP_RIGHT | BOTTOM_RIGHT: "▐",
    TOP_LEFT | TOP_RIGHT | BOTTOM_RIGHT: "▜",
    BOTTOM_LEFT | BOTTOM_RIGHT: "▄",
    TOP_LEFT | BOTTOM_LEFT | BOTTOM_RIGHT: "▙",
    TOP_RIGHT | BOTTOM_LEFT | BOTTOM_RIGHT: "▟",
    FULL: "█",
}
MASKS = {glyph: mask for mask, glyph in GLYPHS.items()}

# The quadrants of a cell in the order of the mask's bits, as (column, row) offsets within the
# cell's 2×2 grid.
QUADRANTS = [(0, 0), (1, 0), (0, 1), (1, 1)]


def to_bitmap(rows):
    """The 0/1 bitmap of the quadrants that block-element `rows` ink, two per cell each way."""
    width = max(len(row) for row in rows)
    bitmap = [[0] * (2 * width) for _ in range(2 * len(rows))]
    for y, row in enumerate(rows):
        for x, glyph in enumerate(row):
            mask = MASKS[glyph]
            for bit, (dx, dy) in enumerate(QUADRANTS):
                if mask >> bit & 1:
                    bitmap[2 * y + dy][2 * x + dx] = 1
    return bitmap
