# PayIM 架构设计文档

> 状态:草案 v0.1(仅设计,无代码)
> 目标:带支付能力(红包、转账)的开源 IM 系统。IM 实时层使用 Rust(tokio + axum),支付层使用 Java 21(Spring Boot 3)。

## 1. 设计目标与原则

1. **资金正确性优先于一切**:账本不丢、不重、不负;任何故障下借贷平衡。
2. **消息与资金最终一致**:资金变动成功,对应的"转账/红包"消息必达;消息发出,对应资金事实必存在。
3. **两层各司其职**:IM 层追求高并发低延迟,允许丢失在线推送(可重拉);支付层追求强一致,允许牺牲部分吞吐。
4. **单机可运行**:`docker-compose up` 即可完整体验,同时架构能水平扩展。
5. **边界清晰**:IM 层不碰钱,支付层不管连接。两者只通过 gRPC 与事件通信。

## 2. 系统边界与模块划分

### 2.1 边界

- **系统内**:用户接入、会话与消息、在线状态、账户与账本、转账、红包、对账。
- **系统外**:真实资金通道(银行卡充值/提现、第三方支付)。首版以"充值/提现网关接口 + Mock 实现"代替,不在范围内。
- **信任边界**:客户端不可信。所有金额、收款人、幂等键在支付层服务端校验;IM 层只做鉴权与路由。

### 2.2 模块

| 模块 | 语言 | 职责 | 状态存储 |
|---|---|---|---|
| `gateway`(接入网关) | Rust | WebSocket 长连接、鉴权、心跳、协议编解码、背压 | 内存(连接表) |
| `im-core`(消息核心) | Rust | 消息收发、会话、离线消息、已读回执、群成员路由 | PostgreSQL/Redis |
| `presence`(在线状态) | Rust(并入 im-core,可拆) | 用户在线/离线、多端状态、所在网关节点 | Redis |
| `pay-account`(账户/账本) | Java | 账户、复式记账、余额、冻结 | PostgreSQL |
| `pay-transfer`(转账) | Java | 转账状态机、幂等、风控钩子 | PostgreSQL |
| `pay-redpacket`(红包) | Java | 发红包(冻结)、抢红包(分配)、过期退款 | PostgreSQL + Redis |
| `pay-outbox-relay`(发件箱中继) | Java | 扫描/订阅 outbox,投递到消息队列 | PostgreSQL → MQ |
| `pay-reconcile`(对账) | Java | 账本平衡校验、与 IM 消息对账、差异告警 | PostgreSQL |
| `auth`(身份) | Java(首版并入支付层) | 登录、JWT 签发、JWKS 公开 | PostgreSQL |

> 首版 Java 侧以**一个 Spring Boot 模块化单体**交付(包级别隔离 account/transfer/redpacket/outbox/reconcile),避免过早微服务化带来的分布式事务。资金相关表在同一个 PostgreSQL 库内,可以用本地 ACID 事务完成"扣款 + 记账 + 写 outbox"。

### 2.3 架构图

```mermaid
flowchart LR
    subgraph Client[客户端]
        APP[App / Web]
    end

    subgraph IM[IM 实时层 - Rust]
        GW[gateway<br/>WebSocket 接入]
        CORE[im-core<br/>消息/会话]
        PRES[presence<br/>在线状态]
    end

    subgraph PAY[支付层 - Java 21 / Spring Boot 3]
        API[pay-api<br/>REST + gRPC]
        ACC[account<br/>复式账本]
        TR[transfer]
        RP[redpacket]
        OB[outbox-relay]
        RC[reconcile]
    end

    subgraph Infra[基础设施]
        PG[(PostgreSQL<br/>账本 + 消息元数据)]
        RD[(Redis<br/>在线状态/红包库存)]
        MQ[[NATS JetStream<br/>事件总线]]
    end

    APP -- WebSocket --> GW
    APP -- HTTPS REST --> API
    GW --> CORE
    CORE --> PRES
    CORE --> PG
    PRES --> RD
    CORE -- gRPC: 校验支付单状态 --> API
    API --> ACC
    API --> TR
    API --> RP
    TR --> PG
    RP --> PG
    RP --> RD
    ACC --> PG
    PG -- outbox 表 --> OB
    OB -- 发布 pay.events.* --> MQ
    MQ -- 订阅 --> CORE
    CORE -- 推送 --> GW
    RC --> PG
    RC -. 对账查询 .-> CORE
```

## 3. 模块间通信方式与选型

### 3.1 总览

| 通道 | 方向 | 选型 | 用途 |
|---|---|---|---|
| 客户端 ↔ gateway | 双向 | WebSocket(二进制 Protobuf 帧) | 实时消息、事件推送 |
| 客户端 → 支付层 | 请求/响应 | HTTPS REST(JSON) | 转账、发红包、抢红包、查余额 |
| im-core → 支付层 | 同步 | gRPC(Protobuf) | 校验支付单、查询资金状态 |
| 支付层 → im-core | 异步 | NATS JetStream | 资金事件 → 触发消息卡片 |
| 支付层内部 | 进程内 | 方法调用 + 本地事务 | 模块化单体 |

### 3.2 gRPC vs 消息队列:分工原则

- **同步且需要即时答案**(如"这张红包卡片对应的红包是否有效")用 **gRPC**。
- **需要可靠投递、允许延迟、可重放**(资金事件 → 消息)用 **消息队列**。
- **资金写操作不经 IM 层**:客户端直连支付层 REST,避免多一跳转发扩大攻击面;IM 层不持有资金写权限。

**gRPC 理由**
- 跨 Rust(tonic)/Java(grpc-java)均有成熟实现,Protobuf 契约放在 `proto/` 下作为单一事实来源。
- 相比 REST/JSON:强类型、二进制、HTTP/2 多路复用,内部调用延迟更低。
- 取舍:调试不如 REST 直观(用 `grpcurl` 弥补);浏览器不能直连(本设计无此需求)。

**消息队列选型:NATS JetStream(首选),Kafka 作为大规模备选**

| 维度 | NATS JetStream | Kafka | RabbitMQ |
|---|---|---|---|
| 单机部署成本 | 单二进制,~几十 MB 内存 | 需 KRaft,内存占用高 | 中等 |
| 持久化与 at-least-once | 支持,ack/重投 | 强 | 支持 |
| 顺序性 | 按 subject/stream 保序 | 分区内保序 | 队列内保序 |
| 吞吐上限 | 十万级/s,够用 | 百万级/s | 万级/s |
| 重放 | 支持(按序号/时间) | 强 | 弱 |
| Rust/Java 客户端 | async-nats / jnats,成熟 | 成熟 | 成熟 |

选择理由:目标是"单机 docker-compose 可运行"的开源项目,NATS 运维负担最小,且 JetStream 提供持久化、ack、去重(`Nats-Msg-Id`),足以承载 outbox 投递。取舍:生态与工具链不如 Kafka;当单集群事件量超过十万级/s 或需长期审计重放时,通过抽象 `EventBus` 接口替换为 Kafka(outbox 表与事件契约不变)。

> 不选 Kafka 为默认:对单机体验过重。不选 RabbitMQ:重放与流式消费能力弱,且与 NATS 相比无明显优势。

### 3.3 事件契约

- 主题:`pay.events.transfer.completed`、`pay.events.redpacket.created`、`pay.events.redpacket.claimed`、`pay.events.redpacket.expired`、`pay.events.transfer.failed`。
- 事件体:Protobuf,包含 `event_id`(UUIDv7,全局唯一)、`aggregate_id`、`aggregate_version`、`occurred_at`、业务载荷。
- 去重:发布端设置 `Nats-Msg-Id = event_id`;消费端按 `event_id` 做幂等表去重(见 §6)。

## 4. 数据存储选型

### 4.1 总表

| 数据 | 存储 | 理由 | 取舍 |
|---|---|---|---|
| 账本(账户、分录、转账单、红包) | **PostgreSQL** | ACID、行锁、`SERIALIZABLE`/`SELECT FOR UPDATE`、成熟的备份与复制 | 单库写吞吐有上限(见 NFR),水平扩展需按账户分片 |
| Outbox / Inbox | **PostgreSQL**(与账本同库) | 与资金变更同一本地事务,是一致性的前提 | 增加写放大;需定期归档 |
| 消息(历史、会话) | **PostgreSQL**(首版)按月分区,大规模换 **ScyllaDB/Cassandra** | 首版减少组件;消息按 `(conversation_id, seq)` 读写,模型简单,可无痛迁移 | PG 在百亿级消息后分区与归档成本高 |
| 在线状态、路由 | **Redis** | 内存读写、TTL 天然适配心跳过期、Pub/Sub 可做跨节点路由 | 数据丢失可接受(客户端重连自愈);不作为事实来源 |
| 红包库存/预分配 | **Redis**(预拆包 list)+ PG 落账 | 抢红包是高并发热点,`LPOP` 原子且快 | Redis 与 PG 需一致性保护,见 §4.4 |
| 会话序号(seq) | **Redis `INCR`** 兜底落库,或 PG 序列 | 每会话单调递增,用于消息排序与补洞 | Redis 丢失后需从 PG 的 max(seq) 恢复 |
| 大文件/图片 | 对象存储(MinIO/S3),首版不做 | 超出范围 | — |

### 4.2 账本:为什么用 PostgreSQL + 复式记账

- **复式记账**:每笔资金变动写至少两条分录(借/贷),同一 `txn_id` 下借贷总和为 0。余额由分录可重建,对账有依据。
- **不使用 Redis/MongoDB 存账本**:Redis 持久化语义弱;MongoDB 多文档事务可用但生态与审计工具逊于关系库。
- **金额类型**:`BIGINT` 存"分"(最小货币单位),Java 侧用 `long`/`Money` 值对象,禁止 `double`。
- **余额更新**:`UPDATE account SET balance = balance - :amt WHERE id = :id AND balance >= :amt`,单语句原子校验,配合 `version` 乐观锁。热点账户(如平台手续费户)采用"分段余额"或异步汇总。

核心表(示意):

```text
account(id, user_id, currency, balance, frozen, version, created_at)
ledger_entry(id, txn_id, account_id, direction, amount, balance_after, created_at)   -- 只追加
transfer(id, idempotency_key UNIQUE, from_acc, to_acc, amount, status, created_at)
red_packet(id, sender_acc, total_amount, count, kind, status, expire_at)
red_packet_claim(red_packet_id, user_id, amount, UNIQUE(red_packet_id, user_id))
outbox(id, aggregate_type, aggregate_id, event_type, payload, created_at, published_at)
inbox(event_id PRIMARY KEY, consumer, processed_at)
```

### 4.3 消息存储

- 表键:`(conversation_id, seq)`,`seq` 会话内严格递增,客户端以此检测缺口并拉取补齐。
- 消息体类型:`text` / `image` / `transfer_card` / `redpacket_card`。支付类消息只保存**引用**(`payment_ref`)和展示快照,**金额与状态的事实来源始终是支付层**。
- 离线消息:用户上线后按 `last_seq` 拉取,不依赖推送可靠性。

### 4.4 红包库存一致性

1. 发红包:支付层在 PG 事务内冻结发送方余额、写 `red_packet`、写 outbox;事务提交后将预拆好的金额数组(二倍均值随机法)写入 Redis list。
2. 抢红包:Lua 脚本原子完成"检查是否已抢 + `LPOP` + 记录 claim"→ 异步落 PG(`red_packet_claim` 唯一约束兜底)→ 入账。
3. Redis 丢失:以 PG 中 `red_packet` 与已落库 claim 重建剩余金额数组;已记录但未落账的 claim 以 Redis AOF + 补偿任务恢复。
4. 过期:定时任务按 `expire_at` 退回剩余金额(同样走 outbox)。

取舍:引入 Redis 提升抢红包并发,但带来双写一致性问题,故 **PG 的唯一约束与分录是最终裁判**,Redis 仅作加速层。

## 5. 核心难点:消息与资金的一致性

### 5.1 问题

转账成功后需要在聊天中出现一张"转账卡片"。两个系统(PG 账本、IM 消息)无法放进同一事务:

- 先扣款后发消息:发消息前崩溃 → 钱已动,聊天无卡片。
- 先发消息后扣款:扣款失败 → 卡片存在但钱没动,用户被误导。
- 直接双写 + 重试:仍有"提交成功但响应丢失"的窗口。

### 5.2 方案:Transactional Outbox + 幂等消费

**原则:资金事实为准,消息是资金事实的派生。**

```mermaid
sequenceDiagram
    autonumber
    participant C as 客户端
    participant P as 支付层 (Java)
    participant DB as PostgreSQL
    participant R as outbox-relay
    participant Q as NATS JetStream
    participant I as im-core (Rust)
    participant G as gateway

    C->>P: POST /transfers (Idempotency-Key)
    P->>DB: BEGIN
    P->>DB: 校验幂等键 / 扣款 / 入账 / 写分录
    P->>DB: INSERT outbox(transfer.completed)
    P->>DB: COMMIT
    P-->>C: 200 transfer_id (资金已确定)
    R->>DB: 拉取未发布 outbox (FOR UPDATE SKIP LOCKED)
    R->>Q: publish (Nats-Msg-Id = event_id)
    Q-->>R: ack
    R->>DB: 标记 published_at
    Q->>I: 投递 transfer.completed
    I->>I: inbox 去重 (event_id)
    I->>DB: 写入 transfer_card 消息(分配 seq)
    I->>I: 同事务写 inbox
    I->>G: 推送给在线用户
    G-->>C: 转账卡片
    I-->>Q: ack
```

### 5.3 关键保证

| 故障点 | 结果 | 机制 |
|---|---|---|
| 支付事务提交前崩溃 | 钱未动,无消息 | 本地事务回滚 |
| 提交后、relay 发布前崩溃 | 钱已动,消息稍后发出 | outbox 行已持久化,relay 重启继续扫描 |
| relay 发布成功但未标记 | 事件重复发布 | JetStream `Nats-Msg-Id` 去重窗口 + 消费端 inbox 去重 |
| im-core 处理中崩溃 | 事件重投 | 未 ack;inbox 主键保证只生效一次 |
| NATS 不可用 | 消息延迟,资金不受影响 | outbox 累积,恢复后追赶 |
| 客户端重复提交 | 只转一次 | `Idempotency-Key` 唯一约束,返回首次结果 |
| 推送丢失 | 客户端上线后补齐 | 按 `seq` 拉取离线消息 |

结论:**至少一次投递 + 消费端幂等 = 效果上恰好一次**。

### 5.4 Outbox 实现要点

- **写入**:outbox 与业务表同事务写入;`event_id` 使用 UUIDv7(时间有序)。
- **投递方式**:首版使用轮询(`SELECT ... WHERE published_at IS NULL ORDER BY id LIMIT n FOR UPDATE SKIP LOCKED`,间隔 50~100ms),多个 relay 实例可并行。后续可换 Debezium/逻辑复制降低延迟与库压力。
- **顺序**:同一聚合(同一转账/红包)事件需保序。按 `aggregate_id` 哈希到固定 relay 分片,并携带 `aggregate_version`,消费端遇到乱序事件按版本拒绝或缓存。
- **清理**:已发布超过 N 天的 outbox 归档/删除,避免表膨胀。
- **监控**:`now() - min(created_at) WHERE published_at IS NULL` 作为积压延迟指标,超阈值告警。

### 5.5 资金侧状态机与补偿

转账采用显式状态机,避免依赖消息层的结果:

```text
INIT → PROCESSING → SUCCESS
              └──→ FAILED(余额不足/风控拒绝,同事务内回滚,无需补偿)
```

- 内部转账在**一个本地事务内**完成,不存在"悬挂的中间状态"。
- 红包状态:`CREATED → (CLAIMING) → FINISHED | EXPIRED`;发送冻结与过期退款都是独立事务 + outbox 事件。
- **消息不参与资金决策**:消息发送失败不回滚资金。需要撤回时走"冲正"转账(反向分录),不修改历史分录。
- 未来接入外部通道(提现)时,采用 **Saga**(预占 → 调用通道 → 确认/冲正),同样以 outbox 驱动。

### 5.6 对账(兜底)

- **账内**:每日/每小时校验 `SUM(ledger_entry)` 借贷平衡、`account.balance` 与分录累计一致。
- **账消**:支付层 outbox 中已完成的支付事件与 im-core 中的卡片消息按 `event_id` 比对,发现缺失则重放事件。
- 差异只告警与自动重放事件,**不自动改账**;修正必须通过人工冲正分录。

### 5.7 取舍说明

| 备选方案 | 不采用的理由 |
|---|---|
| 2PC/XA 跨库事务 | 性能差、阻塞、MQ 与 IM 存储多不支持 |
| 先发消息后扣款(TCC 变体) | 用户可见卡片先于资金,故障时误导用户 |
| 直接双写 + 重试 | 存在不可恢复的不一致窗口 |
| Kafka 事务 | 只解决 Kafka 内部原子性,不能覆盖 PG 账本 |
| CDC(Debezium)首版即上 | 单机部署多出 Kafka Connect 等组件;作为后续优化 |

## 6. 幂等与可靠性规范

1. **请求幂等**:所有写接口要求 `Idempotency-Key`,服务端以 `(user_id, key)` 唯一约束保存首次结果,重复请求返回相同响应。
2. **事件幂等**:消费者维护 `inbox(event_id)`,与业务写入同一事务。
3. **IM 消息幂等**:客户端发消息带 `client_msg_id`,服务端 `(conversation_id, client_msg_id)` 唯一,重发不产生重复消息。
4. **重试策略**:指数退避 + 抖动;超过阈值进入死信主题,告警人工处理。
5. **时钟**:不依赖业务服务器时钟排序,使用 `seq` 与 `aggregate_version`。

## 7. 安全要点

- 登录颁发 JWT(短期)+ refresh token;gateway 与 pay-api 通过 JWKS 校验,避免共享密钥。
- 支付操作要求二次校验(支付密码/生物识别回调,首版实现为支付密码哈希校验 + 失败次数锁定)。
- 服务间 gRPC 使用 mTLS(compose 中可选开关)。
- 金额、收款人均服务端重新校验;日志不得输出完整金额以外的敏感信息(密码、令牌)。
- 限流:转账/抢红包按用户与 IP 限流;红包按金额与个数上限校验。

## 8. 部署拓扑(单机 docker-compose)

### 8.1 拓扑图

```mermaid
flowchart TB
    subgraph Host[单机 Docker 主机]
        NG[nginx :80/:443<br/>反向代理 + TLS]
        subgraph app[应用容器]
            GW[gateway + im-core<br/>Rust :8080 ws, :9090 grpc]
            PAY[pay-app<br/>Spring Boot :8081 rest, :9091 grpc]
            RL[pay-outbox-relay<br/>可与 pay-app 同进程]
        end
        subgraph data[数据容器]
            PG[(postgres:16 :5432)]
            RD[(redis:7 :6379)]
            NA[[nats:2 -js :4222]]
        end
        subgraph obs[可观测性 - 可选 profile]
            PR[prometheus]
            GR[grafana]
        end
    end
    U[用户] --> NG
    NG -- /ws --> GW
    NG -- /api/pay --> PAY
    GW --- PG
    GW --- RD
    GW --- NA
    PAY --- PG
    PAY --- RD
    PAY --- NA
    RL --- PG
    RL --- NA
    PR -.采集.-> GW
    PR -.采集.-> PAY
    GR -.读取.-> PR
```

### 8.2 compose 设计(示意,非最终文件)

```yaml
services:
  postgres:
    image: postgres:16
    environment: { POSTGRES_PASSWORD: ${PG_PASSWORD} }
    volumes: [pgdata:/var/lib/postgresql/data]
    command: ["postgres", "-c", "wal_level=logical", "-c", "synchronous_commit=on"]
    healthcheck: { test: ["CMD-SHELL", "pg_isready -U postgres"] }
  redis:
    image: redis:7
    command: ["redis-server", "--appendonly", "yes"]
    volumes: [redisdata:/data]
  nats:
    image: nats:2
    command: ["-js", "-sd", "/data"]
    volumes: [natsdata:/data]
  im:
    build: ./im            # Rust,多阶段构建
    depends_on: { postgres: {condition: service_healthy}, redis: {condition: service_started}, nats: {condition: service_started} }
    ports: ["8080:8080"]
  pay:
    build: ./pay           # Java 21,Spring Boot 3
    depends_on: { postgres: {condition: service_healthy}, nats: {condition: service_started} }
    ports: ["8081:8081"]
  nginx:
    image: nginx:1.27
    ports: ["80:80"]
    depends_on: [im, pay]
  # profiles: [observability] -> prometheus, grafana
volumes: { pgdata: {}, redisdata: {}, natsdata: {} }
```

要点:
- `postgres` 开启 `synchronous_commit=on`(资金不可异步提交),`wal_level=logical` 为后续 CDC 预留。
- Redis 开 AOF(`appendonly yes`),仅作加速层,丢失可重建。
- 数据库迁移:支付层使用 Flyway,IM 层使用 `sqlx migrate`;两者使用**不同 schema**(`pay` / `im`),运行于同一个 PG 实例,权限隔离:IM 账号无权访问 `pay` schema(只能通过 gRPC 取数)。
- 生产形态:PG 主从 + 自动故障转移(Patroni)、Redis Sentinel/Cluster、NATS 三节点集群、gateway 水平扩展(Redis 路由表)。compose 方案是该形态的缩小版,模块边界不变。

### 8.3 扩展路径

| 瓶颈 | 扩展手段 |
|---|---|
| 连接数 | gateway 无状态水平扩展,用户→节点映射存 Redis,跨节点消息经 NATS 转发 |
| 消息写入 | 消息库按 `conversation_id` 分片,或迁移到 ScyllaDB |
| 账本写入 | 按 `account_id` 分库;跨分片转账改为 Saga/TCC |
| 事件吞吐 | NATS 集群,或替换 Kafka |

## 9. 关键非功能指标(NFR)

> 参考硬件:单机 8 vCPU / 16 GB 内存 / NVMe SSD,所有组件同机部署。以下为**设计目标**,需在实现后用压测验证并回填实测值。

| 指标 | 目标 | 依据与说明 |
|---|---|---|
| 单机长连接数 | **≥ 10 万**(gateway 单实例);压测目标 20 万 | Rust + tokio,每连接约 10~30 KB 内存(含缓冲);10 万连接约 1~3 GB。需调 `ulimit -n`、`somaxconn` |
| 心跳 | 客户端 30s,服务端 90s 超时判离线 | 平衡电量、NAT 保活与状态及时性 |
| 单聊消息端到端延迟(同机房,在线) | P50 < 30 ms,P99 < 150 ms | 路径:gateway → im-core → 落库 → 推送;落库与推送可并行(先推后落需保证 seq 已分配) |
| 消息吞吐(单机) | ≥ 2 万条/s 持久化写入 | PG 批量写入(组提交)、按会话分区 |
| 消息可靠性 | 已确认消息不丢;推送至少一次,客户端按 seq 去重 | |
| 内部转账 TPS(单机,单 PG) | **≥ 1000 TPS**(持续),峰值 2000 | 每笔含 2 分录 + 2 余额更新 + 1 outbox,约 5~6 次写;PG 单机在 `synchronous_commit=on` 下可达此量级;热点账户限制为主要瓶颈 |
| 转账接口延迟 | P50 < 30 ms,P99 < 200 ms | 单本地事务 |
| 抢红包并发 | 单红包 ≥ 5000 次/s 请求,有效抢占 ≤ 红包个数 | Redis Lua 原子;PG 落账异步,可削峰 |
| 资金事件→聊天卡片延迟 | P99 < 1 s(正常),积压恢复后追赶 | outbox 轮询 50~100ms + NATS + 入库 |
| 资金正确性 | 借贷恒平衡;零重复扣款;对账差异为 0 | 对账任务每小时,发现差异即告警 |
| 可用性(单机形态) | 目标 99.9%;RPO = 0(账本),RTO < 5 分钟 | RPO=0 依赖 PG 同步提交与持久化卷;单机无高可用,见 §8.2 生产形态 |
| 在线状态一致性 | 最终一致,收敛 < 5 s(心跳超时除外) | Redis TTL |

### 9.1 压测与验证计划

1. 连接压测:自研 Rust 客户端模拟 10~20 万 idle 连接 + 1% 活跃。
2. 消息压测:单聊/群聊(500 人)混合,观测延迟分位与 PG 写入。
3. 转账压测:随机账户对 + 热点账户场景,校验最终借贷平衡与余额守恒。
4. 红包压测:1 个红包 / 1000 并发抢,验证不超发、不重复。
5. **混沌测试**:在转账提交后随机 kill relay / im-core / NATS,验证"资金已动则卡片必达且仅一张"。

## 10. 目录规划(供后续实现参考)

```text
pay-im/
├── docs/architecture.md        # 本文档
├── proto/                      # gRPC / 事件 Protobuf 契约(唯一事实来源)
├── im/                         # Rust workspace: gateway, im-core, presence
├── pay/                        # Java 21 Spring Boot 3 模块化单体
├── deploy/                     # docker-compose.yml, nginx, prometheus 配置
└── tests/                      # 端到端与混沌测试
```

## 11. 风险与待决事项

| 项 | 风险/问题 | 初步倾向 |
|---|---|---|
| 消息库首版用 PG | 数据量大后需迁移 | 通过 `MessageStore` trait 隔离,后期换 Scylla |
| 热点账户(平台户、红包冻结池) | 单行锁竞争限制 TPS | 分段余额 + 异步汇总 |
| outbox 轮询延迟与库压力 | 高 TPS 下扫描成本上升 | 后期换 Debezium/逻辑复制 |
| 资金合规(牌照、实名、反洗钱) | 开源项目不含真实通道 | 文档声明:仅为技术参考,接入真实资金需自行合规 |
| 多端同步与已读 | 复杂度较高 | 首版以 `seq` + 每端游标实现 |
| 红包 Redis 与 PG 双写 | 极端故障下库存重建 | PG 唯一约束与分录为最终裁判,见 §4.4 |

## 12. 决策记录摘要

| 编号 | 决策 | 主要理由 | 主要代价 |
|---|---|---|---|
| D1 | IM 用 Rust、支付用 Java | 各取所长:并发连接 vs 金融生态与事务工具 | 双语言栈,契约需严格管理 |
| D2 | Java 侧模块化单体 | 避免资金分布式事务 | 后期拆分需治理边界 |
| D3 | gRPC 同步 + NATS 异步 | 查询要即时,资金事件要可靠 | 两套通信机制 |
| D4 | NATS JetStream 作事件总线 | 单机轻量、够用 | 大规模需换 Kafka |
| D5 | PG 存账本与 outbox | 本地 ACID 是一致性根基 | 单库写入上限 |
| D6 | Transactional Outbox + 幂等消费 | 无需分布式事务即可保证最终一致 | 消息延迟、需对账兜底 |
| D7 | Redis 仅作加速层 | 在线状态/红包热点 | 需处理丢失重建 |

## 附:im-server 已实现的对外/对内接口(追加说明)

- **消息链路**:`main` 用 `assembly::assemble` 装配 `Gateway` + `CoreDispatcher`(替换原 `NoopDispatcher`),存储由 `IM_STORE=memory|postgres` 选择(postgres 需 `IM_DATABASE_URL`,启动时自动执行 `migrations/`)。链路:WS 帧 → `ImCore`(校验、去重、seq、落库)→ 在线直推 / 离线留存 → `SendMsgAck`。
- **红包/转账**:配置 `IM_PAY_BASE_URL` + `IM_PAY_INTERNAL_KEY` 后,`HttpPayVerifier` 在落库前调用 pay-service `POST /internal/v1/orders/{no}/bind` 校验并绑定支付单;未配置则红包/转账消息一律拒绝。契约见 [internal-api.md](internal-api.md)。
- **用户接口(JWT,`Authorization: Bearer`)**:`POST|GET /v1/friends`、`POST /v1/groups`、`GET /v1/groups/{id}`、`POST /v1/groups/{id}/members`、`DELETE /v1/groups/{id}/members/{uid}`、`POST /v1/groups/{id}/join|leave`、`GET /v1/conversations`。好友为直接建立的双向关系(无申请/同意流程);加好友目前不是单聊的前置条件。
- **内部接口(`X-Internal-Key`,`IM_INTERNAL_KEY`,未配置即 403)**:`GET /internal/v1/conversations/{conv_id}/members`,供 pay-service 校验群成员。
