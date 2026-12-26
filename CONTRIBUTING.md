# 贡献指南

感谢你愿意参与 PayIM。本文说明如何搭建环境、构建、测试,以及提交和 PR 的约定。命令都从仓库根目录的相对路径写出,与 [CI](.github/workflows/ci.yml) 实际执行的一致。

动手前建议先读 [docs/architecture.md](docs/architecture.md)。涉及协议或资金逻辑的改动,请先开 Issue 讨论。安全问题不要公开提 Issue,见 [SECURITY.md](SECURITY.md)。

## 仓库结构

| 目录 | 内容 |
|---|---|
| `im-server/` | Rust 实时层(Cargo 工程) |
| `pay-service/` | Java 21 / Spring Boot 3 支付层(Maven 工程) |
| `proto/` | Protobuf 协议,单一事实来源 |
| `deploy/` | docker-compose 与环境变量模板 |
| `e2e/`、`e2e-chaos/` | 端到端联调与故障注入(各自独立的 Cargo 工程) |
| `scripts/` | `cross-verify`、`loadtest-conn`、`check-links.sh` |
| `web-demo/` | Web 演示客户端(Vite + React + TypeScript) |
| `docs/` | 设计、验证与审查文档 |

## 开发环境

| 工具 | 版本 | 用途 |
|---|---|---|
| Rust | stable,至少 1.75(`im-server/Cargo.toml` 的 `rust-version`),含 `rustfmt`、`clippy` | im-server |
| protoc | 任意较新版本 | im-server 的 `build.rs` 与 proto 校验 |
| JDK | 21(CI 用 Temurin 21) | pay-service |
| Maven | 3.9 及以上(仓库没有 Maven Wrapper) | pay-service |
| Docker 与 docker compose | | 本地基础设施、端到端联调 |
| Node.js、npm | 较新的 LTS | 仅 `web-demo/` 需要 |
| python3 | | `scripts/check-links.sh` |

macOS 安装 protoc:`brew install protobuf`;Debian/Ubuntu:`sudo apt-get install -y protobuf-compiler`。

## 启动基础设施

```bash
cp deploy/.env.example deploy/.env
docker compose -f deploy/docker-compose.yml --env-file deploy/.env up -d
```

`deploy/.env` 不提交。`.env.example` 里的密钥只用于本地开发。表结构由应用启动时自动迁移(pay-service 用 Flyway,im-server 用 sqlx migrate)。

## 构建与测试

### im-server(Rust)

```bash
cd im-server
cargo build
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

默认测试使用内存存储,不需要外部服务。针对真实 PostgreSQL 或 NATS 的用例需要设置环境变量,详见 [docs/real-env-verification.md](docs/real-env-verification.md):

```bash
IM_TEST_PG_URL=postgres://<user>:<password>@localhost:<port>/<db> cargo test
NATS_TEST_URL=nats://127.0.0.1:<port> cargo test --test nats_consumer -- --ignored --test-threads=1
```

### pay-service(Java)

```bash
cd pay-service
mvn -B -ntp spotless:check     # 格式检查(google-java-format)
mvn -B -ntp verify             # 编译、测试、打包,verify 阶段会再跑 spotless:check
mvn -q -DskipTests package     # 只打包
```

格式不符时运行 `mvn spotless:apply` 自动修正。默认测试使用 H2(PostgreSQL 模式)。针对真实 PostgreSQL / Redis / NATS 的测试用法见 [docs/real-env-verification.md](docs/real-env-verification.md)。

### Protobuf

```bash
protoc -I proto --descriptor_set_out=/dev/null proto/*.proto
```

修改 `proto/` 后必须同时更新 [docs/im-protocol.md](docs/im-protocol.md),并保证 im-server 与 web-demo 都能编译、测试通过。

### 端到端与故障注入

需要 Docker 和 Rust 工具链。脚本会自己起容器并在结束后清理(`down -v`,只清理各自的项目名):

```bash
e2e/run.sh                  # 全套联调,KEEP=1 保留环境,SKIP_UP=1 只跑测试
e2e-chaos/run.sh            # 全部故障场景,e2e-chaos/run.sh 2 4 只跑场景 2 和 4
scripts/cross-verify/run.sh # 真实 im-server 与 pay-service 跨服务验证
```

具体参数见 [e2e/README.md](e2e/README.md) 与 [e2e-chaos/README.md](e2e-chaos/README.md)。这些脚本较慢,不在 CI 里运行,改动 IM 与支付交互、outbox、红包或对账逻辑时请在本地跑一遍。

### Web 演示客户端

```bash
cd web-demo
npm install
npm run typecheck && npm run lint && npm test
npm run build
```

### 文档链接检查

```bash
scripts/check-links.sh
```

检查所有 `.md` 的相对链接、图片路径和 `#锚点`,外链只列出不请求。CI 会运行它。

## 代码规范

- **Rust**:`rustfmt.toml`(max_width = 100)为准;`cargo clippy -- -D warnings` 必须无告警;不要为了通过检查而加 `#[allow]`,确需加时写明理由。
- **Java**:google-java-format 1.25.2(由 spotless 强制);金额一律用整数分(`long`),不要用浮点。
- **资金相关**:所有写接口要幂等(`Idempotency-Key` 或业务唯一键);账本只追加,不改、不删分录;任何会改变余额的路径都要有并发或回归测试。
- **安全**:不在代码、日志、测试数据里放真实密钥;输入在边界处校验;SQL 一律参数化。
- **文档**:行为、接口、协议变化要同步更新 `docs/` 对应文档。新增 Markdown 文件后运行 `scripts/check-links.sh`。

## 提交规范

提交信息使用 [Conventional Commits](https://www.conventionalcommits.org/zh-hans/v1.0.0/) 风格,与现有历史一致:

```text
<type>: <简短描述>

<可选正文:为什么改,影响什么>
```

`type` 取 `feat`、`fix`、`docs`、`test`、`refactor`、`perf`、`chore`、`ci` 之一。一个提交只做一件事,正文写原因而不是复述 diff。

## Pull Request 流程

1. Fork 仓库,从 `master` 切出特性分支,例如 `fix/outbox-retry`。
2. 修改并补测试。本地至少跑通你改动部分对应的检查(见上文"构建与测试")。
3. 提交 PR 到 `master`,按 [PR 模板](.github/pull_request_template.md) 填写。
4. CI 必须全绿:`proto`、`rust`、`java`、`links` 四个 job。
5. 至少一位维护者评审通过后合并。评审意见请用新的提交回应,合并时由维护者决定是否压缩提交。
6. 用户可见的变化请在 [CHANGELOG.md](CHANGELOG.md) 的 `Unreleased` 下补一行。

## 报告问题

使用 [Issue 模板](.github/ISSUE_TEMPLATE/) 提交 Bug 或功能建议。请附上版本、复现步骤和相关日志,日志中不要包含密钥或真实用户数据。

## 许可证

贡献的代码按 [Apache-2.0](LICENSE) 授权。
