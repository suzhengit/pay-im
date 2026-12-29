# Changelog

本文件遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/) 格式,版本号遵循[语义化版本](https://semver.org/lang/zh-CN/)。
内容依据 git 历史与 `docs/` 下的设计、验证和审查文档整理。

## [Unreleased]

### Added

- 压测脚本与报告:`bench/`(连接、单聊/群聊、转账、红包)与 [docs/performance-report.md](docs/performance-report.md)。

### Changed

- im-server:PG 存储每条消息的落库事务由 8~9 次往返合并为 3 次,本机实测可持续单聊吞吐约 2000 → 约 8000 msg/s;每连接内存约 24.7 KB → 约 17.4 KB。
- pay-service:账户余额更新由乐观锁重试改为行锁,热点账户转出本机实测约 450 → 约 950 TPS。

## [1.0.0] - 2026-12-26

首个正式版本。IM 实时层(Rust)与支付层(Java)可以通过 `docker compose` 在单机上整体运行,并在真实 PostgreSQL、Redis、NATS JetStream 上跑通端到端联调与故障注入验证。

### Added

- **架构与协议文档**:架构设计、IM 协议、复式账本设计与 DDL([docs/architecture.md](docs/architecture.md)、[docs/im-protocol.md](docs/im-protocol.md)、[docs/ledger-design.md](docs/ledger-design.md))。Protobuf 协议放在 `proto/`,作为单一事实来源。
- **im-server(Rust)**:
  - WebSocket 网关、JWT 鉴权(RS256/ES256 公钥验签)、单聊与群聊收发、消息去重、序号(seq)与离线同步、已读游标。
  - 好友与群组 HTTP 接口、群消息扇出(大群降级为 `SeqNotify`,见 [docs/group-fanout.md](docs/group-fanout.md))。
  - 消息撤回(仅发送者,2 分钟内)。
  - 红包消息发送时调用 pay-service 的 bind 接口绑定红包与消息。
  - PostgreSQL 存储(sqlx 迁移,`im` schema)与内存存储两种实现。
  - NATS JetStream 消费者:接收支付事件并分发为 IM 消息(红包领取、转账等)。
- **pay-service(Java 21 / Spring Boot 3)**:
  - 账户与复式记账账本(PostgreSQL,Flyway 迁移,`pay` schema),充值、转账(发起、确认、退回、撤销)、转账过期退回定时任务。
  - 红包:普通与拼手气红包的创建、领取,Redis 库存预扣(并发抢红包 1000 人抢 100 个无超发),领取资格经 im-server 内部接口校验成员关系(见 [docs/redpacket-design.md](docs/redpacket-design.md))。
  - Transactional Outbox 与 NATS JetStream 事件发布,消费端幂等(见 [docs/consistency.md](docs/consistency.md))。
  - 日终对账与差错报表(余额、凭证平衡、中间户残留、红包金额等,见 [docs/reconciliation.md](docs/reconciliation.md))。
  - `Idempotency-Key` 幂等写接口。
- **部署**:`deploy/docker-compose.yml`(PostgreSQL 16、Redis 7、NATS 2.10 JetStream、im-server、pay-service)、两个服务的多阶段 Dockerfile、`deploy/.env.example`。
- **测试与验证**:
  - 真实环境验证(PostgreSQL / Redis / NATS),记录在 [docs/real-env-verification.md](docs/real-env-verification.md)。
  - 端到端联调 `e2e/run.sh`,167 项通过([docs/e2e-report.md](docs/e2e-report.md))。
  - 故障与恢复验证 `e2e-chaos/run.sh`,7 个场景 154 项通过([docs/chaos-report.md](docs/chaos-report.md))。
  - 跨服务验证 `scripts/cross-verify`、连接压测工具 `scripts/loadtest-conn`。
- **Web 演示客户端**:`web-demo/`(Vite + React + TypeScript),覆盖登录、好友、聊天、发红包、抢红包、余额变化,自带 mock 服务。
- **CI**:GitHub Actions 校验 proto、Rust(fmt、clippy、test)、Java(spotless、verify)。
- **发布与社区文件**:`CHANGELOG.md`、`CONTRIBUTING.md`、`SECURITY.md`、Issue/PR 模板、`scripts/check-links.sh`(Markdown 链接检查,CI 中运行)。

### Changed

- 红包类型统一为 `FIXED` / `RANDOM`(im-server 旧名 `NORMAL` / `LUCKY`);专属红包(`EXCLUSIVE`)在协议中只保留编号,使用时被明确拒绝。
- `pay-service/Dockerfile` 取 jar 的通配符不再依赖 `-SNAPSHOT` 后缀,以适配 1.0.0 正式版本号。
- `im-server` 与 `pay-service` 版本号统一为 1.0.0。

### Fixed

- im-server 使用 PostgreSQL 存储时,seq 并发分配出现的死锁(真实环境验证中发现并修复,见 [docs/real-env-verification.md](docs/real-env-verification.md))。
- Redis 数据丢失后红包库存可由库内槽位重建,领取结果保持一致(见 [docs/chaos-report.md](docs/chaos-report.md))。
- NATS 宕机期间事件留在 outbox 重试,恢复后全部送达且不重复。
- 更多联调与故障注入中发现的问题与修复见 [docs/e2e-report.md](docs/e2e-report.md) 第 4 节和 [docs/chaos-report.md](docs/chaos-report.md)。

### Security

依据 [docs/security-review.md](docs/security-review.md)(共 24 项发现:高 5、中 12、低 7),高、中风险已修复或验证无需修复,并补了回归测试;仍未修的项目见该文档。

- pay-service 不再信任客户端自报的 `X-User-Id`,改为 JWT 验签(RS256/ES256 公钥,开发可用 HS256;拒绝 `alg=none` 与算法混淆,校验 `exp`、`nbf`、`aud`、`sub`)。除健康检查外所有路径默认要求 JWT,未配置密钥时启动失败。
- `/internal/reconcile/**` 增加内部密钥鉴权(无密钥返回 403)。
- 修复越权:转账单与余额的访问限定当事人;领取红包前校验会话成员资格。
- 模拟支付通道仅在 `payim.channel.simulated=true` 时装配,prod profile 关闭;prod 下没有真实支付通道时启动失败,不会悄悄允许无限充值。
- 校验金额(负数、0、溢出、超大值、客户端指定手续费)。
- 并发竞态(双花、重复收款、重复退回、重复领取)有并发测试覆盖。

### Known limitations

- 仍无账号注册/登录服务;JWT 的生产签发方(ES256/RS256)未实现,联调使用开发共享密钥。
- 只验证了单机单实例;多实例 im-server / pay-service、网络分区、PG 主从切换未验证。
- 红包过期时间、单包金额上限、每人每日限额等风控规则未实现;群主撤回他人消息未实现。
- 离线推送(APNs 等)与压测(任务 3.2)未完成;outbox 已发布行的归档清理未实现。
- 完整列表见各验证文档的"未验证项"章节。

[Unreleased]: https://github.com/suzhengit/pay-im/compare/v1.0.0...HEAD
[1.0.0]: https://github.com/suzhengit/pay-im/releases/tag/v1.0.0
