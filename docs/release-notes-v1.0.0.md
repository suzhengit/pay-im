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
| 真实 PostgreSQL / Redis / NATS 验证 | 通过(验证中发现并修复了 im-server 的 seq 并发死锁) | [real-env-verification.md](real-env-verification.md) |
| 端到端联调 `e2e/run.sh` | 167 项通过 | [e2e-report.md](e2e-report.md) |
| 故障与恢复 `e2e-chaos/run.sh`(7 个场景) | 154 项通过 | [chaos-report.md](chaos-report.md) |
| 安全审查 | 24 项发现(高 5、中 12、低 7),高、中风险已修复或验证无需修复,并补了回归测试 | [security-review.md](security-review.md) |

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
- 离线推送(APNs 等)与压测未完成。

各验证文档的"未验证项"章节有完整列表。

## 变更记录

完整变更见仓库根目录的 `CHANGELOG.md`。

## 许可证

Apache-2.0
