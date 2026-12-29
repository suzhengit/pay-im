#!/usr/bin/env bash
# 构建压测所需镜像:im-server(compose 构建)、pay-service(容器内 mvn + ~/.m2 缓存 -> 薄镜像)、压测客户端。
#   PAY_IN_DOCKER=1 ./build-images.sh   pay-service 改用 pay-service/Dockerfile 里的 maven 构建(慢,依赖在镜像内下载)
set -euo pipefail
. "$(dirname "$0")/lib.sh"
cd "$ROOT"
"${DC[@]}" build im-server
if [ "${PAY_IN_DOCKER:-0}" = 1 ]; then
  docker build -f pay-service/Dockerfile -t payim-perf-pay-service:local .
else
  docker run --rm -v "$HOME/.m2:/root/.m2" -v "$ROOT/pay-service:/src" -w /src maven:3.9-eclipse-temurin-21 \
    mvn -q -B package -DskipTests -Dspotless.check.skip=true
  ctx="$BENCH_DIR/.build-ctx"; rm -rf "$ctx"; mkdir -p "$ctx"
  cp "$ROOT"/pay-service/target/pay-service-*[0-9].jar "$ctx/pay-service.jar"
  cp "$BENCH_DIR/Dockerfile.pay-local" "$ctx/Dockerfile"
  docker build -t payim-perf-pay-service:local "$ctx"; rm -rf "$ctx"
fi
docker build -f bench/Dockerfile.client -t "$CLIENT_IMAGE" .
