# ADR 0003:消息与资金的一致性方案

- 状态:已采纳(对应 `docs/architecture.md` §5、D6;实现细节见 `docs/consistency.md`)
- 日期:2026-12

## 背景

转账或红包的资金变动发生在 PostgreSQL 账本里,聊天里要出现对应的事件消息(如"某某领取了你的红包")。两个系统无法放进同一个事务:

- 先扣款后发消息:发消息前崩溃,钱动了,聊天没有卡片;
- 先发消息后扣款:扣款失败,卡片在而钱没动;
- 直接双写加重试:"提交成功但响应丢失"的窗口仍在。

目标:**钱变了,事件一定最终送到 IM;事件重复送达,会话里也只出现一条消息。**

## 考虑的选项

**A. 2PC / XA**:IM 存储与账本都作为参与者。
- 优点:强一致。
- 缺点:IM 存储(sqlx + 自有表)与账本是两个服务,要两边都支持 XA;协调者故障会阻塞并持有锁;对一个要求 `docker-compose` 轻量运行的项目过重。

**B. TCC**:Try 冻结资金、Confirm/Cancel 由 IM 消息结果驱动。
- 优点:不阻塞资源。
- 缺点:要为每种业务写 Try/Confirm/Cancel 三个接口,并处理空回滚、悬挂、幂等;消息发送本身不是需要回滚的资源,收益有限。

**C. 事务消息(如 RocketMQ 半消息)**:
- 优点:语义正好匹配。
- 缺点:依赖特定 MQ;本项目选 NATS JetStream(单二进制、适合单机体验),它没有半消息。

**D. Saga**:把"扣款"和"发消息"拆成两个本地事务,失败时补偿。
- 优点:不要求分布式事务。
- 缺点:消息是资金事实的派生物,不需要"撤销已发的消息";编排与补偿状态机比必要的复杂。

**E. Transactional Outbox + JetStream + 幂等消费(采纳)**:在资金事务内写 outbox 行,中继器异步投递到 JetStream,im-server 消费时以业务键去重落库。
- 优点:只依赖本地 ACID 事务;不需要分布式事务协调者;重复与乱序由幂等键消化。
- 缺点:消息有延迟(最终一致);outbox 要归档;需要对账兜底。

## 决策

采用 E。原则是**资金事实为准,消息是资金事实的派生**。

- 生产端:`OutboxPayEventPublisher.publish` 标 `Propagation.MANDATORY`,不在事务内调用直接抛异常;红包的创建、领取、过期退回都在 `RedPacketService.TxRunner` 提供的同一事务内写 outbox(`pay-service/src/main/java/com/payim/pay/outbox/`)。
- 中继器 `OutboxRelay`:CAS 租约抢占、指数退避(1 秒起,封顶 5 分钟)、超过 20 次转 `DEAD`;不依赖 `SKIP LOCKED`,不在持有数据库事务时调用网络。
- 传输:JetStream 流 `PAY_EVENTS`,发布带 `Nats-Msg-Id = event_id`,去重窗口 120 秒;消费者 `im-server-payment`,显式 ack,`max_deliver` 10,毒消息进 `pay.dead.>`。
- 消费端幂等:`PaymentEventConsumer`(`im-server/src/core/payment_events.rs`)用 `(msg_type, biz_id, event, actor_uid)` 拼成 `client_msg_id` 调 `ImCore::post_system`,存储层 `(sender_uid=0, client_msg_id)` 唯一约束让去重 + seq 分配 + 落库原子完成,**不依赖 event_id**,所以事件被重新生成也不会出重复消息。落库成功后才 ack。
- 兜底:对账模块(`pay-service/.../reconcile/`,`docs/reconciliation.md`)。

## 后果

正面:
- 提交即有事件:同一事务回滚时资金与事件一起消失,没有"钱动了没事件"的窗口。
- 不要求全局顺序:每个事件是独立的系统消息,带 `aggregate_version` 与 `event_time_ms`,红包卡片状态以支付层查询为准。

负面与已知风险(均来自 `docs/consistency.md` §5、§8 与 `docs/e2e-report.md` §7.4):
- 消息是**最终**一致,有延迟;NATS 故障时事件滞留在 outbox。
- 同一聚合的事件不保证严格有序。
- `redpacket.created`、`transfer.failed` 事件未发布。
- 支付事件消息的 `ref_msg_id` 为空,客户端只能靠 `biz_id` 关联原卡片。
- 服务端在 `max_deliver` 之前因 `ack_wait` 超时耗尽投递次数的消息,JetStream 停止投递但不进我们的死信主题,未做补偿。
- `PUBLISHED` 行的归档/清理未实现。
- 多实例(两个 outbox 中继、两个 im-server)下的行为只有单元测试(`concurrentRelaysDeliverEachEventOnce`),没有多进程实测;JetStream 集群/多副本未验证。
- 死信(`DEAD`)需要人工或对账介入,目前没有自动处置流程。

## 证据

- `docs/consistency.md` §4 列出 9 类失败场景及对应测试(例如 `committedThenRelayDeliversExactlyOnce`、`crashAfterWritingOutboxRollsBackMoneyAndEventTogether`、`concurrentRelaysDeliverEachEventOnce`、`concurrent_duplicate_consumption_applies_once`)。
- `docs/chaos-report.md`(154 项通过):
  - 场景 2:NATS 停机 8 秒,期间 3 人领取照常成功,4 条事件留在 outbox 并重试;NATS 恢复后几秒内全部送达,IM 存储里恰好 4 条事件消息、seq 连续,无 `DEAD`。
  - 场景 5:创建红包中途 `kill -9`,三轮后事件最终全部送达(300 条,恰好一次),对账 CLEAN。
  - 场景 7:SIGTERM 时领取事件在途,重启后事件恰好一条。
- `docs/real-env-verification.md` §4:真实 NATS 上 `NatsEventBusTest` 5/5、`nats_consumer` 6/6 通过。
- `docs/e2e-report.md` §3 步骤 11:领取事件经 outbox → NATS → im-server 到达发送者,耗时约 290 ms(单次观测,不是统计值)。
- 混沌测试中发现并修复:NATS 不可用时 SIGTERM 导致 im-server 退不出来(`docs/chaos-report.md` §3 第 1 条),回归测试 `im-server/tests/nats_consumer.rs::shutdown_does_not_hang_when_nats_is_unresponsive`。

## 若重做会怎么改

- 一开始就把 `ref_msg_id`、会话信息放进事件载荷,而不是事后补 `ConvResolver`。
- 用 Protobuf 定义事件(架构文档原计划),而不是首版 JSON,减少字段类型漂移(`conv_id` 整数/字符串问题)。
- 订阅 JetStream 的 `MAX_DELIVERIES` advisory,补上"耗尽投递次数但未进死信"的缺口。
- outbox 的归档任务与 `DEAD` 告警在第一版就做。
- 流量变大后用逻辑复制(如 Debezium)替代轮询式中继,架构文档风险表已提到这个方向。
