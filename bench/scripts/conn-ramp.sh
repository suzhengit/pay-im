#!/usr/bin/env bash
# 连接数爬升:逐级 1k/5k/1万/2万/5万/10万,每级重建 im-server(内存存储),多个客户端容器分担源端口。
#   LEVELS="1000 5000" HOLD=30 ./conn-ramp.sh
# 每级输出 results/conn/<tag>/<level>/summary.json,汇总在 results/conn/<tag>/all.jsonl。
set -euo pipefail
. "$(dirname "$0")/lib.sh"
LEVELS="${LEVELS:-1000 5000 10000 20000 50000 100000}"
HOLD="${HOLD:-30}"            # 全部连接建立后保持秒数
CAP="${PER_CLIENT_MAX:-50000}" # 单个客户端容器最多连接数(受临时端口 1024-65535 限制)
RAMP="${RAMP_PER_SEC:-3000}"  # 每个客户端容器的爬升速率
TAG="${TAG:-$(date +%Y%m%d-%H%M%S)}"
OUT="$RESULTS/conn/$TAG"; mkdir -p "$OUT"
export BENCH_IM_STORE=memory

"${DC[@]}" up -d --wait --wait-timeout 180 postgres nats
for L in $LEVELS; do
  D="$OUT/$L"; mkdir -p "$D"
  recreate im-server >/dev/null
  IM=$(cname im-server)
  sleep 3
  proc_sample "$IM" > "$D/baseline.txt"
  K=$(( (L + CAP - 1) / CAP )); PER=$(( L / K ))
  echo "== level=$L clients=$K per=$PER =="
  names=()
  for i in $(seq 0 $((K-1))); do
    n="bench-conn-$TAG-$L-$i"; names+=("$n")
    bclient_d -d --name "$n" "$CLIENT_IMAGE" loadtest-conn --url "ws://im-server:8080/ws" \
      --connections "$PER" --ramp-per-sec "$RAMP" --hold-secs "$HOLD" --ping-secs 25 \
      --uid-base $((1000000 + i * 1000000)) --secret "$JWT_DEV_HS256_SECRET" >/dev/null
  done
  : > "$D/server.txt"; : > "$D/clientmem.txt"
  t0=$(date +%s)
  while :; do
    running=0; for n in "${names[@]}"; do
      if [ "$(docker inspect -f '{{.State.Running}}' "$n" 2>/dev/null)" = "true" ]; then running=1; fi; done
    [ $running = 0 ] && break
    echo "$(date +%s.%N) $(proc_sample "$IM" 2>/dev/null || echo 0 0 0 0 0)" >> "$D/server.txt"
    if [ $(( $(date +%s) - t0 )) -ge 8 ] && [ $(( ($(date +%s) - t0) % 10 )) -lt 3 ]; then
      docker stats --no-stream --format '{{.Name}} {{.MemUsage}} {{.CPUPerc}}' "${names[@]}" >> "$D/clientmem.txt" 2>/dev/null || true
    fi
    sleep 1
  done
  i=0; for n in "${names[@]}"; do docker logs "$n" > "$D/client-$i.log" 2>&1; docker rm -f "$n" >/dev/null; i=$((i+1)); done
  python3 "$(dirname "$0")/conn-summary.py" "$D" "$L" "$HOLD" | tee -a "$OUT/all.jsonl"
done
echo "结果目录: $OUT"
