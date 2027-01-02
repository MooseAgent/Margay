#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""measures the speeds of docs/performance.md on this machine, but for those beside other
simulators, which are of reproductions/times.py.

  benches/speeds.py [rounds=5] [name ..]

builds the programs, and runs all in turn, `rounds` times, so that a slow minute of the machine hits
each of them. with names, only the runs whose names start with one of them. prints a line for each
run: its name, ns per packet-hop or per event, or else seconds of the whole program, and its peak
memory. then what count.sh counts, which is the same each time. page.py makes the tables.

needs valgrind, and what reproductions/uet-htsim.sh builds uet-htsim with.
"""

import json
import os
import re
import shutil
import subprocess
import sys
import time

from compare import permutation

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = f"{ROOT}/target/speeds"

# arguments of clos and floor by the number of hosts
FABRICS = {256: "16 16", 2_048: "64 32", 8_192: "128 64", 100_000: "1000 100"}
PACKETS = {256: 20_000, 2_048: 2_500, 8_192: 600, 100_000: 100}
# k of a fat tree by the number of hosts
TREES = {1_024: 16, 8_192: 32, 27_648: 48, 65_536: 64, 101_306: 74}
PROGRAMS = {
    "none": "",
    "csig": "program=csig",
    "pass": "program=pass",
    "tables": "program=tables",
    "drill": "program=drill",
    "dequeued": "program=dequeued",
    "buffer": "buffer=1",
    "pfc": "buffer=2",
    "credits": "credits=1",
}


def traffic(hosts, size, among=None):
    """each of the first `among` hosts sends so many bytes to the one half of them away"""
    path = f"{WORK}/{hosts}-{size}-{among or hosts}.cm"
    if not os.path.exists(path):
        permutation(path, hosts, size, among or hosts)
    return path


def runs():
    """by name: the program and its arguments"""
    for hosts, fabric in FABRICS.items():
        for threads in range(5):
            yield f"leaf-spine/{hosts}/{threads}", f"clos {fabric} {PACKETS[hosts]} {threads}"
    for hosts, tree in TREES.items():
        for threads in 1, 2, 4:
            yield (
                f"ultra-ethernet/{hosts}/{threads}",
                f"ue_1_1 {tree} {traffic(hosts, 500_000)} threads={threads}",
            )
    yield "ultra-ethernet-800g/8192", f"ue_1_1 32 {traffic(8_192, 500_000)} gbps=800"
    for threads in 1, 2, 4:
        flows = traffic(8_192, 2_000_000, 2_048)
        yield f"ultra-ethernet-corner/{threads}", f"ue_1_1 32 {flows} threads={threads}"
    for hosts in 1_024, 8_192:
        yield f"uet-htsim/{hosts}", uet_htsim(traffic(hosts, 500_000))
    for hosts in 256, 2_048, 8_192:
        yield f"floor/{hosts}", f"floor {FABRICS[hosts]} {PACKETS[hosts]}"
        leaves, each = FABRICS[hosts].split()
        size = f"leaves={leaves} each={each} packets={PACKETS[hosts]}"
        yield f"at-once/{hosts}", f"programs {size} host=0"
        for name, options in PROGRAMS.items():
            if hosts < 8_192:
                yield f"program/{name}/{hosts}", f"programs {size} {options}"
    yield "program/credits-at-once/256", "programs packets=20000 credits=1 latency=0"
    for nodes, tokens in (1_000, 100), (100_000, 10):
        for threads in 0, 1, 2:
            yield f"relay/{nodes}/{threads}", f"relay {nodes} {tokens} {threads}"
    for km in 0, 1, 10, 100, 1_000:
        yield f"long/{km}", f"long {km}"
    # what README.md says of them
    for hosts in 1_024, 8_192:
        command = f"ue_1_1 {TREES[hosts]} {traffic(hosts, 500_000)}"
        yield f"no-mimalloc/{hosts}", f"no-mimalloc-{command}"
        yield f"no-profile/{hosts}", f"no-profile-{command}"


def uet_htsim(flows):
    return f"{ROOT}/reproductions/uet-htsim.sh -tm {flows} -sender_cc_only -end 200000 -o log"


def build(kind, benches, *features, **settings):
    """puts the programs into WORK, their names after `kind`"""
    command = ["cargo", "build", "--release", "--locked", "--message-format=json", *features]
    command += ["--example=ue_1_1", *(f"--bench={bench}" for bench in benches)]
    settings = {**os.environ, **settings}
    done = subprocess.run(command, cwd=ROOT, env=settings, stdout=subprocess.PIPE, text=True)
    if done.returncode:
        sys.exit("the build failed")
    for line in done.stdout.splitlines():
        made = json.loads(line)
        if made.get("executable"):
            shutil.copy(made["executable"], f"{WORK}/{kind}{made['target']['name']}")


def run(command):
    """seconds, peak memory in MiB, and the end of the output"""
    with open(f"{WORK}/output", "w+b") as output:
        start = time.monotonic()
        child = subprocess.Popen(command.split(), cwd=WORK, stdout=output, stderr=output)
        _, status, used = os.wait4(child.pid, 0)
        took = time.monotonic() - start
        child.returncode = os.waitstatus_to_exitcode(status)
        # not all of it: a child begins with the memory of this script as its peak
        output.seek(max(0, output.seek(0, os.SEEK_END) - 2_000))
        text = output.read().decode(errors="replace")
    if child.returncode:
        sys.exit(f"{command}\n{text}")
    return took, used.ru_maxrss / 1024, text


def main():
    names, rounds = sys.argv[1:], 5
    if names and names[0].startswith("rounds="):
        rounds = int(names.pop(0)[7:])
    names = tuple(names) or ("",)
    os.makedirs(WORK, exist_ok=True)
    os.environ["PATH"] = f"{WORK}:{os.environ['PATH']}"
    chosen = {name: command for name, command in runs() if name.startswith(names)}
    if not chosen:
        sys.exit(__doc__)
    build("", ["clos", "floor", "programs", "relay", "long"], "--features=mimalloc")
    build("no-mimalloc-", [])
    default = {"CARGO_PROFILE_RELEASE_LTO": "false", "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "16"}
    build("no-profile-", [], "--features=mimalloc", **default)
    # builds it too
    run(uet_htsim(traffic(1_024, 1_000)))
    for _ in range(rounds):
        for name, command in chosen.items():
            took, memory, output = run(command)
            per = re.search(r"([\d.]+) ns per", output)
            speed = f"{per[1]} ns" if per else f"{took:.3f} s"
            print(f"{name} {speed} {memory:.0f} MiB", flush=True)
    for program in "clos", "floor":
        for hosts in 256, 2_048, 8_192:
            name = f"count/{program}/{hosts}"
            if name.startswith(names):
                fabric, packets = FABRICS[hosts], PACKETS[hosts] // 10
                sizes = [f"{fabric} {packets}", f"{fabric} {3 * packets}"]
                count = [f"{ROOT}/benches/count.sh", f"{WORK}/{program}", *sizes]
                done = subprocess.run(count, check=True, stdout=subprocess.PIPE, text=True)
                print(name, done.stdout, end="", flush=True)


if __name__ == "__main__":
    main()
