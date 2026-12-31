# SPDX-License-Identifier: MIT
"""schedules.py COUNT: when each rank ends in LogGOPSim and in margay, for the collectives of schedgen
and for COUNT random schedules. `loggopsim.sh` runs it"""

import collections
import os
import random
import re
import subprocess
import sys
import tempfile

LATENCY = 2500
COLLECTIVES = """binomialtreereduce binarytreebcast binomialtreebcast nwaydissemination
pipelinedring pipelinedringdep doublering gather scatter linbarrier dissemination random_bisect
random_bisect_fd_sym linear_alltoall linear_alltoallv allreduce_recdoub allreduce_ring""".split()


def output(*command):
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout


def ends(text):
    return [int(line.split()[2]) for line in text.splitlines() if line.startswith("Host")]


def both(goal, overhead):
    """the end of each rank in ns: LogGOPSim, margay"""
    output("txt2bin", "-i", goal, "-o", goal + ".bin")
    options = ["-L", LATENCY, "-o", overhead, "-g", 0, "-G", 0, "-O", 0, "-S", 65535]
    theirs = output("LogGOPSim", "-f", goal + ".bin", *map(str, options))
    return ends(theirs), ends(output("atlahs_2025", goal, f"L={LATENCY}", f"o={overhead}"))


def own_tags(text):
    """a tag for each message: the nth send with a tag and the nth receive of it get the same"""
    rank, count, lines = None, collections.Counter(), []
    for line in text.splitlines():
        if start := re.match(r"rank (\d+)", line):
            rank = start[1]
        if found := re.match(r"(.*(send|recv) \d+b (?:to|from) (\d+)) tag (\d+)(.*)", line):
            head, what, other, tag, tail = found.groups()
            way = (rank, other) if what == "send" else (other, rank)
            message = (what, *way, tag)
            line = f"{head} tag {int(tag) * 100_000 + count[message]}{tail}"
            count[message] += 1
        lines.append(line)
    return "\n".join(lines) + "\n"


def schedule(seed):
    """operations of 2 to 6 ranks that wait for up to 3 others each. every one has a CPU of its own,
    since the order of 2 that are ready at once is not defined"""
    draw = random.Random(seed)
    ranks = [[] for _ in range(draw.randint(2, 6))]
    lines = [[] for _ in ranks]

    def add(rank, operation, cpu):
        ranks[rank].append(label := f"l{len(ranks[rank]) + 1}")
        lines[rank].append(f"{label}: {operation} cpu {cpu}")
        for _ in range(draw.choice([0, 1, 1, 2, 3])):
            if earlier := ranks[rank][:-1][-6:]:
                lines[rank].append(f"{label} requires {draw.choice(earlier)}")

    for step in range(draw.randint(5, 60)):
        if draw.random() < 0.4:
            add(draw.randrange(len(ranks)), f"calc {draw.randint(1, 20_000)}", step)
        else:
            sender, receiver = draw.sample(range(len(ranks)), 2)
            size = draw.randint(1, 9)
            add(sender, f"send {size}b to {receiver} tag {step}", step)
            add(receiver, f"recv {size}b from {sender} tag {step}", step)
    blocks = [f"rank {rank} {{\n" + "\n".join(own) + "\n}\n" for rank, own in enumerate(lines)]
    return f"num_ranks {len(ranks)}\n" + "".join(blocks)


def main():
    count = int(sys.argv[1])
    with tempfile.TemporaryDirectory() as work:
        os.chdir(work)
        for name in COLLECTIVES:
            for ranks in [8, 16]:
                output("schedgen", "-p", name, "-s", str(ranks), "-d", "8", "-o", "goal")
                with open("goal") as file:
                    text = own_tags(file.read())
                with open("goal", "w") as file:
                    file.write(text)
                theirs, ours = both("goal", 0)
                apart = max(abs(a - b) for a, b in zip(theirs, ours, strict=True))
                print(f"{name}, {ranks} ranks: {max(ours)} ns, at most {apart} ns apart")
        for overhead in [0, 1500]:
            apart = 0
            for seed in range(count):
                with open("goal", "w") as file:
                    file.write(schedule(seed))
                theirs, ours = both("goal", overhead)
                apart = max(apart, *(abs(a - b) for a, b in zip(theirs, ours, strict=True)))
            print(f"{count} random schedules, o = {overhead} ns: at most {apart} ns apart")


main()
