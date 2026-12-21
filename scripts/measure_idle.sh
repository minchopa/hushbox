#!/usr/bin/env bash
# Measures process-tree PSS for hushbox-daemon / hushbox-viewer.
# Usage: scripts/measure_idle.sh <pid> [label]
set -u
root="${1:?usage: measure_idle.sh <pid> [label]}"
label="${2:-$root}"
python3 - "$root" "$label" <<'PY'
import os, sys
root = int(sys.argv[1]); label = sys.argv[2]

def read_stat(pid):
    try:
        with open(f"/proc/{pid}/stat") as f:
            s = f.read()
        o = s.rfind(")")
        comm = s[s.find("(")+1:o]
        rest = s[o+2:].split()
        return comm, int(rest[1]), int(rest[19])
    except Exception:
        return None

def pss_kb(pid):
    try:
        with open(f"/proc/{pid}/smaps_rollup") as f:
            for line in f:
                if line.startswith("Pss:"):
                    return int(line.split()[1])
    except Exception:
        pass
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1])
    except Exception:
        pass
    return 0

procs = {}
for name in os.listdir("/proc"):
    if name.isdigit():
        pid = int(name)
        st = read_stat(pid)
        if st:
            procs[pid] = st
children = {}
for pid, (comm, ppid, start) in procs.items():
    children.setdefault(ppid, []).append(pid)
tree, stack, seen = [], [root], set()
while stack:
    p = stack.pop()
    if p in seen or p not in procs:
        continue
    seen.add(p); tree.append(p); stack.extend(children.get(p, []))
total = sum(pss_kb(p) for p in tree)
webkit = [procs[p][0] for p in tree if procs[p][0].startswith(("WebKit", "glycin", "bwrap"))]
print(f"[{label}] pid={root} tree_pss_kb={total} tree_pss_mb={total/1024:.2f} procs={len(tree)} webkit_helpers={len(webkit)}")
for p in sorted(tree):
    comm, ppid, start = procs[p]
    print(f"  {p} ppid={ppid} pss_kb={pss_kb(p)} comm={comm}")
if len(tree) > 1 or os.environ.get("MEASURE_VERBOSE"):
    pass
PY
