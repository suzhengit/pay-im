#!/usr/bin/env bash
# 消息吞吐与延迟:单聊 N 对、群聊(M 人群)。STORE=memory|postgres 分别跑。
#   STORE=postgres PAIRS=5000 RATES="2000 5000 10000" ./msg-bench.sh
# 串行执行,每个速率点之间不重启服务;每个点输出一行 JSON(客户端)+ 一行服务端资源汇总。
set -euo pipefail
. "$(dirname "$0")/lib.sh"
STORE="${STORE:-postgres}"; PAIRS="${PAIRS:-5000}"; RATES="${RATES:-2000 5000 10000 20000}"
DURATION="${DURATION:-30}"; WARMUP="${WARMUP:-5}"; PAD="${PAYLOAD_BYTES:-32}"
GROUPS_N="${GROUPS_N:-5}"; MEMBERS="${MEMBERS:-200}"; GRATES="${GRATES:-50 100}"
MODE="${MODE:-single}" # single | group
TAG="${TAG:-$(date +%Y%m%d-%H%M%S)}"
OUT="$RESULTS/msg/$TAG-$STORE-$MODE"; mkdir -p "$OUT"
export BENCH_IM_STORE="$STORE"
[ "${FRESH:-0}" = 1 ] && "${DC[@]}" down -v --remove-orphans >/dev/null 2>&1 || true
"${DC[@]}" up -d --wait --wait-timeout 300 postgres redis nats
recreate im-server >/dev/null
[ "$STORE" = postgres ] && "${DC[@]}" up -d --wait --wait-timeout 300 pay-service
sleep 3
n=0
run_point() { # <子命令> <速率> <额外参数...>
  local cmd="$1" rate="$2"; shift 2; n=$((n+1))
  local sd="$OUT/samples-$cmd-$rate"; rm -rf "$sd"
  sample_start "$sd" im-server postgres nats
  docker exec "$(cname im-server)" true
  local res
  res=$(bclient "$CLIENT_IMAGE" payim-bench "$cmd" --im-http http://im-server:8080 --im-ws ws://im-server:8080/ws \
    --secret "$JWT_DEV_HS256_SECRET" --rate "$rate" --duration "$DURATION" --warmup "$WARMUP" \
    --payload-bytes "$PAD" --uid-base $((20000000 + n * 1000000)) "$@" 2>"$OUT/client-$cmd-$rate.err")
  sample_stop
  local rs; rs=$(python3 "$(dirname "$0")/sample-summary.py" "$sd" $((WARMUP + 5)) 4)
  echo "{\"store\":\"$STORE\",\"result\":$res,\"server\":$rs}" | tee -a "$OUT/results.jsonl"
}
if [ "$MODE" = single ]; then
  for r in $RATES; do run_point msg "$r" --pairs "$PAIRS"; sleep 5; done
else
  for r in $GRATES; do run_point group "$r" --groups "$GROUPS_N" --members "$MEMBERS"; sleep 5; done
fi
echo "结果目录: $OUT"
