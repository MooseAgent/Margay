#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""puts measured speeds into the tables of docs/performance.md.

  benches/page.py FILE ..

a FILE is what the workflow `speeds` saves of one machine: the line of lscpu that names the CPU, and
the output of speeds.py or of reproductions/times.py. a table shows one CPU of each architecture, the
one that most machines had that ran speeds.py: of each machine the least of its runs, and the median
of these. a speedup is the range over all machines. prints the ranges that the text needs, which is
changed by hand.
"""

import collections
import os
import re
import statistics
import sys

from speeds import FABRICS, PROGRAMS, TREES

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PAGE = f"{ROOT}/docs/performance.md"
sys.path.append(f"{ROOT}/reproductions")
from times import CASES  # noqa: E402

BOTH = X86, ARM = "x86-64", "arm64"
LABELS = {
    "none": "nothing more",
    "csig": "handle packets at egress (CSIG)",
    "pass": "handle packets at ingress, and forward them",
    "tables": "pick the port at ingress from a table",
    "drill": "read 3 queues at ingress (DRILL)",
    "dequeued": "hear of every packet that leaves its queue",
    "buffer": "share a buffer by dynamic thresholds",
    "pfc": "the same with PFC",
    "credits": "credit-based flow control",
}


class Machine:
    """by name the least of its runs"""

    def __init__(self, path):
        with open(path) as file:
            text = file.read()
        cpu = re.search(r"Model name: *(.*)", text)[1]
        self.architecture = ARM if "Neoverse" in cpu else X86
        rest = r"AMD |Intel\(R\) |\(R\)|Platinum | \d+-Core Processor"
        self.cpu = re.sub(rest, "", cpu, flags=re.I).replace("XEON", "Xeon")
        runs = collections.defaultdict(list)
        for name, speed, memory in re.findall(r"^(\S+) ([\d.]+) n?s (\d+) MiB$", text, re.M):
            runs[name].append(float(speed))
            runs[f"{name} memory"].append(float(memory))
        for name, who, seconds in re.findall(r"^(\S+) (other|margay) ([\d.]+)$", text, re.M):
            runs[f"{name} {who}"].append(float(seconds))
        for name, counts in re.findall(r"^(count/\S+) (.*)$", text, re.M):
            counts = re.findall(r"[\d.]+(?= [im])", counts)
            for what, count in zip(("instructions", "first", "second"), counts):
                runs[f"{name} {what}"].append(float(count))
        self.least = {name: min(some) for name, some in runs.items()}


class Machines:
    def __init__(self, paths):
        self.all = [Machine(path) for path in paths]
        ran = [one for one in self.all if "leaf-spine/256/1" in one.least]
        self.cpu = {
            which: statistics.mode(one.cpu for one in ran if one.architecture == which)
            for which in BOTH
        }

    def of(self, architecture):
        return [one for one in self.all if one.architecture == architecture]

    def at(self, architecture, name):
        """the median"""
        cpu = self.cpu[architecture]
        some = [one.least[name] for one in self.all if one.cpu == cpu and name in one.least]
        if not some:
            sys.exit(f"{name} has not run on any {cpu}")
        return statistics.median(some)

    def both(self, name, show):
        return [show(self.at(which, name)) for which in BOTH]

    def rows(self, labels, names, show):
        """one for each CPU. the second leaves the labels out"""
        for at, which in enumerate(BOTH):
            cells = [show(self.at(which, name)) for name in names]
            yield [*("" if at else label for label in labels), self.cpu[which], *cells]

    def times(self, pairs):
        """on both, how many times as long the first of a pair takes: the range over machines"""
        for which in BOTH:
            shares = [
                one.least[first] / one.least[second]
                for one in self.of(which)
                for first, second in pairs
                if first in one.least and second in one.least
            ]
            least, most = (f"{digits(edge(shares))}x" for edge in (min, max))
            yield least if least == most else f"{least} to {most}"


def digits(number):
    return f"{number:,.0f}" if number >= 9.95 else f"{number:.1f}"


def seconds(number):
    places = 2 if number < 0.995 else 1 if number < 99.5 else 0
    return f"{number:.{places}f} s"


def memory(mib):
    return f"{mib / 1024:.1f} GiB" if mib >= 1_000 else f"{mib:.0f} MiB"


def put(page, heading, head, rows):
    """the page with another first table after `heading`"""
    lines = page.split("\n")
    first = lines.index(heading)
    while not lines[first].startswith("|"):
        first += 1
    last = first
    while lines[last].startswith("|"):
        last += 1
    lines[first:last] = [f"| {' | '.join(row)} |" for row in (head, ["---"] * len(head), *rows)]
    return "\n".join(lines)


def beside(machines):
    yield ["Reproduction", "Scenario", "Simulator", "Time", "margay", f"Speedup, {X86}", ARM]
    for name, (title, scenario, simulator, *_) in CASES.items():
        page = f"reproductions/{name.split('/')[0]}/README.md"
        if name == "astra-sim":
            page = "bindings/README.md#astra-sim"
        pair = f"{name} other", f"{name} margay"
        took = [seconds(machines.at(ARM, who)) for who in pair]
        yield [f"[{title}](../{page})", scenario, simulator, *took, *machines.times([pair])]


def sizes(machines):
    yield ["Hosts", "Switches", "CPU", "1 thread", "2", "3", "4", "`Sequential`"]
    for hosts, size in FABRICS.items():
        labels = f"{hosts:,}", f"{sum(map(int, size.split())):,}"
        names = [f"leaf-spine/{hosts}/{threads}" for threads in (1, 2, 3, 4, 0)]
        yield from machines.rows(labels, names, digits)


def trees(machines):
    yield ["Hosts", "Switches", "CPU", "1 thread", "2", "4", "Memory on 1 thread"]
    for hosts, k in TREES.items():
        name = f"ultra-ethernet/{hosts}"
        labels = f"{hosts:,}", f"{5 * k * k // 4:,}"
        times = machines.rows(labels, [f"{name}/{threads}" for threads in (1, 2, 4)], seconds)
        for row, used in zip(times, machines.both(f"{name}/1 memory", memory)):
            yield [*row, used]


def floor(machines):
    times = [f"{machines.cpu[which]}, ns" for which in BOTH]
    yield ["Hosts", "Program", *times, f"Instructions, {X86}", ARM, "L1 misses", "L2 misses"]
    for hosts in list(FABRICS)[:3]:
        for who, run, count in (
            ("floor", f"floor/{hosts}", f"count/floor/{hosts}"),
            ("margay", f"leaf-spine/{hosts}/1", f"count/clos/{hosts}"),
        ):
            counts = machines.both(f"{count} instructions", digits)
            # the same on both but for where the allocator puts things
            misses = [machines.at(ARM, f"{count} {cache}") for cache in ("first", "second")]
            misses = [f"{miss:.1f}" for miss in misses]
            yield [f"{hosts:,}", who, *machines.both(run, digits), *counts, *misses]


def programs(machines):
    cpus = [[f"{machines.cpu[which]}, 256 hosts", "2,048"] for which in BOTH]
    yield ["At every switch", *cpus[0], *cpus[1]]
    for name in PROGRAMS:
        few, many = (machines.both(f"program/{name}/{hosts}", digits) for hosts in (256, 2_048))
        yield [LABELS[name], few[0], many[0], few[1], many[1]]


def relay(machines):
    yield ["Nodes", "Pending events", "CPU", "1 thread", "2", "`Sequential`"]
    for nodes, pending in (1_000, 100_000), (100_000, 1_000_000):
        names = [f"relay/{nodes}/{threads}" for threads in (1, 2, 0)]
        yield from machines.rows([f"{nodes:,}", f"{pending:,}"], names, digits)


def links(machines):
    yield ["Link, km", "Passes ahead", *machines.cpu.values()]
    for km in 0, 1, 10, 100, 1_000:
        # 5 us a km, and 770 ns a pass
        yield [f"{km:,}", f"{km * 5_000 // 770:,}", *machines.both(f"long/{km}", digits)]


TABLES = {
    "## Beside other simulators": beside,
    "## Network size": sizes,
    "### Ultra Ethernet": trees,
    "## The floor": floor,
    "## Switch programs and shared buffers": programs,
    "## Short cycles": relay,
    "## Long links": links,
}


def ranges():
    """what the text says: how many times as long the first of a pair takes"""
    sizes, small, some = list(FABRICS), list(FABRICS)[:3], (1_024, 8_192)
    yield "leaf-spine, 1 thread to 4", [(f"leaf-spine/{n}/1", f"leaf-spine/{n}/4") for n in sizes]
    yield "`Sequential` to 1 thread", [(f"leaf-spine/{n}/0", f"leaf-spine/{n}/1") for n in sizes]
    yield "relay, the same", [(f"relay/{n}/0", f"relay/{n}/1") for n in (1_000, 100_000)]
    yield "hosts that act at once", [(f"at-once/{n}", f"leaf-spine/{n}/1") for n in small]
    yield "to the floor", [(f"leaf-spine/{n}/1", f"floor/{n}") for n in small]
    trees = [(f"ultra-ethernet/{n}/1", f"ultra-ethernet/{n}/4") for n in TREES]
    yield "Ultra Ethernet, 1 thread to 4", trees
    yield "in one corner", [("ultra-ethernet-corner/1", "ultra-ethernet-corner/4")]
    yield "at 100 Gb/s to 800", [("ultra-ethernet/8192/1", "ultra-ethernet-800g/8192")]
    for name in "uet-htsim", "no-mimalloc", "no-profile":
        yield name, [(f"{name}/{n}", f"ultra-ethernet/{n}/1") for n in some]


def main():
    machines = Machines(sys.argv[1:])
    with open(PAGE) as file:
        page = file.read()
    for heading, table in TABLES.items():
        head, *rows = table(machines)
        page = put(page, heading, head, rows)
    with open(PAGE, "w") as file:
        file.write(page)
    print("machines:", *sorted(collections.Counter(one.cpu for one in machines.all).items()))
    for what, pairs in ranges():
        print(f"{what}:", *machines.times(pairs), sep=" | ")
    print("credits counted at once, ns:", *machines.both("program/credits-at-once/256", digits))
    for hosts in 8_192, 100_000:
        for threads in 1, 4:
            used = machines.both(f"leaf-spine/{hosts}/{threads} memory", memory)
            print(f"memory of {hosts} hosts on {threads}:", *used)
    for hosts in 1_024, 8_192:
        name = f"uet-htsim/{hosts}"
        print(f"{name}:", *machines.both(name, seconds), *machines.both(f"{name} memory", memory))


if __name__ == "__main__":
    main()
