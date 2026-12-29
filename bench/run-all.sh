#!/usr/bin/env bash
# 一键压测(串行):构建镜像 -> 连接爬升 -> 单聊(内存/PG) -> 群聊 -> 转账/红包。结果落在 bench/results/。
# 环境:docker 可用(例如 Colima:DOCKER_HOST=unix://$HOME/.colima/default/docker.sock)。
#   ./run-all.sh              全部
#   SKIP_BUILD=1 ./run-all.sh 镜像已构建
#   QUICK=1 ./run-all.sh      缩短时长/档位,约 15 分钟,仅冒烟
# 总耗时(完整):约 60~90 分钟。各子脚本的参数见 README.md。
set -euo pipefail
cd "$(dirname "$0")/scripts"
TAG="${TAG:-$(date +%Y%m%d-%H%M%S)}"; export TAG
if [ "${QUICK:-0}" = 1 ]; then
  CONN_LEVELS="1000 5000"; HOLD=10; PAIRS=500; RATES="500 1000"; DURATION=10; GRATES="20"; CONCS="8 32"; MODES="spread"
else
  CONN_LEVELS="1000 5000 10000 20000 50000 100000"; HOLD=30; PAIRS=5000; RATES="2000 4000 8000 12000"; DURATION=20; GRATES="20 50 100 200"; CONCS="8 32 64 128"; MODES="spread hot-sender hot-receiver"
fi
[ "${SKIP_BUILD:-0}" = 1 ] || ./build-images.sh
LEVELS="$CONN_LEVELS" HOLD="$HOLD" ./conn-ramp.sh
STORE=memory PAIRS="$PAIRS" RATES="$RATES" DURATION="$DURATION" ./msg-bench.sh
STORE=postgres FRESH=1 PAIRS="$PAIRS" RATES="$RATES" DURATION="$DURATION" ./msg-bench.sh
MODE=group STORE=postgres GROUPS_N=10 MEMBERS=200 GRATES="$GRATES" DURATION="$DURATION" ./msg-bench.sh
MODES="$MODES" CONCS="$CONCS" DURATION="$DURATION" WARMUP=8 ./pay-bench.sh
. ./lib.sh
"${DC[@]}" down -v --remove-orphans
echo "全部完成,结果见 $RESULTS"
