"""Compare two node-power dumps from power_check.lua; exit 1 on any difference."""
import sys

def load(path):
    rows = {}
    for line in open(path):
        build, node, *vals = line.rstrip("\n").split("\t")
        rows[(build, node)] = [float(v) for v in vals]
    return rows

a, b = load(sys.argv[1]), load(sys.argv[2])
bad = 0
for key in sorted(set(a) | set(b)):
    va, vb = a.get(key), b.get(key)
    if va is None or vb is None:
        bad += 1
        print("missing", key, va, vb)
        continue
    for x, y in zip(va, vb):
        if x != y and abs(x - y) > 1e-9 * max(1.0, abs(x)):
            bad += 1
            print("differs", key, va, vb)
            break
print(f"{len(a)} vs {len(b)} rows, {bad} differences")
sys.exit(1 if bad else 0)
