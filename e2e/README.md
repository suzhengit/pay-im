# 端到端联调

`./run.sh` 用 `deploy/docker-compose.yml` 起全套(PostgreSQL、Redis、NATS JetStream、im-server、pay-service),
再运行 Rust 编写的 e2e 客户端(复用 im-server 的 protobuf 类型,与 `scripts/cross-verify` 相同做法),结束后清理容器和卷。

需要:Docker(含 `docker-compose`)、Rust 工具链。`KEEP=1` 保留环境,`SKIP_UP=1` 只跑测试。
报告见 `docs/e2e-report.md`。
