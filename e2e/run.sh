#!/usr/bin/env bash
# 一键端到端:docker-compose 起全套(postgres/redis/nats/im-server/pay-service)-> 跑 e2e -> 默认收尾 down -v。
#   e2e/run.sh            起全套并运行,结束后清理本项目的容器和卷
#   KEEP=1 e2e/run.sh     结束后保留环境
#   SKIP_UP=1 e2e/run.sh  环境已就绪,只跑测试
# 环境变量:E2E_PROJECT(compose 项目名,默认 payim-e2e)、E2E_*_PORT(宿主机端口)、
#   DOCKER_COMPOSE(compose 命令,默认 docker-compose,没有则回退 docker compose)。
set -euo pipefail
cd "$(dirname "$0")"
ROOT="$(cd .. && pwd)"
SCRATCH="${KIROCREW_SCRATCH:-${TMPDIR:-/tmp}}"
PROJECT="${E2E_PROJECT:-payim-e2e}"
# 先读开发密钥(.env.example),再设置端口,避免被其中的默认端口覆盖
set -a; . "$ROOT/deploy/.env.example"; set +a
export POSTGRES_PORT="${E2E_POSTGRES_PORT:-25432}" REDIS_PORT="${E2E_REDIS_PORT:-26379}"
export NATS_PORT="${E2E_NATS_PORT:-24222}" NATS_MONITOR_PORT="${E2E_NATS_MONITOR_PORT:-28222}"
export IM_PORT="${E2E_IM_PORT:-28080}" PAY_PORT="${E2E_PAY_PORT:-28081}"
if [ -n "${DOCKER_COMPOSE:-}" ]; then DC=($DOCKER_COMPOSE)
elif command -v docker-compose >/dev/null; then DC=(docker-compose)
else DC=(docker compose); fi
# 开发密钥来自 deploy/.env.example(compose 用 --env-file 读取,不需要真实 .env)
DC+=(-f "$ROOT/deploy/docker-compose.yml" --env-file "$ROOT/deploy/.env.example" -p "$PROJECT")

cleanup() {
  if [ "${KEEP:-0}" != "1" ] && [ "${SKIP_UP:-0}" != "1" ]; then
    "${DC[@]}" logs --no-color --tail=200 im-server pay-service >"$SCRATCH/e2e-service.log" 2>&1 || true
    "${DC[@]}" down -v --remove-orphans >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

if [ "${SKIP_UP:-0}" != "1" ]; then
  "${DC[@]}" up --build -d --wait --wait-timeout 300
fi

export E2E_IM_HTTP="http://127.0.0.1:$IM_PORT" E2E_IM_WS="ws://127.0.0.1:$IM_PORT/ws" E2E_PAY="http://127.0.0.1:$PAY_PORT"
# 密钥取自 .env.example 的开发值,可用 E2E_JWT_SECRET / E2E_PAY_INTERNAL_KEY 覆盖
export E2E_JWT_SECRET="${E2E_JWT_SECRET:-$JWT_DEV_HS256_SECRET}" E2E_PAY_INTERNAL_KEY="${E2E_PAY_INTERNAL_KEY:-$PAY_INTERNAL_KEY}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$SCRATCH/e2e-target}"
cargo run --quiet --release
