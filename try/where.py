#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""where.py NAME COMMIT CASE PROGRAM ARGS..: instructions in user mode by source line, of a program
of that commit: samples every so many of them with perf, and asks addr2line for the lines. prints
`@where name|case|share|function|file:line`, and the sum"""
import collections
import os
import re
import subprocess
import sys

name, commit, case, program, *args = sys.argv[1:]
root = os.getcwd()
source = f"/tmp/src-{name}"
if not os.path.exists(source):
    subprocess.run(["git", "worktree", "add", "-f", "-q", "--detach", source, commit], check=True)
what = ["--bench", program, "--profile", "bench"]
if not os.path.exists(f"{source}/benches/{program}.rs"):
    what = ["--example", program, "--release"]
env = dict(os.environ, CARGO_TARGET_DIR=f"/tmp/target-{name}", CARGO_PROFILE_BENCH_DEBUG="line-tables-only",
           CARGO_PROFILE_RELEASE_DEBUG="line-tables-only", CARGO_PROFILE_BENCH_STRIP="false", CARGO_PROFILE_RELEASE_STRIP="false")
build = subprocess.run(["cargo", "build", "--locked", "--features", "mimalloc", *what, "--message-format=json"],
                       cwd=source, env=env, capture_output=True, text=True)
if build.returncode:
    sys.exit(build.stderr[-3000:])
binary = re.findall(r'"executable":"([^"]+)"', build.stdout)[-1]
perf = os.environ.get("PERF", "perf")
subprocess.run([perf, "record", "-q", "-e", "instructions:u", "-c", "100003", "-o", "/tmp/perf.data", "--", binary, *args],
               check=True, stdout=subprocess.DEVNULL, cwd="/tmp")
script = subprocess.run([perf, "script", "-i", "/tmp/perf.data", "-F", "ip,sym,symoff,dso"], capture_output=True, text=True, check=True).stdout
# perf gives addresses of the process: take them back to those of the file
count = collections.Counter()
symbols = collections.Counter()
for line in script.splitlines():
    ip = line.split()
    if ip:
        count[int(ip[0], 16)] += 1
        symbol = re.sub(r"\+0x[0-9a-f]+ \(.*$", "", line.strip().split(" ", 1)[-1])
        symbols[re.sub(r"::h[0-9a-f]{16}$", "", symbol.strip())[:230]] += 1
segments = subprocess.run(["readelf", "-lW", binary], capture_output=True, text=True).stdout
pie = "DYN" in subprocess.run(["readelf", "-hW", binary], capture_output=True, text=True).stdout
maps = subprocess.run([perf, "script", "-i", "/tmp/perf.data", "--show-mmap-events"], capture_output=True, text=True).stdout
offset = 0
for line in maps.splitlines():
    found = re.search(r"\[(0x[0-9a-f]+)\((0x[0-9a-f]+)\) @ (0x[0-9a-f]+|0).*r-xp (.*)$", line)
    if found and os.path.basename(found[4].strip()) == os.path.basename(binary):
        start, page = int(found[1], 16), int(found[3], 16)
        for load in re.findall(r"LOAD\s+(0x[0-9a-f]+) (0x[0-9a-f]+) 0x[0-9a-f]+ (0x[0-9a-f]+) 0x[0-9a-f]+ R E", segments):
            at, virtual, size = (int(x, 16) for x in load)
            offset = start - (virtual - at + page)
addresses = sorted(count)
asked = "\n".join(hex(a - offset) for a in addresses)
lines = subprocess.run(["addr2line", "-f", "-C", "-e", binary], input=asked, capture_output=True, text=True).stdout.splitlines()
by = collections.Counter()
for k, address in enumerate(addresses):
    function, place = lines[2 * k], lines[2 * k + 1]
    place = re.sub(r" \(discriminator.*", "", place)
    place = re.sub(r"^.*/(src|library)/", r"\1/", place)
    function = re.sub(r"<.*>", "<>", function)[:60]
    by[function, place] += count[address]
total = sum(count.values())
print(f"@sum {name}|{case}|{total * 100003}")
for symbol, number in symbols.most_common(25):
    print(f"@symbol {name}|{case}|{number * 100003}|{symbol}")
for (function, place), number in by.most_common(400):
    print(f"@where {name}|{case}|{number * 100003}|{function}|{place}")
