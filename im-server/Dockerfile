# 构建上下文必须是仓库根目录(build.rs 读取 ../proto/im.proto):
#   docker build -f im-server/Dockerfile .
FROM rust:1-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends protobuf-compiler \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY proto ./proto
COPY im-server ./im-server
WORKDIR /src/im-server
# 不用 BuildKit 缓存挂载(本机 Colima 没有 buildx),经典构建器即可
RUN cargo build --release --locked --bin im-server \
    && cp target/release/im-server /im-server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home im
USER im
COPY --from=build /im-server /usr/local/bin/im-server
ENV IM_HTTP_ADDR=0.0.0.0:8080
EXPOSE 8080
HEALTHCHECK --interval=5s --timeout=3s --retries=12 --start-period=5s \
    CMD curl -fsS http://127.0.0.1:8080/health || exit 1
ENTRYPOINT ["im-server"]
