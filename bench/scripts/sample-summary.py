#!/usr/bin/env python3
"""汇总采样目录:每个服务的平均/峰值 CPU(% of 1 核)、峰值内存;PG 连接数。用法: sample-summary.py <dir> [skip_head_s] [skip_tail_s]"""
import glob, json, os, sys
d = sys.argv[1]
skip_head = float(sys.argv[2]) if len(sys.argv) > 2 else 0
skip_tail = float(sys.argv[3]) if len(sys.argv) > 3 else 0
out = {}
for f in sorted(glob.glob(d + "/cg-*.txt")):
    name = os.path.basename(f)[3:-4]
    rows = [list(map(float, l.split())) for l in open(f) if len(l.split()) == 3]
    if len(rows) < 3: continue
    t0, t1 = rows[0][0] + skip_head, rows[-1][0] - skip_tail
    rows = [r for r in rows if t0 <= r[0] <= t1] or rows
    cpus = []
    for a, b in zip(rows, rows[1:]):
        dt = b[0] - a[0]
        if dt > 0: cpus.append((b[1] - a[1]) / 1e6 / dt * 100)
    out[name] = {"cpu_avg_pct_1core": round(sum(cpus) / len(cpus), 1), "cpu_peak_pct_1core": round(max(cpus), 1),
                 "mem_peak_mb": round(max(r[2] for r in rows) / 1048576, 1)}
f = d + "/pgconn.txt"
if os.path.exists(f):
    rows = [list(map(float, l.split())) for l in open(f) if len(l.split()) == 3]
    t0, t1 = (rows[0][0] + skip_head, rows[-1][0] - skip_tail) if rows else (0, 0)
    rows = [r for r in rows if t0 <= r[0] <= t1] or rows
    if rows:
        out["pg_connections"] = {"total_avg": round(sum(r[1] for r in rows) / len(rows), 1), "total_max": int(max(r[1] for r in rows)),
                                 "active_avg": round(sum(r[2] for r in rows) / len(rows), 1), "active_max": int(max(r[2] for r in rows))}
print(json.dumps(out, ensure_ascii=False))
