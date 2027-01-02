#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""compares the speed of two commits, case by case.

  benches/compare.py BEFORE [AFTER] [layouts=0] [rounds=4] [case ..]

without AFTER it takes the files that git tracks as they are now. builds both in target/compare. a
case is a line of `CASES`, and all run unless some are named. prints what AFTER takes as a share of
BEFORE.

Cachegrind counts instructions, and misses of the two caches that count.sh has. a count is the
difference between a long run and a short one, so the setup cancels. it is the same on every machine
of one architecture. with nothing changed the share of instructions is within 0.05% of 1, and that
of misses, which depend on where the allocator puts things, within 7%. the compiler inlines by the
size of functions, so a change can move the instructions of a case that it does not touch by 1% or
2%.

times need `layouts`. where code lies in memory changes the time of a program by some percent
(Mytkowicz et al., ASPLOS 2009), so each version is linked that many times, with its functions in
another order each time. all of them run in turn, `rounds` times after one that does not count. the
interval holds 95% of the shares that come out when layouts are drawn again. `control` is BEFORE
with other layouts as a share of BEFORE: no change, so what it is off by 1 is what this method
cannot tell from nothing. a share can be compared between machines, a time cannot.
"""

import os
import random
import re
import shlex
import shutil
import statistics
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = f"{ROOT}/target/compare"

CACHEGRIND = (
    "valgrind --tool=cachegrind --cache-sim=yes --D1=49152,12,64 --LL=2097152,16,64 "
    "--cachegrind-out-file=/dev/null"
)
COUNTS = {"Instructions": r"I +refs:", "L1 misses": r"D1 +misses:", "L2 misses": r"LL misses:"}

# by name: a benchmark or an example, its arguments, and the sizes that take the place of `{}`: of
# the short run, the long one, and the one that is timed
CASES = {
    "forwarding": ("clos", "16 16 {} 1", 2_000, 6_000, 20_000),
    "forwarding-2048": ("clos", "64 32 {} 1", 300, 900, 2_000),
    "forwarding-4-threads": ("clos", "64 32 {} 4", 0, 0, 4_000),
    "credits": ("programs", "leaves=16 each=16 packets={} credits=1", 1_000, 3_000, 3_000),
    "pfc": ("irn_2018", "fat-tree roce load=70 ms={}", 2, 6, 10),
    "program": ("programs", "leaves=16 each=16 packets={} program=dequeued", 1_000, 3_000, 6_000),
    "dctcp": ("pfabric_2013", "ms={} scheme=dctcp", 3, 9, 30),
    # a visit to a switch has 1 or 2 packets
    "phost": ("pfabric_2013", "paper=phost-2015 scheme=phost ms={}", 1, 3, 15),
    "ultra-ethernet": ("ue_1_1", f"8 {WORK}/{{}}.cm gbps=800", 600_000, 1_800_000, 12_000_000),
}


def run(command, **options):
    """of a command that succeeds. the output of one that does not is the message"""
    done = subprocess.run(command, text=True, capture_output=True, **options)
    if done.returncode:
        sys.exit(f"{shlex.join(command)}\n{done.stderr[-3000:]}")
    return done


def git(*words):
    return run(["git", "-C", ROOT, *words]).stdout.strip()


def permutation(path, hosts, size, among):
    """each of the first `among` hosts sends so many bytes to the one half of them away"""
    lines = [f"Nodes {hosts}", f"Connections {among}"]
    for at in range(among):
        lines.append(f"{at}->{(at + among // 2) % among} id {at + 1} start 0 size {size}")
    with open(path, "w") as file:
        print(*lines, sep="\n", file=file)


class Version:
    """a commit, built"""

    def __init__(self, commit):
        # a commit that no branch has, or nothing where nothing has changed
        commit = commit or git("stash", "create") or "HEAD"
        self.commit = git("rev-parse", f"{commit}^{{commit}}")
        # other flags, another program
        flags = os.environ.get("RUSTFLAGS", "").replace("/", "_").split()
        self.source = f"{WORK}/{'-'.join([self.commit, *flags])}"
        if not os.path.exists(self.source):
            os.makedirs(f"{self.source}.new", exist_ok=True)
            archive = f"{WORK}/{self.commit}.tar"
            git("archive", "-o", archive, self.commit)
            run(["tar", "-xf", archive, "-C", f"{self.source}.new"])
            os.remove(archive)
            os.rename(f"{self.source}.new", self.source)

    def build(self, program):
        """the path of the program, which has the command that links it beside it"""
        built = f"{self.source}/{program}"
        if os.path.exists(f"{built}.link"):
            return built
        is_bench = os.path.exists(f"{self.source}/benches/{program}.rs")
        what = ["--bench", program, "--profile=bench"] if is_bench else ["--example", program, "-r"]
        command = ["cargo", "rustc", "--locked", "--features=mimalloc", *what, "--"]
        command += [*lld(), "-Csave-temps", "-Cstrip=none", "--print=link-args"]
        target = {**os.environ, "CARGO_TARGET_DIR": f"{self.source}/target"}
        output = run(command, cwd=self.source, env=target).stdout
        link = [line for line in output.splitlines() if ' "-o" "' in line][-1]
        path = re.search(r'"-o" "([^"]*)"', link)[1]
        shutil.copy(path, built)
        with open(f"{built}.link", "w") as file:
            file.write(link.replace(f'"-o" "{path}"', '"-o"'))
        return built

    def arranged(self, program, seed):
        """the program with its functions in another order"""
        built = self.build(program)
        options = f'"-o" "{built}.{seed}" "-Wl,--shuffle-sections=.text*={seed}"'
        with open(f"{built}.link") as file:
            run(["sh", "-c", file.read().replace('"-o"', options)], cwd=self.source)
        return f"{built}.{seed}"


def lld():
    """Rust links with lld on x86-64 alone, and only lld changes the order"""
    if os.uname().machine == "x86_64":
        return []
    sysroot = run(["rustc", "--print", "sysroot"], cwd=ROOT).stdout.strip()
    for path, names, _ in os.walk(sysroot):
        if "gcc-ld" in names:
            return ["-Clink-arg=-fuse-ld=lld", f"-Clink-arg=-B{path}/gcc-ld"]
    return ["-Clink-arg=-fuse-ld=lld"]


def counts(program, case):
    """of the traffic alone"""
    _, arguments, *sizes, _ = CASES[case]
    # mimalloc would give memory back by the clock
    settings = {**os.environ, "MIMALLOC_PURGE_DELAY": "-1"}
    short, long = (
        run([*CACHEGRIND.split(), program, *arguments.format(size).split()], env=settings).stderr
        for size in sizes
    )
    for name, pattern in COUNTS.items():
        first, last = (
            int(re.search(pattern + r" +([\d,]+)", errors)[1].replace(",", ""))
            for errors in (short, long)
        )
        if last <= first:
            sys.exit(f"{case}: {name} of the long run {last}, and of the short one {first}")
        yield last - first


def times(programs, case, rounds):
    """median seconds of each program"""
    arguments = CASES[case][1].format(CASES[case][-1]).split()
    samples = [[] for _ in programs]
    for turn in range(rounds + 1):
        # each at another place of the round
        for at in range(len(programs)):
            which = (at + turn * 7) % len(programs)
            began = time.perf_counter()
            run([programs[which], *arguments])
            if turn > 0:
                samples[which].append(time.perf_counter() - began)
    return [statistics.median(some) for some in samples]


def share(after, before):
    """of the means, with the interval"""
    draw = random.Random(1)

    def again(of):
        return statistics.fmean(draw.choices(of, k=len(of)))

    drawn = sorted(again(after) / again(before) for _ in range(4_000))
    mean = statistics.fmean(after) / statistics.fmean(before)
    return f"{mean:.3f} ({drawn[100]:.3f} to {drawn[-101]:.3f})"


def main():
    words = sys.argv[1:]
    settings = {"layouts": 0, "rounds": 4}
    for word in [word for word in words if "=" in word]:
        name, _, value = word.partition("=")
        if name not in settings or not value.isdigit():
            sys.exit(__doc__)
        settings[name] = int(value)
    words = [word for word in words if "=" not in word]
    cases = [word for word in words if word in CASES] or list(CASES)
    commits = [word for word in words if word not in CASES]
    if len(commits) not in (1, 2):
        sys.exit(__doc__)
    os.makedirs(WORK, exist_ok=True)
    for size in CASES["ultra-ethernet"][2:]:
        permutation(f"{WORK}/{size}.cm", 128, size, 128)
    before, after = (Version(commit) for commit in (commits + [None])[:2])
    layouts = settings["layouts"]
    columns = ["Case", *COUNTS, *(["Time", "Control"] if layouts else [])]
    print(f"| {' | '.join(columns)} |\n|{' --- |' * len(columns)}", flush=True)
    for case in cases:
        name, _, short, *_ = CASES[case]
        if not (short or layouts):
            continue
        programs = [version.build(name) for version in (before, after)]
        # threads wait for each other, and how long is not the same on every run
        row = ["not counted"] * len(COUNTS)
        if short:
            counted = zip(*(counts(program, case) for program in programs))
            row = [f"{last / first:.4f}" for first, last in counted]
        if layouts:
            seeds = range(1, layouts + 1)
            all_of = [before.arranged(name, seed) for seed in seeds]
            all_of += [before.arranged(name, 1_000 + seed) for seed in seeds]
            all_of += [after.arranged(name, seed) for seed in seeds]
            took = times(all_of, case, settings["rounds"])
            first, control, second = (took[at : at + layouts] for at in range(0, 3 * layouts, layouts))
            row += [share(second, first), share(control, first)]
        print(f"| {' | '.join([case, *row])} |", flush=True)


if __name__ == "__main__":
    main()
