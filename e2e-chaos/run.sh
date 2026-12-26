#!/usr/bin/env bash
# 故障与恢复(混沌)验证。起全套 -> 依次注入故障 -> 校验 -> 默认收尾 down -v(只清理本项目)。
#   e2e-chaos/run.sh              全部 7 个场景
#   e2e-chaos/run.sh 2 4          只跑指定场景(编号 1..7)
#   KEEP=1  e2e-chaos/run.sh      结束后保留环境
#   SKIP_UP=1 e2e-chaos/run.sh    环境已就绪(项目名/端口相同)
#   BUILD=1 e2e-chaos/run.sh      强制 --build 重建两个服务镜像(修改代码后用)
# 环境变量:CHAOS_PROJECT(默认 payim-chaos)、CHAOS_*_PORT(宿主机端口,默认 3xxxx,避开 e2e 的 2xxxx)。
# Docker:需要 DOCKER_HOST 等已指向 Colima(见 README)。
set -euo pipefail
cd "$(dirname "$0")"
HERE="$(pwd)"
ROOT="$(cd .. && pwd)"
SCRATCH="${KIROCREW_SCRATCH:-${TMPDIR:-/tmp}}"
PROJECT="${CHAOS_PROJECT:-payim-chaos}"
set -a; . "$ROOT/deploy/.env.example"; set +a
export POSTGRES_PORT="${CHAOS_POSTGRES_PORT:-35432}" REDIS_PORT="${CHAOS_REDIS_PORT:-36379}"
export NATS_PORT="${CHAOS_NATS_PORT:-34222}" NATS_MONITOR_PORT="${CHAOS_NATS_MONITOR_PORT:-38222}"
export IM_PORT="${CHAOS_IM_PORT:-38080}" PAY_PORT="${CHAOS_PAY_PORT:-38081}"
if [ -n "${DOCKER_COMPOSE:-}" ]; then DC=($DOCKER_COMPOSE)
elif command -v docker-compose >/dev/null; then DC=(docker-compose)
else DC=(docker compose); fi
DC+=(-f "$ROOT/deploy/docker-compose.yml" -f "$HERE/docker-compose.chaos.yml" --env-file "$ROOT/deploy/.env.example" -p "$PROJECT")

# 场景 6 用的密钥对(只生成一次;私钥仅留在本目录 .keys/,已被 .gitignore 忽略)
mkdir -p "$HERE/.keys"
if [ ! -f "$HERE/.keys/es256.pub.pem" ]; then
  openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$HERE/.keys/es256.key.pem" 2>/dev/null
  openssl pkey -in "$HERE/.keys/es256.key.pem" -pubout -out "$HERE/.keys/es256.pub.pem"
  openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$HERE/.keys/rs256.key.pem" 2>/dev/null
  openssl pkey -in "$HERE/.keys/rs256.key.pem" -pubout -out "$HERE/.keys/rs256.pub.pem"
  # 第二对 ES256 密钥:用来验证"别人的私钥签的令牌"被拒
  openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$HERE/.keys/other-es256.key.pem" 2>/dev/null
fi

cleanup() {
  if [ "${KEEP:-0}" != "1" ] && [ "${SKIP_UP:-0}" != "1" ]; then
    "${DC[@]}" logs --no-color --tail=300 im-server pay-service >"$SCRATCH/chaos-service.log" 2>&1 || true
    "${DC[@]}" down -v --remove-orphans >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

if [ "${SKIP_UP:-0}" != "1" ]; then
  BUILD_FLAG=()
  [ "${BUILD:-0}" = "1" ] && BUILD_FLAG=(--build)
  "${DC[@]}" up ${BUILD_FLAG[@]+"${BUILD_FLAG[@]}"} -d --wait --wait-timeout 300
fi

export CHAOS_DC="${DC[*]}" CHAOS_PROJECT="$PROJECT" CHAOS_DIR="$HERE" CHAOS_ROOT="$ROOT"
export CHAOS_IM_HTTP="http://127.0.0.1:$IM_PORT" CHAOS_IM_WS="ws://127.0.0.1:$IM_PORT/ws" CHAOS_PAY="http://127.0.0.1:$PAY_PORT"
export CHAOS_JWT_SECRET="$JWT_DEV_HS256_SECRET" CHAOS_PAY_INTERNAL_KEY="$PAY_INTERNAL_KEY" CHAOS_IM_INTERNAL_KEY="$IM_INTERNAL_KEY"
export CHAOS_PG_USER="$POSTGRES_USER" CHAOS_PG_DB="$POSTGRES_DB"
export CHAOS_RESULT_FILE="${CHAOS_RESULT_FILE:-$HERE/results.json}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$SCRATCH/chaos-target}"
cargo run --quiet --release -- "$@"
