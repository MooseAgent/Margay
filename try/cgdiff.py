#!/usr/bin/env python3
"""cgdiff.py A B [N] [by=line|file]: instructions of two callgrind outputs by source file (and line of `by=line`), largest differences first"""
import collections, re, sys
def read(path, by):
    files, total = {}, collections.Counter()
    current, line = None, 0
    skip = False
    for raw in open(path):
        text = raw.rstrip("\n")
        m = re.match(r"^(fl|fi|fe)=\((\d+)\)(?: (.*))?$", text)
        if m:
            if m[3]: files[m[2]] = m[3]
            current = files[m[2]]; continue
        m = re.match(r"^(cfl|cfi)=\((\d+)\)(?: (.*))?$", text)
        if m:
            if m[3]: files[m[2]] = m[3]
            continue
        if text.startswith("fn="):
            # a function begins in the file of the last fl=
            continue
        if text.startswith("calls="):
            skip = True; continue
        m = re.match(r"^(\+\d+|-\d+|\*|\d+) (\d+)$", text)
        if m:
            position = m[1]
            if position == "*": pass
            elif position[0] in "+-": line += int(position)
            else: line = int(position)
            if skip: skip = False; continue
            name = re.sub(r"^/tmp/functions/[^/]*/|^.*/rustlib/src/rust/library/", "", current or "?")
            total[(name, line) if by == "line" else name] += int(m[2])
    return total
names = [a for a in sys.argv[1:] if "=" not in a]
by = "line" if "by=line" in sys.argv else "file"
a, b = read(names[0], by), read(names[1], by)
n = int(names[2]) if len(names) > 2 else 25
print("total", sum(a.values()), sum(b.values()))
for key in sorted(set(a) | set(b), key=lambda k: -abs(b[k] - a[k]))[:n]:
    print("%10d %10d %+9d  %s" % (a[key], b[key], b[key] - a[key], key))
