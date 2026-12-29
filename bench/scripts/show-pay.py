#!/usr/bin/env python3
"""打印 pay 压测结果。用法: show-pay.py <results.jsonl>..."""
import json, sys
for f in sys.argv[1:]:
    print(f)
    for l in open(f):
        d = json.loads(l); s = d['server']; pay = s.get('pay-service', {}); pg = s.get('postgres', {}); pc = s.get('pg_connections', {})
        for r in d['results']:
            la = r['latency']
            print(f"{d['name']:28} pool={d['pool']} 请求={r['requests']} 200={r['ok_200']} tps_ok={r['tps_ok']} 错误率={r['error_rate']} codes={r['status_codes']} "
                  f"p50/p95/p99={la['p50_ms']}/{la['p95_ms']}/{la['p99_ms']} pay_cpu={pay.get('cpu_avg_pct_1core')} pg_cpu={pg.get('cpu_avg_pct_1core')} "
                  f"pgconn avg/max={pc.get('total_avg')}/{pc.get('total_max')} active_avg={pc.get('active_avg')} params={json.dumps(r['params'], ensure_ascii=False)[:90]}")
