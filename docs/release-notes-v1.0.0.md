# PayIM v1.0.0

带支付能力(转账、红包)的开源 IM 系统的首个正式版本。IM 实时层用 Rust,支付层用 Java 21 / Spring Boot 3,在单机上可用 `docker compose` 整体运行,并已在真实 PostgreSQL、Redis、NATS JetStream 上完成端到端联调与故障注入验证。

## 亮点

- **IM 与资金分层**:IM 层不碰资金;账本使用 PostgreSQL 复式记账,只追加不改写。
- **消息与资金的一致性**:资金事件通过 Transactional Outbox 发布到 NATS JetStream,消费端幂等。NATS 宕机期间事件留在 outbox,恢复后全部送达且不重复([docs/consistency.md](consistency.md))。
- **红包**:普通(等额)与拼手气红包,Redis 预扣库存;1000 人抢 100 个无超发;领取前校验会话成员资格;Redis 数据丢失后可恢复一致。
- **转账**:发起、确认、退回、撤销,到期自动退回。
- **IM 能力**:WebSocket 网关、JWT 验签、单聊与群聊、消息去重与 seq、离线同步、好友与群、消息撤回(发送者,2 分钟内)。
- **对账**:日终对账校验余额、凭证平衡、中间户残留、红包金额,输出差错报表([docs/reconciliation.md](reconciliation.md))。
- **Web 演示客户端**:`web-demo/` 覆盖登录、聊天、发红包、抢红包、余额变化,自带 mock 服务,不需要后端即可体验。

## 验证情况

| 项目 | 结果 | 文档 |
|---|---|---|
| 真实 PostgreSQL / Redis / NATS 验证 | 通过(验证中发现并修复了无事务冻结资金、双方同时加好友死锁、缺少 Redis 客户端 3 个问题) | [real-env-verification.md](real-env-verification.md) |
| 端到端联调 `e2e/run.sh` | 167 项通过 | [e2e-report.md](e2e-report.md) |
| 故障与恢复 `e2e-chaos/run.sh`(7 个场景) | 154 项通过 | [chaos-report.md](chaos-report.md) |
| 安全审查 | 24 项发现(高 5、中 12、低 7);仍有中风险未修项(pay-service 限流、支付事件无签名、令牌吊销),详见文档 | [security-review.md](security-review.md) |
| 压测(4 vCPU / 6 GB 笔记本虚拟机) | 10 万长连接 0 掉线;PG 单聊约 8000 msg/s;转账 2350~2780 TPS;单红包约 1490 次/s | [performance-report.md](performance-report.md) |

## 安全

升级或部署前请阅读 [security-review.md](security-review.md)。要点:pay-service 不再信任 `X-User-Id`,所有接口需要 JWT;对账等内部接口需要内部密钥;模拟支付通道在 prod profile 下关闭。漏洞请通过 GitHub Security Advisories 私下报告,见仓库根目录的 `SECURITY.md`。

## 快速开始

```bash
cp deploy/.env.example deploy/.env
docker compose -f deploy/docker-compose.yml --env-file deploy/.env up -d
```

`deploy/.env.example` 中的密钥只用于本地开发,生产环境必须更换。一键端到端联调:`e2e/run.sh`。完整步骤见仓库根目录的 `README.md` 与 `CONTRIBUTING.md`。

## 已知限制

- 没有账号注册/登录服务;JWT 的生产签发方(ES256/RS256)需要自行提供,联调用开发共享密钥。
- 只验证了单机单实例;多实例、网络分区、PostgreSQL 主从切换未验证。
- 红包过期时间、单包金额上限、每人每日限额等风控规则未实现;群主撤回他人消息未实现;专属红包未实现。
- 离线推送(APNs 等)未实现。
- 压测未达设计目标的两项:PG 持久化单聊(目标 ≥2 万 msg/s)、单红包抢占(目标 ≥5000 次/s),原因见 [performance-report.md](performance-report.md)。
- GitHub Actions CI 目前在 `actions/checkout` 步骤失败(仓库使用 SHA-256 对象格式,疑似不兼容),本版本的测试结果来自本地运行。
- `OutboxFaultInjectionTest.failureBeforeDeliveryRetriesWithBackoffThenSucceeds` 在 H2 下失败,原因未查明。

各验证文档的"未验证项"章节有完整列表。

## 变更记录

完整变更见仓库根目录的 `CHANGELOG.md`。

## 许可证

Apache-2.0
