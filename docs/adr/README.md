# 架构决策记录(ADR)

每篇固定结构:状态、背景、考虑的选项、决策、后果、证据、若重做会怎么改。证据只引用仓库里的真实代码路径与 `docs/*-report.md` 中的实测结果;没有实测的地方在文中明确标注。

| 编号 | 标题 | 状态 |
|---|---|---|
| [0001](0001-im-rust-pay-java.md) | IM 实时层用 Rust,支付层用 Java | 已采纳 |
| [0002](0002-redpacket-concurrency.md) | 红包并发方案:Redis Lua 预扣 + 数据库兜底 | 已采纳 |
| [0003](0003-message-fund-consistency.md) | 消息与资金一致性:Outbox + JetStream + 幂等消费 | 已采纳 |
| [0004](0004-group-fanout.md) | 群聊扩散:存储读扩散 + 在线写扩散 + 大群降级 | 已采纳 |

相关文档:`docs/architecture.md`(§12 决策摘要)、`docs/redpacket-design.md`、`docs/consistency.md`、`docs/group-fanout.md`、`docs/e2e-report.md`、`docs/chaos-report.md`、`docs/real-env-verification.md`。
