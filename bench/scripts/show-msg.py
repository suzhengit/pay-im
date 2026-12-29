#!/usr/bin/env python3
"""打印消息压测结果表。用法: show-msg.py <results.jsonl>..."""
import json, sys
for f in sys.argv[1:]:
    print(f)
    for l in open(f):
        d = json.loads(l); r = d['result']; s = d['server']; im = s.get('im-server', {}); pg = s.get('postgres', {})
        print(f"{d['store']:9} 目标{r['target_rate']:>7.0f} 实发{r['send_rate_msg_s']:>8.1f} 送达{r['deliver_rate_msg_s']:>8.1f} ackerr={r['ack_err']} drop={r['dropped_conn']} "
              f"ack p50/p99={r['ack_latency']['p50_ms']}/{r['ack_latency']['p99_ms']} e2e p50/p95/p99={r['e2e_latency']['p50_ms']}/{r['e2e_latency']['p95_ms']}/{r['e2e_latency']['p99_ms']} "
              f"im_cpu={im.get('cpu_avg_pct_1core')} pg_cpu={pg.get('cpu_avg_pct_1core')} pgconn={s.get('pg_connections',{}).get('active_avg')}/{s.get('pg_connections',{}).get('total_max')}")
