#!/usr/bin/env python3
"""cgfn.py A B [N]: instructions of two callgrind outputs by function, without generics, largest differences first"""
import collections, re, sys
def strip(name):
    # drop generic arguments, keep <X as Y>::f readable
    out, depth = [], 0
    name = name.replace("margay::", "").replace("->", "=>")
    for c in name:
        if c == "<": depth += 1
        if depth <= 1: out.append(c)
        if c == ">": depth -= 1
    return re.sub(r"\s+", " ", "".join(out))[:110]
def read(path):
    names, total, current, skip = {}, collections.Counter(), None, False
    calls = collections.Counter()
    for raw in open(path):
        text = raw.rstrip("\n")
        m = re.match(r"^(c?fn)=\((\d+)\)(?: (.*))?$", text)
        if m:
            if m[3]: names[m[2]] = m[3]
            if m[1] == "fn": current = names[m[2]]
            else: callee = names[m[2]]
            continue
        if text.startswith("calls="):
            calls[strip(callee)] += int(text[6:].split()[0]); skip = True; continue
        m = re.match(r"^(\+\d+|-\d+|\*|\d+) (\d+)$", text)
        if m:
            if skip: skip = False; continue
            total[strip(current or "?")] += int(m[2])
    return total, calls
(a, ca), (b, cb) = read(sys.argv[1]), read(sys.argv[2])
n = int(sys.argv[3]) if len(sys.argv) > 3 else 25
print("total", sum(a.values()), sum(b.values()))
for key in sorted(set(a) | set(b), key=lambda k: -abs(b[k] - a[k]))[:n]:
    print("%10d %10d %+9d  calls %8d %8d  %s" % (a[key], b[key], b[key] - a[key], ca[key], cb[key], key))
