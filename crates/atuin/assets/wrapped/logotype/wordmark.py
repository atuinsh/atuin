"""The Atuin wordmark from `logotype.svg`, and the fraction of each quadrant that it covers.

The parser reads the SVG path commands that the wordmark uses (M, L, H, V, C, S and Z, absolute
and relative) and raises a `ValueError` on anything else. The rasterizer flattens the curves into
polygons and measures the area of each quadrant that they cover, with the nonzero rule that SVG
fills with by default.
"""

import math
import re
from pathlib import Path

SVG = Path(__file__).resolve().parent.parent / "logotype.svg"

# The straight segments that each cubic curve becomes. At the size of the grid, 24 segments
# follow a curve to well under a quadrant.
CURVE_SEGMENTS = 24

# The subpaths of the wordmark, in the order of the path.
LETTERS = ["A", "A_counter", "t", "u", "i_dot", "i_stem", "n"]

# The numbers of arguments of each command that the parser handles.
ARITY = {"M": 2, "L": 2, "H": 1, "V": 1, "C": 6, "S": 4, "Z": 0}

TOKEN = re.compile(r"([A-Za-z])|([-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?)")
SEPARATORS = re.compile(r"[\s,]*")


def wordmark_path(svg=SVG):
    """The `d` attribute of the wordmark, which is the only path in `svg`."""
    paths = re.findall(r'<path\b[^>]*\bd="([^"]*)"', svg.read_text())
    if len(paths) != 1:
        raise ValueError(f"{svg.name} has {len(paths)} paths, and the wordmark should be 1")
    return paths[0]


def letters(d):
    """The polygons of the path `d` by letter, which fails unless `d` has each of `LETTERS`."""
    polygons = subpaths(d)
    if len(polygons) != len(LETTERS):
        raise ValueError(f"the wordmark has {len(polygons)} subpaths, not {len(LETTERS)}")
    return dict(zip(LETTERS, polygons))


def subpaths(d):
    """The closed polygons of the path data `d`, with each curve flattened into lines."""
    pen = _Pen()
    for command, arguments in _commands(d):
        pen.draw(command, arguments)
    pen.close()
    return pen.subpaths


def _tokens(d):
    position = SEPARATORS.match(d).end()
    while position < len(d):
        match = TOKEN.match(d, position)
        if match is None:
            raise ValueError(f"unexpected {d[position]!r} at {position} of the path data")
        letter, number = match.groups()
        yield letter if letter else float(number)
        position = SEPARATORS.match(d, match.end()).end()


def _commands(d):
    """Each command of `d` with one set of its arguments, with implicit repeats spelled out."""
    tokens = list(_tokens(d))
    i = 0
    while i < len(tokens):
        command = tokens[i]
        if not isinstance(command, str):
            raise ValueError(f"the path data has a number without a command: {command}")
        if command.upper() not in ARITY:
            raise ValueError(f"the parser doesn't handle the path command {command!r}")
        i += 1
        arity = ARITY[command.upper()]
        if arity == 0:
            yield command, ()
            continue
        sets = 0
        while i < len(tokens) and not isinstance(tokens[i], str):
            arguments = tokens[i : i + arity]
            if len(arguments) < arity or any(isinstance(a, str) for a in arguments):
                raise ValueError(f"{command!r} needs {arity} numbers, and has {arguments}")
            yield command, tuple(arguments)
            i += arity
            sets += 1
            # The pairs after a moveto's first pair are linetos.
            command = {"M": "L", "m": "l"}.get(command, command)
        if sets == 0:
            raise ValueError(f"{command!r} has no numbers")


class _Pen:
    """Follows path commands and collects the subpaths that they draw."""

    def __init__(self):
        self.subpaths = []
        self.points = []
        self.x = self.y = 0.0
        self.start = (0.0, 0.0)
        # The second control point of the last command, if it drew a cubic curve.
        self.control = None

    def draw(self, command, arguments):
        kind = command.upper()
        if command.islower() and kind != "Z":
            x0, y0 = self.x, self.y
        else:
            x0, y0 = 0.0, 0.0
        control = None
        if kind == "M":
            self.close()
            self.x, self.y = x0 + arguments[0], y0 + arguments[1]
            self.start = (self.x, self.y)
            self.points = [self.start]
        elif kind == "L":
            self._line(x0 + arguments[0], y0 + arguments[1])
        elif kind == "H":
            self._line(x0 + arguments[0], self.y)
        elif kind == "V":
            self._line(self.x, y0 + arguments[0])
        elif kind == "C":
            first = (x0 + arguments[0], y0 + arguments[1])
            control = (x0 + arguments[2], y0 + arguments[3])
            self._curve(first, control, (x0 + arguments[4], y0 + arguments[5]))
        elif kind == "S":
            if self.control is None:
                first = (self.x, self.y)
            else:
                first = (2 * self.x - self.control[0], 2 * self.y - self.control[1])
            control = (x0 + arguments[0], y0 + arguments[1])
            self._curve(first, control, (x0 + arguments[2], y0 + arguments[3]))
        elif kind == "Z":
            self.close()
            self.x, self.y = self.start
        self.control = control

    def close(self):
        if len(self.points) > 1:
            self.subpaths.append(self.points)
        self.points = []

    def _line(self, x, y):
        if not self.points:
            self.points = [(self.x, self.y)]
        self.x, self.y = x, y
        self.points.append((x, y))

    def _curve(self, first, second, end):
        x0, y0 = self.x, self.y
        (x1, y1), (x2, y2), (x3, y3) = first, second, end
        for step in range(1, CURVE_SEGMENTS + 1):
            t = step / CURVE_SEGMENTS
            u = 1 - t
            x = u**3 * x0 + 3 * u * u * t * x1 + 3 * u * t * t * x2 + t**3 * x3
            y = u**3 * y0 + 3 * u * u * t * y1 + 3 * u * t * t * y2 + t**3 * y3
            self._line(x, y)
        self.x, self.y = x3, y3


def coverage(polygons, width, height, samples):
    """The fraction of each quadrant of a `width` by `height` grid that `polygons` cover.

    The polygons are in quadrants already. Each row of quadrants is sampled `samples` times, and
    each sample adds the exact length of the filled spans across each quadrant.
    """
    edges = []
    for points in polygons:
        for (x1, y1), (x2, y2) in zip(points, points[1:] + points[:1]):
            if y1 != y2:
                edges.append((x1, y1, x2, y2))
    grid = [[0.0] * width for _ in range(height)]
    weight = 1.0 / samples
    for row in range(height):
        row_edges = [e for e in edges if min(e[1], e[3]) < row + 1 and max(e[1], e[3]) > row]
        for sample in range(samples):
            y = row + (sample + 0.5) / samples
            for start, end in _filled_spans(row_edges, y):
                start = max(start, 0.0)
                end = min(end, float(width))
                for column in range(int(math.floor(start)), min(int(math.ceil(end)), width)):
                    overlap = min(end, column + 1) - max(start, column)
                    if overlap > 0:
                        grid[row][column] += overlap * weight
    return [[min(1.0, round(value, 9)) for value in line] for line in grid]


def _filled_spans(edges, y):
    """The spans of the line at `y` where the winding number of `edges` isn't zero."""
    crossings = sorted(
        (x1 + (y - y1) * (x2 - x1) / (y2 - y1), 1 if y2 > y1 else -1)
        for x1, y1, x2, y2 in edges
        if (y1 <= y < y2) or (y2 <= y < y1)
    )
    winding = 0
    for x, direction in crossings:
        if winding == 0:
            start = x
        winding += direction
        if winding == 0:
            yield start, x
