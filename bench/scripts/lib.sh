#!/usr/bin/env bash
# 压测公共函数。被其他脚本 source。不硬编码 Colima 路径:docker 环境用调用方的 DOCKER_HOST 等。
BENCH_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROOT="$(cd "$BENCH_DIR/.." && pwd)"
PROJECT="${BENCH_PROJECT:-payim-perf}"
RESULTS="${BENCH_RESULTS:-$BENCH_DIR/results}"
mkdir -p "$RESULTS"
if [ -n "${DOCKER_COMPOSE:-}" ]; then DC=($DOCKER_COMPOSE)
elif command -v docker-compose >/dev/null; then DC=(docker-compose)
else DC=(docker compose); fi
set -a; . "$ROOT/deploy/.env.example"; set +a
# 宿主机映射端口避开常用端口(压测流量都在 docker 网络内,不经宿主机)
export POSTGRES_PORT="${BENCH_POSTGRES_PORT:-35432}" REDIS_PORT="${BENCH_REDIS_PORT:-36379}"
export NATS_PORT="${BENCH_NATS_PORT:-34222}" NATS_MONITOR_PORT="${BENCH_NATS_MONITOR_PORT:-38222}"
export IM_PORT="${BENCH_IM_PORT:-38080}" PAY_PORT="${BENCH_PAY_PORT:-38081}"
DC+=(-f "$ROOT/deploy/docker-compose.yml" -f "$BENCH_DIR/docker-compose.perf.yml" ${BENCH_EXTRA_COMPOSE:+-f "$BENCH_EXTRA_COMPOSE"} --env-file "$ROOT/deploy/.env.example" -p "$PROJECT")
NET="${PROJECT}_default"
CLIENT_IMAGE="${BENCH_CLIENT_IMAGE:-payim-bench-client}"

cname() { docker ps --filter "label=com.docker.compose.project=$PROJECT" --filter "label=com.docker.compose.service=$1" --format '{{.Names}}' | head -1; }

# 在客户端容器里跑命令:bclient <extra docker args> -- <cmd...>
bclient() { bclient_d --rm "$@"; }
bclient_d() {
  docker run --network "$NET" --ulimit nofile=1048576:1048576 \
    --sysctl net.ipv4.ip_local_port_range="1024 65535" "$@"
}

# 采样一个服务容器内主进程(PID 1):输出 "rss_kb fds threads utime_ticks stime_ticks"
proc_sample() {
  docker exec "$1" sh -c 'r=$(awk "/VmRSS/{print \$2}" /proc/1/status); t=$(awk "/Threads/{print \$2}" /proc/1/status); f=$(ls /proc/1/fd | wc -l); set -- $(sed "s/.*) //" /proc/1/stat); echo "$r $f $t ${12} ${13}"'
}

# 重建并等待某服务健康(用 compose 自带 healthcheck)
recreate() { "${DC[@]}" up -d --force-recreate --no-deps --wait --wait-timeout 180 "$@"; }

# cgroup 采样:输出 "usage_usec memory_current_bytes"(整个容器含子进程;cgroup v2)
cg_sample() {
  docker exec "$1" sh -c 'u=$(grep usage_usec /sys/fs/cgroup/cpu.stat | cut -d" " -f2); m=$(cat /sys/fs/cgroup/memory.current); echo "$u $m"'
}
pg_conns() { # 输出 "total active"
  docker exec "$(cname postgres)" psql -U payim -d payim -tAF' ' -c "select count(*), count(*) filter (where state='active') from pg_stat_activity where datname='payim'" 2>/dev/null || echo "0 0"
}

# 后台采样各服务(1s 一次)。用法: sample_start <输出目录> [服务...];sample_stop
SAMPLER_PIDS=()
sample_start() {
  local dir="$1"; shift; mkdir -p "$dir"
  local svcs=("${@:-im-server pay-service postgres redis nats}")
  [ $# -eq 0 ] && svcs=(im-server pay-service postgres redis nats)
  for s in "${svcs[@]}"; do
    local c; c=$(cname "$s"); [ -z "$c" ] && continue
    ( while :; do echo "$(date +%s.%N) $(cg_sample "$c" 2>/dev/null)" >> "$dir/cg-$s.txt"; sleep 1; done ) &
    SAMPLER_PIDS+=($!)
  done
  ( while :; do echo "$(date +%s.%N) $(pg_conns)" >> "$dir/pgconn.txt"; sleep 1; done ) &
  SAMPLER_PIDS+=($!)
}
sample_stop() { for p in "${SAMPLER_PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; SAMPLER_PIDS=(); wait 2>/dev/null || true; }
