#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""ratios.py RAW NAME..: for each case and version the ratio to the first version, with the interval
that holds 95% of the ratios when the layouts are drawn again. RAW: lines of case|name.layout|numbers"""
import collections
import random
import statistics
import sys

WHAT = ["time", "cycles", "instructions", "mispredictions", "L1 misses"]


def main():
    raw, *names = sys.argv[1:]
    samples = collections.defaultdict(lambda: collections.defaultdict(list))
    cases = []
    with open(raw) as file:
        for line in file:
            case, one, numbers = line.rstrip("\n").split("|")
            name, layout = one.rsplit(".", 1)
            if case not in cases:
                cases.append(case)
            for what, number in zip(WHAT, numbers.split()):
                samples[case, what, name][int(layout)].append(float(number))
    draw = random.Random(1)
    mean = statistics.fmean
    for case in cases:
        for what in WHAT:
            of = {name: [statistics.median(runs) for runs in samples[case, what, name].values()] for name in names}
            first = of[names[0]]
            if not first:
                continue
            for name in names[1:]:
                again = lambda layouts: mean(draw.choices(layouts, k=len(layouts)))
                ratios = sorted(again(of[name]) / again(first) for _ in range(4000))
                print(f"{case} | {what} | {name} | {mean(of[name]) / mean(first):.4f} | {ratios[100]:.4f} | {ratios[3899]:.4f}")


main()
