#!/usr/bin/env python3
"""汇总一级连接压测:解析 loadtest-conn 输出与服务端采样。用法: conn-summary.py <dir> <level> <hold_s>"""
import glob, json, re, sys

d, level, hold = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
req = ok = cf = af = dr = 0
p = {"p50": [], "p90": [], "p99": [], "max": []}
for f in sorted(glob.glob(d + "/client-*.log")):
    t = open(f, errors="replace").read()
    m = re.search(r"requested=(\d+) connected=(\d+) auth_ok=(\d+) connect_failed=(\d+) auth_failed=(\d+) dropped_while_held=(\d+)", t)
    if m:
        a = list(map(int, m.groups()))
        req += a[0]; ok += a[2]; cf += a[3]; af += a[4]; dr += a[5]
    m = re.search(r"p50=([\d.]+) p90=([\d.]+) p99=([\d.]+) max=([\d.]+)", t)
    if m:
        for k, v in zip(p, m.groups()):
            p[k].append(float(v))
base = list(map(int, open(d + "/baseline.txt").read().split()))
rows = []
for line in open(d + "/server.txt"):
    x = line.split()
    if len(x) == 6 and int(x[1]) > 0:
        rows.append([float(x[0])] + list(map(int, x[1:])))
# 峰值: 在线连接最多时(fd 最大)附近;保持期取 fd 达到 95% 峰值之后的样本
peak_fd = max(r[2] for r in rows) if rows else 0
hold_rows = [r for r in rows if r[2] >= 0.95 * peak_fd]
rss_peak = max(r[1] for r in rows) if rows else 0
rss_hold = sorted(r[1] for r in hold_rows)[len(hold_rows) // 2] if hold_rows else 0
cpu = None
if len(hold_rows) >= 2:
    a, b = hold_rows[0], hold_rows[-1]
    dt = b[0] - a[0]
    if dt > 0:
        cpu = ((b[4] + b[5]) - (a[4] + a[5])) / 100.0 / dt * 100  # CLK_TCK=100,单位:% of 1 核
ramp_cpu = None
if rows and hold_rows:
    a, b = rows[0], hold_rows[0]
    dt = b[0] - a[0]
    if dt > 0:
        ramp_cpu = ((b[4] + b[5]) - (a[4] + a[5])) / 100.0 / dt * 100
online = max(0, peak_fd - base[1])  # 近似:fd 增量(含 PG/NATS 少量连接,误差 < 20)
per_conn = (rss_hold - base[0]) * 1024 / ok if ok else None
cm = []
for line in open(d + "/clientmem.txt"):
    m = re.match(r"(\S+) ([\d.]+)(MiB|GiB|KiB)", line)
    if m:
        v = float(m.group(2)) * {"KiB": 1 / 1024, "MiB": 1, "GiB": 1024}[m.group(3)]
        cm.append(v)
out = {
    "level": level, "requested": req, "auth_ok": ok, "connect_failed": cf, "auth_failed": af, "dropped_while_held": dr,
    "success_rate": round(ok / req, 4) if req else 0,
    "latency_ms_worst_client": {k: (max(v) if v else None) for k, v in p.items()},
    "server_rss_baseline_mb": round(base[0] / 1024, 1), "server_rss_hold_mb": round(rss_hold / 1024, 1),
    "server_rss_peak_mb": round(rss_peak / 1024, 1),
    "rss_per_conn_bytes": round(per_conn) if per_conn else None,
    "server_fd_peak": peak_fd, "server_fd_baseline": base[1], "server_threads": base[2],
    "server_cpu_pct_hold_of_1core": round(cpu, 1) if cpu is not None else None,
    "server_cpu_pct_ramp_of_1core": round(ramp_cpu, 1) if ramp_cpu is not None else None,
    "client_rss_mb_max": round(max(cm), 0) if cm else None,
}
print(json.dumps(out, ensure_ascii=False))
