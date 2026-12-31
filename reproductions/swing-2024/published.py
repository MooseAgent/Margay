#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""the points of a plot that the authors of Swing published with their simulator.

usage: published.py <swing-allreduce-sim> <shape>, as 8x8

prints the algorithm, the bytes of the vector, the goodput in Gb/s and the time in us. the plots
are lines in a PDF, with 6 decimals: a point is right to 0.00001 Gb/s."""

import re
import sys
import zlib

COLOURS = {
    (0.267, 0.451, 0.616): "swing",
    (0.557, 0.451, 0.682): "mirrored",
    (0.831, 0.525, 0.251): "doubling",
    (0.694, 0.278, 0.263): "bucket",
    (0.325, 0.565, 0.271): "rings",
}


def lines(pdf):
    """colour, width and points of every line of the page"""
    streams = re.findall(rb"stream\r?\n(.*?)endstream", pdf, re.S)
    inflate = lambda stream: zlib.decompressobj().decompress(stream)
    page = max((inflate(s) for s in streams if s[:1] == b"\x78"), key=lambda s: s.count(b" l\n"))
    colour, width, points, numbers = (), 0.0, [], []
    for word in page.decode("latin-1").split():
        try:
            numbers.append(float(word))
            continue
        except ValueError:
            pass
        if word == "RG":
            colour = tuple(round(part, 3) for part in numbers[-3:])
        elif word == "w":
            width = numbers[-1]
        elif word == "m":
            points = [tuple(numbers[-2:])]
        elif word == "l":
            points.append(tuple(numbers[-2:]))
        elif word == "S":
            yield colour, width, points
        numbers = []


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: published.py <swing-allreduce-sim> <shape>")
    tree, shape = sys.argv[1:]
    with open(f"{tree}/benchmarks/plots_paper/torus_{shape}.pdf", "rb") as file:
        drawn = list(lines(file.read()))
    level = lambda points: len(points) == 2 and points[0][1] == points[1][1]
    grid = sorted({points[0][1] for _, width, points in drawn if width == 0.3 and level(points)})
    # between two lines of the grid
    step = 100 if shape.count("x") == 1 else 200
    curves = {}
    for colour, width, points in drawn:
        if width == 2.5 and len(points) > 12:
            # the inset with the gain of Swing has its colour, and comes later
            curves.setdefault(COLOURS[colour], points)
    for name in COLOURS.values():
        for place, (_, y) in enumerate(curves.get(name, [])):
            size = 32 * 4**place
            goodput = (y - grid[0]) / (grid[1] - grid[0]) * step
            print(f"{name} {size} {goodput:.3f} {size * 8e-3 / goodput:.3f}")


if __name__ == "__main__":
    main()
