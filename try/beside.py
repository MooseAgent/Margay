#!/usr/bin/env python3
"""beside2.py NS2 MARGAY [until_us] [incast]: the same messages in both, lines `from to bytes start ns`"""
import sys, collections
def alone(size, src, dst): return (2500.0 if src // 16 == dst // 16 else 3500.0) + size * 0.08
until = float(sys.argv[3]) * 1e3 if len(sys.argv) > 3 else 1e18
begin = float(sys.argv[4]) * 1e3 if len(sys.argv) > 4 else 0
no_incast = len(sys.argv) > 5
def read(path):
    of = collections.defaultdict(list)
    for line in open(path):
        w = line.split()
        if len(w) != 5 or not w[0].isdigit(): continue
        of[int(w[0]), int(w[1]), int(w[2])].append((float(w[3]), float(w[4])))
    return of
theirs, ours = read(sys.argv[1]), read(sys.argv[2])
pairs, lost = [], [0, 0]
for key in set(theirs) | set(ours):
    a, b = sorted(theirs.get(key, [])), sorted(ours.get(key, []))
    i = j = 0
    while i < len(a) and j < len(b):
        if abs(a[i][0] - b[j][0]) < 50: pairs.append((key, a[i], b[j])); i += 1; j += 1
        elif a[i][0] < b[j][0]: lost[0] += a[i][0] < until; i += 1
        else: lost[1] += b[j][0] < until; j += 1
    lost[0] += sum(x[0] < until for x in a[i:]); lost[1] += sum(x[0] < until for x in b[j:])
pairs = [p for p in pairs if begin <= p[1][0] < until and not (no_incast and p[0][2] == 500000)]
def q(v, s): v = sorted(v); return v[int((len(v) - 1) * s)] if v else float("nan")
mean = lambda v: sum(v) / len(v)
bounds = [1458, 100000, 800000]
print("messages in both", len(pairs), "only there", lost[0], "only here", lost[1])
for g, name in enumerate(("A", "B", "C", "D", "all")):
    sel = [p for p in pairs if g == 4 or sum(b <= p[0][2] for b in bounds) == g]
    if not sel: continue
    s = [[p[1 + w][1] / alone(p[0][2], p[0][0], p[0][1]) for p in sel] for w in (0, 1)]
    off = sorted(p[2][1] / p[1][1] for p in sel)
    print("%-4s %7d  ns-2 median %.3f p99 %.3f mean %.3f | margay median %.3f p99 %.3f mean %.3f | mean fct %.4f mean slowdown %.4f | per message 5%% %.3f 50%% %.3f 95%% %.3f" % (name, len(sel), q(s[0], .5), q(s[0], .99), mean(s[0]), q(s[1], .5), q(s[1], .99), mean(s[1]), sum(p[2][1] for p in sel) / sum(p[1][1] for p in sel), mean(s[1]) / mean(s[0]), q(off, .05), q(off, .5), q(off, .95)))
