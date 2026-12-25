#!/usr/bin/env bash
# 启动 im-server(memory)+ pay-service(H2),跑 cross-verify,退出时关闭两个服务。
set -euo pipefail
cd "$(dirname "$0")"
ROOT="$(cd ../.. && pwd)"
SCRATCH="${KIROCREW_SCRATCH:-${TMPDIR:-/tmp}}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$SCRATCH/xverify-target}"
PAY_JAR="${PAY_JAR:-$ROOT/pay-service/target/pay-service-0.1.0-SNAPSHOT.jar}"
IM_PORT="${IM_PORT:-18480}"
PAY_PORT="${PAY_PORT:-18481}"
IM_SECRET="xverify-im-secret-0123456789abcdef"
PAY_SECRET="xverify-pay-secret-0123456789abcdef"
IM_KEY="xverify-im-internal-key-01"
PAY_KEY="xverify-pay-internal-key-01"
LOG="$SCRATCH/xverify-logs"; mkdir -p "$LOG"

(cd "$ROOT/im-server" && cargo build --quiet)
(cargo build --quiet)

PIDS=()
cleanup() { for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT

IM_STORE=memory IM_HTTP_ADDR="127.0.0.1:$IM_PORT" IM_JWT_DEV_HS256_SECRET="$IM_SECRET" \
  IM_INTERNAL_KEY="$IM_KEY" IM_PAY_BASE_URL="http://127.0.0.1:$PAY_PORT" IM_PAY_INTERNAL_KEY="$PAY_KEY" \
  "$CARGO_TARGET_DIR/debug/im-server" >"$LOG/im.log" 2>&1 &
PIDS+=($!)

SERVER_PORT="$PAY_PORT" PAY_JWT_DEV_HS256_SECRET="$PAY_SECRET" PAY_INTERNAL_KEY="$PAY_KEY" \
  PAYIM_REDPACKET_ENABLED=true PAYIM_REDPACKET_STOCK=memory \
  PAYIM_IM_BASE_URL="http://127.0.0.1:$IM_PORT" PAYIM_IM_INTERNAL_KEY="$IM_KEY" \
  java -jar "$PAY_JAR" >"$LOG/pay.log" 2>&1 &
PIDS+=($!)

for i in $(seq 1 60); do
  curl -fsS "http://127.0.0.1:$PAY_PORT/actuator/health" >/dev/null 2>&1 && break
  sleep 1
done
curl -fsS "http://127.0.0.1:$PAY_PORT/actuator/health" >/dev/null || { echo "pay-service did not start; see $LOG/pay.log"; exit 1; }

"$CARGO_TARGET_DIR/debug/cross-verify" \
  --im-ws "ws://127.0.0.1:$IM_PORT/ws" --pay "http://127.0.0.1:$PAY_PORT" \
  --im-secret "$IM_SECRET" --pay-secret "$PAY_SECRET" --pay-key "$PAY_KEY"
