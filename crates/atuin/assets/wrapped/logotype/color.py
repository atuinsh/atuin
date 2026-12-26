"""Colors in Oklab, and the film's xterm-256 matcher.

`from_srgb` and `nearest_ansi256` port `player/oklab.rs` and `player/palette.rs` exactly: the same
matrices, the same candidates (indices 16–255) and the same tie-breaking (the lowest index wins).
"""

import math

# player/oklab.rs: TO_LMS and TO_LAB.
TO_LMS = [
    [0.4122214708, 0.5363325363, 0.0514459929],
    [0.2119034982, 0.6806995451, 0.1073969566],
    [0.0883024619, 0.2817188376, 0.6299787005],
]
TO_LAB = [
    [0.2104542553, 0.7936177850, -0.0040720468],
    [1.9779984951, -2.4285922050, 0.4505937099],
    [0.0259040371, 0.7827717662, -0.8086757660],
]


def _linear(channel):
    encoded = channel / 255.0
    if encoded <= 0.04045:
        return encoded / 12.92
    return ((encoded + 0.055) / 1.055) ** 2.4


def _encoded(linear):
    linear = min(1.0, max(0.0, linear))
    if linear <= 0.0031308:
        return 12.92 * linear
    return 1.055 * linear ** (1 / 2.4) - 0.055


def _product(matrix, vector):
    return [sum(a * b for a, b in zip(row, vector)) for row in matrix]


def from_srgb(rgb):
    """The Oklab color of an sRGB color."""
    lms = _product(TO_LMS, [_linear(c) for c in rgb])
    return tuple(_product(TO_LAB, [math.cbrt(c) for c in lms]))


def to_srgb(lab):
    """The sRGB color, clamped to the gamut and rounded, of an Oklab color."""
    big_l, a, b = lab
    l_ = big_l + 0.3963377774 * a + 0.2158037573 * b
    m_ = big_l - 0.1055613458 * a - 0.0638541728 * b
    s_ = big_l - 0.0894841775 * a - 1.2914855480 * b
    l, m, s = l_**3, m_**3, s_**3
    linear = [
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    ]
    return tuple(int(round(_encoded(c) * 255)) for c in linear)


def distance(a, b):
    """The squared distance between two Oklab colors."""
    return sum((x - y) ** 2 for x, y in zip(a, b))


def mix(a, b, t):
    """The Oklab color `t` of the way from `a` to `b`."""
    return tuple(x + (y - x) * t for x, y in zip(a, b))


def shade(lab, lightness):
    """`lab` with its lightness moved by `lightness`."""
    big_l, a, b = lab
    return (big_l + lightness, a, b)


# player/palette.rs: the xterm-256 cube and gray ramp.
CUBE_LEVELS = [0, 95, 135, 175, 215, 255]
CUBE_START = 16
GRAY_START = 232


def indexed_rgb(index):
    """The RGB color of an xterm-256 color from the cube or the gray ramp."""
    if index >= GRAY_START:
        return (8 + 10 * (index - GRAY_START),) * 3
    cube = index - CUBE_START
    return tuple(CUBE_LEVELS[level] for level in (cube // 36, cube // 6 % 6, cube % 6))


CANDIDATES = [(index, from_srgb(indexed_rgb(index))) for index in range(CUBE_START, 256)]


def nearest_ansi256(rgb):
    """The xterm-256 color that looks the nearest to `rgb`, as the film picks it."""
    lab = from_srgb(rgb)
    return min(CANDIDATES, key=lambda candidate: distance(lab, candidate[1]))[0]


# player/palette.rs: the stage and the blue of the wordmark.
STAGE_RGB = (0x0F, 0x0C, 0x18)
BRAND_RGB = (0x02, 0x88, 0xD1)
STAGE = from_srgb(STAGE_RGB)
BRAND = from_srgb(BRAND_RGB)
