# The Wrapped logotype

`atuin wrapped` opens with the Atuin logo. A terminal that can't show images gets a logotype in
block characters instead. The scripts in this directory generate that logotype from the official
wordmark in `../logotype.svg`, and write it to
`crates/atuin/src/command/client/wrapped/content/logotype/cells.rs`.

The scripts need Python 3.11 or later, and nothing outside its standard library.

## Regenerating the logotype

Run the generator from anywhere:

```sh
python3 crates/atuin/assets/wrapped/logotype/generate.py
```

To check that the Rust file matches the generator without writing it, add `--check`. The check
fails and prints a diff if the two differ.

## Previewing the logotype

```sh
python3 crates/atuin/assets/wrapped/logotype/preview.py
```

The preview prints the cells that the generator writes, on the film's stage. It picks the color
depth as the film does, and `--truecolor` or `--256` overrides the choice. `--both` prints the
logotype at both depths.

## Testing the parser

The wordmark's path parser has tests of its own. Run them from the repository's root:

```sh
python3 -m unittest discover -s crates/atuin/assets/wrapped/logotype
```

## How the logotype is made

- `wordmark.py` reads the wordmark's path from the SVG and measures how much of each quadrant it
  covers. Quadrant block elements give each cell 2×2 quadrants.
  - The parser handles the path commands that the wordmark uses: M, L, H, V, C, S and Z, absolute
    and relative. It raises an error on any other command, and on a wordmark with a different
    number of subpaths than the seven of "Atuin".
  - The coverage uses the nonzero rule, which SVG fills with by default.
- `canvas.py` places the wordmark on the quadrants, 6 cells tall. The x-height lands on the top
  edge of the fifth row of quadrants, and the baseline on the bottom edge of the last row, as a
  font's hinting puts them on pixel edges. The letters ink each quadrant that the wordmark covers
  at least half of. The shape has no fixes by hand.
- `canvas.py` also holds a picture of the logotype with one Oklab color per quadrant, and the
  effects that paint it: antialiasing, a vertical gradient and a drop shadow.
- `logotype.py` chooses the effects of each color depth.
  - In truecolor, the edges blend 30% of the way toward the wordmark's coverage. The letters run
    from a lighter blue at the top to a darker blue at the bottom, and a dark blue shadow falls
    half a cell to the right and down.
  - In 256 colors, the edges blend 15% of the way, and the letters keep one blue. The palette has
    no gentle steps between the stage and the blue, so a gradient would band into stripes. The
    shadow becomes a dark gray.
- `cells.py` fits each cell's four quadrants to a glyph and two colors. The 256-color cells take
  the colors that the film's own matcher picks, which `color.py` ports.

A cell of one color is a space with that background. Some terminals, such as xterm with a
TrueType font, draw block elements from the font, which can leave a thin seam between rows. A
space has no glyph, so it leaves no seam.
