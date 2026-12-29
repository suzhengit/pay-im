#!/usr/bin/env bash
# pay-service 转账与红包压测(真实 PostgreSQL + Redis)。
#   CONCS="8 32 64 128" ./pay-bench.sh
# 串行执行;开始前重建全套(down -v)以得到干净的库,每个并发点先预热再计时。
set -euo pipefail
. "$(dirname "$0")/lib.sh"
CONCS="${CONCS:-8 32 64 128}"; DURATION="${DURATION:-30}"; WARMUP="${WARMUP:-10}"; USERS="${USERS:-2000}"
MODES="${MODES-spread hot-sender hot-receiver}"
RP_CONC="${RP_CONC:-128}"
TAG="${TAG:-$(date +%Y%m%d-%H%M%S)}"
OUT="$RESULTS/pay/$TAG"; mkdir -p "$OUT"
export BENCH_IM_STORE=postgres
[ "${FRESH:-1}" = 1 ] && "${DC[@]}" down -v --remove-orphans >/dev/null 2>&1 || true
"${DC[@]}" up -d --wait --wait-timeout 300
sleep 5
PB=(payim-bench)
common=(--pay http://pay-service:8081 --im-http http://im-server:8080 --secret "$JWT_DEV_HS256_SECRET")
n=0
run_point() { # <名字> <子命令> <参数...>
  local name="$1"; shift; n=$((n+1))
  local sd="$OUT/samples-$name"; rm -rf "$sd"
  sample_start "$sd" pay-service postgres redis im-server
  local res
  res=$(bclient "$CLIENT_IMAGE" "${PB[@]}" "$@" "${common[@]}" 2>"$OUT/client-$name.err" | tail -n 3 | tr '\n' ' ')
  sample_stop
  local rs; rs=$(python3 "$(dirname "$0")/sample-summary.py" "$sd" 3 1)
  # redpacket 可能输出多行 JSON,用数组包起来
  echo "{\"name\":\"$name\",\"pool\":${BENCH_PAY_POOL:-10},\"results\":[$(echo "$res" | sed 's/} {/},{/g')],\"server\":$rs}" | tee -a "$OUT/results.jsonl"
  sleep 3
}
for m in $MODES; do
  for c in $CONCS; do
    run_point "transfer-$m-c$c" transfer --mode "$m" --users "$USERS" --concurrency "$c" --duration "$DURATION" --warmup "$WARMUP" --uid-base $((7000000 + n * 100000))
  done
done
if [ "${RP:-1}" = 1 ]; then
  run_point "redpacket-burst" redpacket --scenario exhausted --members 500 --count 100 --rounds 20 --concurrency "$RP_CONC" --uid-base 9000000
  run_point "redpacket-multi" redpacket --scenario multi --members 500 --count 100 --packets 400 --concurrency "$RP_CONC" --duration 20 --uid-base 9500000
fi
echo "结果目录: $OUT"
