"""where.py NAME BINARY HOPS LEAST SAMPLES...: where the time of a program goes, in ns per packet-hop.
SAMPLES: output of `perf script --show-mmap-events -F comm,ip,sym` of runs that sampled the clock of the CPU, each
after a line `took SECONDS` of the program itself. by file of margay, and by chain of inlined functions"""
import collections, os, re, subprocess, sys

name, binary, hops, least = sys.argv[1], sys.argv[2], float(sys.argv[3]), float(sys.argv[4])
files = sys.argv[5:]


def segments(path):
    out = subprocess.run(["readelf", "-lW", path], capture_output=True, text=True).stdout
    for line in out.splitlines():
        words = line.split()
        if words[:1] == ["LOAD"] and "E" in "".join(words[6:-1]):
            yield int(words[1], 16), int(words[2], 16), int(words[4], 16)


def addresses():
    """samples by address in the file, and by name outside of it"""
    at, other = collections.Counter(), collections.Counter()
    for path in files:
        maps = []
        for line in open(path):
            if "PERF_RECORD_MMAP" in line:
                m = re.search(r"\[(0x[0-9a-f]+)\((0x[0-9a-f]+)\) @ (0x[0-9a-f]+|0)\b.*\]: \S+ (\S+)", line)
                if m and os.path.basename(m[4]) == os.path.basename(binary):
                    maps.append((int(m[1], 16), int(m[2], 16), int(m[3], 16)))
                continue
            m = re.match(r"\s*([0-9a-f]{6,16})\s*(.*)", line)
            if not m:
                continue
            ip = int(m[1], 16)
            for start, size, offset in maps:
                if start <= ip < start + size:
                    place = ip - start + offset
                    for o, v, s in SEGMENTS:
                        if o <= place < o + s:
                            at[place - o + v] += 1
                            break
                    break
            else:
                other[re.sub(r"\+0x.*", "", m[2])[:40]] += 1
    return at, other


def tidy(f):
    f = re.sub(r"::h[0-9a-f]{16}$", "", f).replace("->", "→")
    d, s = 0, ""
    for ch in f:
        if ch == "<": d += 1
        elif ch == ">": d -= 1
        elif d == 0: s += ch
    if s.startswith("::") or not s.strip(":"):
        m = re.match(r"<([^<>]*(?:<.*?>)?[^<>]*?)(?: as ([^<>]*).*)?>::(.*)", f)
        s = f[:90] if not m else (m[1].split("<")[0].split("::")[-1] + "::" + re.sub(r"<.*", "", m[3]))
    return s[-60:]


SEGMENTS = list(segments(binary))
at, other = addresses()
took = float(os.environ["TOOK"])  # ns per packet-hop, of these runs
total = sum(at.values()) + sum(other.values())
unit = took / total
keys = sorted(at)
out = subprocess.run(
    ["llvm-symbolizer", "--obj=" + binary, "--inlines", "--functions=linkage", "--demangle"],
    input="\n".join(map(hex, keys)) + "\n", capture_output=True, text=True).stdout
tree = lambda: {"n": 0.0, "own": 0.0, "kids": collections.defaultdict(tree)}
root, places = tree(), collections.Counter()
for key, block in zip(keys, out.strip().split("\n\n")):
    lines = block.split("\n")
    chain = [(tidy(lines[i]), lines[i + 1]) for i in range(0, len(lines) - 1, 2)]
    own = next((re.search(r"/(src|benches)/(.*?):\d", p) for _, p in chain
                if re.search(r"/(src/(kernel|model|bits|rapid|lib)|benches/)", p) and "/rustc/" not in p and "registry" not in p), None)
    places[own[1] + "/" + own[2] if own else "(mimalloc, std)"] += at[key] * unit
    t = root
    t["n"] += at[key] * unit
    for f, _ in reversed(chain):
        t = t["kids"][f]
        t["n"] += at[key] * unit
    t["own"] += at[key] * unit
print(f"{name} {took:.2f} ns, {total} samples")
for f, n in other.most_common(6):
    print(f"{name} other {n * unit:7.3f} {f}")
for f, n in places.most_common(45):
    print(f"{name} file {n:7.3f} {f}")


def show(t, f, d):
    print(f"{name} tree {t['n']:7.3f} {t['own']:7.3f} {'  ' * d}{f}")
    for g, u in sorted(t["kids"].items(), key=lambda x: -x[1]["n"]):
        if u["n"] >= least: show(u, g, d + 1)


show(root, "total", 0)
