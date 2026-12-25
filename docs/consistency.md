# 消息与资金变动的一致性(outbox + MQ + 幂等消费)

目标:**钱变了,事件一定最终送到 IM;事件重复送达,会话里也只出现一条消息**。传输层只保证"至少一次",端到端效果靠"发布端事务内落库 + 消费端幂等"达成恰好一次(协议文档 §9)。

## 1. 总体流程

```mermaid
sequenceDiagram
    participant S as pay-service(业务事务)
    participant DB as PostgreSQL
    participant R as OutboxRelay
    participant Q as EventBus(NATS JetStream)
    participant C as im-server PaymentEventConsumer
    participant M as 消息存储

    S->>DB: BEGIN; 记账 + 状态迁移 + INSERT outbox; COMMIT
    R->>DB: 抢租约(CAS locked_until)
    R->>Q: publish(subject, event_id, payload)
    Q-->>R: PubAck
    R->>DB: status=PUBLISHED
    Q->>C: 投递(至少一次)
    C->>M: post_system(client_msg_id=业务键) 去重+seq+落库
    C-->>Q: ack(落库成功之后)
```

## 2. 组件与代码位置

| 组件 | 位置 |
|---|---|
| outbox 表 | `pay-service/src/main/resources/db/migration/common/V2_5__outbox.sql` |
| 事件发布接口 `PayEventPublisher`,outbox 实现 `OutboxPayEventPublisher` | `pay-service/.../outbox/` |
| 中继器 `OutboxRelay`(租约、退避、死信) | 同上 |
| 队列抽象 `EventBus`,内存实现 `InMemoryEventBus` | 同上(NATS 实现见 §7) |
| 业务接入点 | `TransferService`(confirm/refund)、`RedPacketService`(claim/expire) |
| IM 消费端 `PaymentEventConsumer` | `im-server/src/core/payment_events.rs` |

**事件契约**:主题 `pay.events.{transfer.completed,transfer.refunded,redpacket.claimed,redpacket.finished,redpacket.expired}`;载荷为 JSON(首版;架构文档 §3.3 规划的 Protobuf 待后续替换,字段不变):`event_id, event_type, aggregate_version, msg_type, biz_id, event, actor_uid, amount_cent, event_time_ms`,转账另带 `from_uid/to_uid`(用于定位单聊会话)。

**event_id** 由业务键确定性派生(`UUID.nameUUIDFromBytes("transfer.completed:12")`),与架构文档写的 UUIDv7 不同:这样业务重试写 outbox 时靠 `UNIQUE(event_id)` 天然去重。顺序依赖不靠 id,靠 `aggregate_version`。

## 3. 关键设计

1. **同一事务写 outbox**:`OutboxPayEventPublisher.publish` 标 `Propagation.MANDATORY`,不在事务内调用直接抛异常,杜绝事务外写入造成的状态与事件脱节。转账的 confirm/refund 本身在同一事务里完成"状态 CAS + 记账 + 写 outbox"。
2. **中继器**:`findDue`(`status=PENDING AND next_attempt_at<=now AND 租约已过期`)→ 对每行 `UPDATE ... SET locked_until=now+lease WHERE ... 条件`(CAS,影响 1 行才算抢到)→ 投递 → 标记 `PUBLISHED`。多实例并行安全;抢到租约的实例宕机,租约过期后别的实例接管。不依赖 `SKIP LOCKED`,H2/PG 行为一致,也不在持有数据库事务时调用网络。
3. **重试与退避**:失败后 `attempts+1`,`next_attempt_at = now + min(base·2^(attempts-1), max)`(默认 1s 起,封顶 5 分钟)。达到 `max-attempts`(默认 20)转 `DEAD`,不再自动重试,需要人工/对账介入。
4. **队列语义**:`publish` 正常返回 = 队列已持久化;抛异常 = 结果未知,必须重试。发布时携带 `event_id`(对应 `Nats-Msg-Id`),让 JetStream 在去重窗口内丢弃重复。
5. **消费端幂等**:`PaymentEventConsumer` 把 `(msg_type, biz_id, event, actor_uid)` 拼成 `client_msg_id`,调用 `ImCore::post_system`。存储层的 `(sender_uid=0, client_msg_id)` 唯一约束让"去重 + seq 分配 + 落库"原子完成,命中重复时直接返回首次结果且**不再推送**。该键在协议文档 §8.3 已约定,并且不依赖 `event_id`,即便事件被重新生成也不会出重复消息。`msg_type` 参与键,避免转账 id 与红包 id 碰撞。
6. **ack 时机**:仅在 `handle` 返回 `Ok` 或永久错误(`Malformed`/`Unroutable`,应转死信队列)后 ack;`Transient`(存储故障)不 ack,等待重投。

## 4. 失败场景与对策

| # | 场景 | 后果 | 对策 | 验证 |
|---|---|---|---|---|
| 1 | **支付成功,消息丢失**:业务事务提交后进程立刻崩溃 | 无 outbox 则永远没有事件 | outbox 与资金同一事务提交,事件必然存在;中继器恢复后继续投递 | `committedThenRelayDeliversExactlyOnce` |
| 1b | 写完 outbox 但事务未提交就崩溃 | 事件存在但钱没动 | 同一事务整体回滚,事件与资金一起消失 | `crashAfterWritingOutboxRollsBackMoneyAndEventTogether` |
| 2 | **投递前失败**:队列不可用/超时 | 事件滞留 | 指数退避重试;超限转 DEAD 并告警 | `failureBeforeDeliveryRetriesWithBackoffThenSucceeds`、`exhaustedRetriesGoDeadAndStopRetrying` |
| 3 | **投递后、确认前宕机**:队列已收,`PUBLISHED` 没写上 | 租约到期后重投,队列里出现两条 | 队列按 `event_id` 去重(窗口内);窗口外由消费端幂等兜底 | `crashAfterDeliveryBeforeAck...`(消费端收到 2 次、生效 1 次)、`queueSideDedupByEventId...` |
| 4 | **消息重复**:重投、队列重放、消费端 ack 丢失 | 重复通知 | 消费端按业务键去重;Rust 测试覆盖重复、event_id 重新生成、16 路并发重复 | `redelivery_produces_no_duplicate_message_or_push`、`concurrent_duplicate_consumption_applies_once` |
| 5 | **中继器宕机** | 租约内的行暂时卡住 | 租约过期后任何实例接管;多实例 CAS 抢占不重复投递 | `relayCrashHoldingLeaseIsRecoveredAfterLeaseExpires`、`concurrentRelaysDeliverEachEventOnce` |
| 6 | **消费端宕机**:落库前 / 落库后 ack 前 | 前者事件未处理,后者会重投 | 前者不 ack → 重投;后者重投命中去重 | `storage_failure_is_retryable_and_redelivery_succeeds_once` |
| 7 | **乱序**:重试、多中继器导致后发事件先到(如"领完"先于最后一次"领取") | 通知顺序与资金顺序不一致 | 不依赖全局顺序:每个事件是独立的系统消息(键不同,都保留),带 `aggregate_version` 与 `event_time_ms` 供客户端判断状态新旧;红包卡片状态以支付层查询为准(协议文档 §8.4)。同一聚合严格有序不是目标 | `out_of_order_events_are_all_kept_with_distinct_keys` |
| 8 | **业务重试**:客户端重复确认/退款 | 重复事件 | 状态 CAS 已使资金幂等;事件键由业务键派生,`UNIQUE(event_id)` 吞掉重复 | `businessRetriesDoNotDuplicateEvents` |
| 9 | **毒消息 / 无法定位会话** | 无限重投阻塞 | 永久错误直接 ack 并转死信,交对账(docs 协议 §9 第 5 点) | `poison_and_unroutable_events_are_permanent_errors` |

## 5. 已知限制

- **红包事务边界**:红包引擎目前只有内存仓储(`InMemoryRedPacketRepository`),`claim` 中落账由 `LedgerPort` 在自己的事务里完成,outbox 写入在其后。生产的 PostgreSQL 仓储实现必须让"落账 + 写 outbox"处于同一事务(`MANDATORY` 会在事务外直接报错)。在此之前的缓解:`claim` 重试(同用户重复领取)会重新发布同一业务键的事件,由 outbox 去重,可补发丢失的事件;缺口由对账兜底。
- **红包事件无会话信息**:`RedPacketService` 不知道红包发在哪个会话。消费端支持载荷里的 `conv_id`,或注入 `ConvResolver`(按 `biz_id` 查支付单绑定的会话与原消息 id);两者都没有时按永久错误处理。接入群红包前需要实现 `ConvResolver`。
- **NATS 未接入**:`EventBus` 目前只有内存实现;im-server 侧 `PaymentEventConsumer::handle` 是与传输无关的入口,等 JetStream 适配层(拉取消费者、落库后 ack、`max_deliver` + 死信主题)后接上。
- **归档**:`PUBLISHED` 行需要定期归档/清理,尚未实现。
- **事件范围**:架构文档列出的 `redpacket.created`、`transfer.failed` 暂未发布(IM 侧无对应 `PayEventContent` 事件类型)。
- **转账过期退回**:`TransferService.refundExpired` 原先在类内自调用 `refund`,`@Transactional` 不生效;为让 outbox 与退款同事务,已改为逐笔 `TransactionTemplate`。

## 6. 配置

`payim.outbox.relay.enabled`(默认 false)、`poll-ms`(500)、`batch-size`(100)、`lease-seconds`(30)、`base-backoff-ms`(1000)、`max-backoff-ms`(300000)、`max-attempts`(20)。

## 7. 未验证项

PostgreSQL、NATS JetStream 与真实多进程场景均未验证(测试用 H2 + 内存队列)。

## 8. NATS 主题与流

发布端(pay-service)与消费端(im-server `src/nats_consumer.rs`)的传输契约。取代 §5 中"NATS 未接入"里 im-server 一侧的描述。

| 项 | 值 |
|---|---|
| 流名 | `PAY_EVENTS`(File 存储,去重窗口 120s) |
| 流主题 | `pay.events.>`(业务事件)、`pay.dead.>`(死信)。先建流的一方若只含 `pay.events.>`,im-server 启动时会补上 `pay.dead.>` |
| 事件主题 | `pay.events.<event_type>`,如 `pay.events.transfer.completed`、`pay.events.redpacket.claimed`(§2 事件契约) |
| 载荷 | UTF-8 JSON,字段见 §2;im-server 忽略未知字段 |
| 发布头 | `Nats-Msg-Id = event_id`(流内去重) |
| 消费者 | durable 拉取消费者 `im-server-payment`,过滤 `pay.events.>`,显式 ack,`ack_wait` 30s,`max_deliver` 10 |
| 死信主题 | `pay.dead.events`,头 `Pay-Dead-Reason`、`Pay-Original-Subject`、`Pay-Deliveries`,`Nats-Msg-Id = dead-<原流序号>`,载荷为原样 |

**消费流程**:`PaymentEventConsumer::handle` 成功(新写入或命中重复)→ ack;永久错误(载荷非法、无法定位会话)→ 先发死信、再 ack;暂时性错误 → `nak` 并延迟 `min(1s·2^(n-1), 60s)` 重投,第 `max_deliver` 次仍失败 → 发死信后 ack。死信发布失败则 nak,不丢事件。幂等键是业务键 `(msg_type, biz_id, event, actor_uid)`(§3.5),`event_id` 重新生成也不会出重复消息;`event_id` 只用于流内去重窗口。

**启动与关闭**:`IM_NATS_URL` 未设置则不启用(info 日志);设置后在后台连接,失败按 1s 起翻倍、封顶 30s 退避重连,不阻塞网关启动。收到关闭信号并等网关排空后停止拉取,处理完在途消息再退出,未 ack 的由服务端重投。其它变量:`IM_NATS_STREAM`、`IM_NATS_CONSUMER`、`IM_NATS_MAX_DELIVER`。

**指标**(`/metrics`):`im_pay_events_total{result="success|duplicate|failure|dead_letter"}`。`failure` 每次失败投递都计一次,`dead_letter` 计转入死信的事件数。

**测试**:`im-server/tests/nats_consumer.rs`(真实 nats-server,`#[ignore]`,运行方法见文件头),覆盖重复投递去重、失败重投、超限与毒消息进死信、nats-server 宕机重启与消费者重启后续消费、服务端晚于 im-server 启动、发布端先建流。

**未覆盖**:服务端在 `max_deliver` 之前因 `ack_wait` 超时(处理卡死)耗尽投递次数时,消息由 JetStream 停止投递但不会进我们的死信主题(需订阅 `$JS.EVENT.ADVISORY.CONSUMER.MAX_DELIVERIES.*` 补偿,未做);集群/多副本流未验证。

### 8.1 发布端实现(pay-service)

`NatsEventBus`(`pay-service/.../outbox/`,依赖 `io.nats:jnats`)实现 `EventBus`:

- 用 `payim.eventbus=nats|memory` 切换,**默认 `memory`**。`nats` 时读 `payim.nats.url`(默认 `nats://localhost:4222`)、`user`/`password` 或 `token`、`publish-timeout-ms`(5000)、`duplicate-window-seconds`(120,与上表一致)、`max-age-days`(7)、`replicas`(1)。
- 发布 = `JetStream.publish(subject, payload, messageId=event_id, expectedStream=PAY_EVENTS)`,**收到 PubAck 才返回**;超时、断连、无 ack 都抛 `NatsPublishException`,由 `OutboxRelay` 退避重试。窗口内重复的 `event_id` 由服务端丢弃(PubAck 标记 duplicate,视为成功)。
- 连接惰性建立:启动时 NATS 不可用不会拖垮 pay-service,首次发布时连接并确保流存在(不存在则按上表创建,仅含 `pay.events.>`;已存在则不改动,只校验覆盖 `pay.events.>`)。
- 主题必须是 `pay.events.<非空后缀>`,`event_id` 不得为空,否则抛 `IllegalArgumentException`(不会重试)。

**契约提醒(与 im-server 对齐的字段类型)**:载荷里的 `conv_id` 是**字符串**(群 `g:<id>`、单聊 `s:<小uid>:<大uid>`),与 im-server `PayEventEnvelope.conv_id: Option<String>` 一致;早期版本写的是整数,im-server 会判为非法载荷。pay-service 的红包 `conversation_id`(库表 `varchar(64)`、接口 `conversationId`)同样是这个字符串。
