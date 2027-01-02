"""shares.py BINARY UNITS SHORT LONG: of the instructions per unit, how many each file of margay has. an instruction
belongs to the innermost inlined function that is written there"""
import sys, collections, subprocess, re, os
sys.argv[0] = 'x'
def read(p, name, column):
    c = collections.Counter(); at = 0; skip = False; here = False; names = {}
    for l in open(p):
        if l[0] in '0123456789+-*':
            w = l.split(); a = w[0]
            if a.startswith('0x'): at = int(a, 16)
            elif a[0] == '+': at += int(a[1:], 0)
            elif a[0] == '-': at -= int(a[1:], 0)
            elif a != '*': at = int(a, 0)
            if skip: skip = False
            elif len(w) > 2: c[(here, at)] += int(w[2 + column]) if 2 + column < len(w) else 0
        elif l.startswith('calls='): skip = True
        elif l.startswith(('ob=', 'cob=')):
            m = re.match(r'c?ob=\((\d+)\)(?: (.*))?', l.strip())
            if m[2]: names[m[1]] = m[2]
            if l[0] == 'o': here = names[m[1]].endswith('/' + name)
    return c
binary, units, short, long = sys.argv[1], float(sys.argv[2]), sys.argv[3], sys.argv[4]
column = int(os.environ.get('COLUMN', '0'))
name = os.path.basename(binary)
a, b = read(short, name, column), read(long, name, column)
c = {k: (b[k] - a[k]) / units for k in b if b[k] != a[k]}
inside = sorted(k[1] for k in c if k[0])
out = subprocess.run(['llvm-symbolizer', '--obj=' + binary, '--inlines', '--functions=linkage', '--demangle'],
                     input='\n'.join(hex(k) for k in inside) + '\n', capture_output=True, text=True).stdout
files = collections.Counter(); total = sum(c.values()); files['(other objects)'] = sum(v for k, v in c.items() if not k[0])
for k, block in zip(inside, out.strip().split('\n\n')):
    lines = block.split('\n')
    places = [lines[i] for i in range(1, len(lines), 2)]
    own = next((re.search(r'/(src|benches)/(.*?):\d', p) for p in places if re.search(r'/(src/(kernel|model|bits|rapid|lib)|benches/)', p) and '/rustc/' not in p and 'registry' not in p), None)
    files[own[1] + '/' + own[2] if own else '(mimalloc, std)'] += c[(True, k)]
print('%.1f in all' % total)
groups = collections.Counter()
for f, v in files.items():
    g = 'kernel' if 'src/kernel' in f else 'switch' if 'model/switch' in f or 'directory' in f or 'routing' in f or 'routes' in f else 'port' if 'model/port' in f or 'cbfc' in f or 'scheduler' in f else 'host' if re.search(r'model/(host|open_loop|app|timers|packet)', f) else f
    groups[g] += v
for g, v in groups.most_common(20): print('%6.1f %5.1f%%  %s' % (v, 100 * v / total, g))
print()
for f, v in files.most_common(40): print('%6.1f %5.1f%%  %s' % (v, 100 * v / total, f))
