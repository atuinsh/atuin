#!/usr/bin/env python3
"""Shows the logotype on the film's stage, as the film draws it at the terminal's color depth.

Usage: python3 preview.py [--truecolor | --256 | --both]

The preview picks the color depth as the film does: truecolor needs COLORTERM=truecolor or 24bit,
and inside tmux, the tmux client also needs the RGB feature. Everything else gets 256 colors.
"""

import argparse
import os
import subprocess
import sys

import color
import logotype


def inside_tmux():
    return (
        "TMUX" in os.environ
        or os.environ.get("TERM", "").startswith("tmux")
        or os.environ.get("TERM_PROGRAM") == "tmux"
    )


def tmux_keeps_true_color():
    if "TMUX" not in os.environ:
        return False
    try:
        answer = subprocess.run(
            ["tmux", "display-message", "-p", "#{client_termfeatures}"],
            capture_output=True,
            text=True,
            timeout=0.3,
            stdin=subprocess.DEVNULL,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    return answer.returncode == 0 and "RGB" in answer.stdout.strip().split(",")


def detect_truecolor():
    if os.environ.get("COLORTERM", "").lower() not in ("truecolor", "24bit"):
        return False
    return not inside_tmux() or tmux_keeps_true_color()


def sgr(layer, value):
    """The escape that sets the foreground (layer 38) or background (layer 48) to `value`."""
    if isinstance(value, int):
        return f"\x1b[{layer};5;{value}m"
    return "\x1b[{};2;{};{};{}m".format(layer, *value)


def show(built, truecolor):
    """Prints the logotype at one depth, with a label and a margin of the stage around it."""
    rows = built.truecolor if truecolor else built.ansi256
    stage = sgr(48, color.STAGE_RGB if truecolor else color.nearest_ansi256(color.STAGE_RGB))
    label = "truecolor" if truecolor else "256 colors"
    lines = ["", f"  {label} · {len(rows[0])} × {len(rows)} cells", ""]
    for row in rows:
        cells = []
        for cell in row:
            background = stage if cell.bg is None else sgr(48, cell.bg)
            foreground = "" if cell.fg is None else sgr(38, cell.fg)
            cells.append(background + foreground + cell.glyph)
        lines.append("  " + "".join(cells) + stage)
    lines.append("")
    sys.stdout.write("".join(stage + line + "\x1b[K\x1b[0m\n" for line in lines))


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    depth = parser.add_mutually_exclusive_group()
    depth.add_argument("--truecolor", dest="depths", action="store_const", const=[True])
    depth.add_argument("--256", dest="depths", action="store_const", const=[False])
    depth.add_argument("--both", dest="depths", action="store_const", const=[True, False])
    args = parser.parse_args()
    built = logotype.build()
    for truecolor in args.depths or [detect_truecolor()]:
        show(built, truecolor)


if __name__ == "__main__":
    main()
