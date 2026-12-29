# 我做了一个带支付的 IM 系统:消息与资金一致性的坑

> 状态:初稿。压测数据尚未采集,见第 10 节占位。文中所有测试名、文件路径均取自 PayIM 仓库,可直接 grep。

PayIM 是我做的一个练手系统:Rust 写的 `im-server`(WebSocket 网关、消息存储、好友与群),Java 写的 `pay-service`(账本、转账、红包、对账),中间用 NATS JetStream 传支付事件。目标场景是微信式的:聊天窗口里发红包、转账,钱动了,会话里要有一条对应的卡片消息。

这类系统的难点不在"发消息"或"记账"各自怎么做,而在两边必须对得上:钱变了,消息最终要到;消息重复到了,会话里不能出现两张卡片;进程在任何一行代码上被杀掉,账都要平。

这篇文章按"设计 → 在真实环境里踩到的坑"组织。设计部分不长,坑的部分占大头,因为设计文档里写得漂亮的东西,有相当一部分是在真实 PostgreSQL 和容器里跑过才发现不成立的。

## 1. 先把边界说清楚

两个服务,两个数据库 schema(同一个 PostgreSQL 实例里 `im` 与 `pay`,生产应该分库),没有分布式事务。一致性靠三件事:

1. 账本本身自洽:复式记账,每张凭证借贷相等,只增不改。
2. 支付侧用 outbox,把"资金变动"和"要发的事件"放进同一个本地事务。
3. IM 侧按业务键幂等消费。传输层(NATS JetStream)只承诺至少一次。

```mermaid
sequenceDiagram
    participant S as pay-service(业务事务)
    participant DB as PostgreSQL
    participant R as OutboxRelay
    participant Q as NATS JetStream
    participant C as im-server 消费端
    participant M as 消息存储

    S->>DB: BEGIN; 记账 + 状态迁移 + INSERT outbox; COMMIT
    R->>DB: 抢租约(CAS locked_until)
    R->>Q: publish(subject, Nats-Msg-Id=event_id)
    Q-->>R: PubAck
    R->>DB: status=PUBLISHED
    Q->>C: 投递(至少一次)
    C->>M: post_system(client_msg_id=业务键)
    C-->>Q: ack(落库成功之后)
```

几个选择值得单独说。

**outbox 写入必须在资金事务里。** `OutboxPayEventPublisher.publish` 标了 `Propagation.MANDATORY`:不在事务内调用直接抛异常。这是故意的,宁可在测试里立刻炸,也不要让某条路径悄悄在事务外写事件。

```java
@Override
@Transactional(propagation = Propagation.MANDATORY)
public void publish(PayEvent event) {
  repo.insert(event, clock.instant());
}
```

**event_id 由业务键确定性派生**(`UUID.nameUUIDFromBytes("transfer.completed:12")`),不用随机 UUID。业务重试再写一次 outbox,`UNIQUE(event_id)` 直接吞掉。

**消费端幂等键不用 event_id,用业务键。** `(msg_type, biz_id, event, actor_uid)` 拼成 `client_msg_id`,走 IM 存储已有的 `(sender_uid=0, client_msg_id)` 唯一约束。去重、分配 seq、落库在一个事务里。这样即使事件被重新生成(event_id 变了),会话里也只有一张卡片。`event_id` 只负责 JetStream 去重窗口(120 秒)内的粗去重。

**ack 在落库之后。** 暂时性错误 `nak` 并指数退避重投,永久错误(载荷非法、无法定位会话)进死信主题再 ack,`max_deliver=10`。

**不追求全局有序。** 每个事件是独立的系统消息,键不同、都保留,带 `aggregate_version` 和 `event_time_ms` 供客户端判断新旧;红包卡片状态以支付侧查询为准。"领完"先于最后一次"领取"到达,是允许的。

这套设计在 H2 加内存队列下写完了,测试全绿。接下来才是正题。

## 2. 坑一:H2 全绿,真实 PostgreSQL 上冻结资金直接失败

### 现象

账本在 PostgreSQL 上有个 `DEFERRABLE INITIALLY DEFERRED` 的约束触发器,在事务提交时检查一张凭证的借贷是否平衡(`V1_1__ledger_triggers.sql`):

```sql
CREATE CONSTRAINT TRIGGER entry_balanced AFTER INSERT ON journal_entry
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION trg_check_balanced();
-- trg_check_balanced: IF d <> c OR n < 2 THEN RAISE EXCEPTION 'journal % unbalanced: ...'
```

把全部 pay-service 测试切到真实 PG 后(`mvn verify -Dspring.profiles.active=it-pg`),第一轮 180 个用例里有失败,报错是:

```
journal N unbalanced: D=0 C=400 n=1
```

### 根因

`LedgerService.freezeToEscrow` / `releaseFromEscrow` 是接口的 `default` 方法,没有 `@Transactional`。两层问题叠加:

- 经 Spring 代理调用时,接口默认方法上没有事务注解,代理不会开事务。
- 默认方法内部调的 `this.transfer(...)` 是自调用,绕过代理,`transfer` 上的 `@Transactional` 同样不生效。

没有外层事务时,每条分录各自一个自动提交事务。第一条借方分录提交时,约束触发器检查到这张凭证只有一条分录,报 unbalanced。

为什么此前没暴露:H2 里没有这个触发器,借贷平衡只由应用层保证;而红包创建、领取、退回自己都开了事务,走的是有外层事务的路径。只有"在事务外直接调用"的路径才会触发,比如对账测试里补退回。

### 修复

在 `LedgerServiceImpl` 里覆盖这两个方法,加 `@Transactional`,再委托给接口默认实现:

```java
@Override
@Transactional
public long freezeToEscrow(String idemKey, String bizType, long bizId,
                           long userAccount, long escrowAccount, long amount) {
  return LedgerService.super.freezeToEscrow(
      idemKey, bizType, bizId, userAccount, escrowAccount, amount);
}
```

### 回归测试

- `pay-service/src/test/java/com/payim/pay/account/LedgerTransactionalContractTest.java`(`everyPublicWriteMethodOfLedgerServiceImplRunsInTransaction`):用反射检查两个方法在实现类里被覆盖,且所有公开写方法都带 `@Transactional`。默认运行,不依赖 PG。
- `pay-service/src/test/java/com/payim/pay/it/RealPostgresTest.java`(`escrowDefaultMethodsRunInsideTransactionWithRealTriggers`):在真实触发器下,不带外层事务直接调用冻结与释放。

### 教训

内存数据库能测业务逻辑,测不出数据库层面的防线。有延迟约束、触发器、行级锁语义的系统,必须有一套跑在真实 PG 上的测试 profile。我们的做法是 `ItPgEnvironmentPostProcessor`:`it-pg` profile 下每个 Spring 上下文建一个独立 schema,由 Flyway 建表,原有测试一行不改就能切过去。另外,契约测试(上面第一个)是个便宜的补充:一旦哪天又有人加了不带注解的默认方法,默认的 H2 构建也会红。

## 3. 坑二:@Transactional 自调用,过期退款没有事务

### 现象

这个坑没有等到真实环境,是接入 outbox 时(提交 512c410)发现并修掉的,`docs/consistency.md` §5 里留有记录。`TransferService.refundExpired` 原本是在循环里直接调本类的 `refund(...)`。`refund` 上有 `@Transactional`,但这是类内自调用,代理被绕开,等于没有事务。

后果有两层:

1. 退款记账和写 outbox 不在同一事务。outbox 发布器是 `MANDATORY`,在无事务时会直接抛异常;如果没有这层强制检查,就会变成"钱退了、事件没写"。
2. 一批待退款转账共用一个调用链,一笔失败不应影响其他笔,没有逐笔事务就做不到。

### 根因

Spring 的 `@Transactional` 靠代理织入,同一个对象内部的方法调用不经过代理。这是老问题,但在"这个类同时被定时任务和 HTTP 调用"的情况下很容易忘。

### 修复

注入一个 `TransactionTemplate`,逐笔显式开事务:

```java
for (long id : ids) {
  try {
    if (tx != null) {
      tx.executeWithoutResult(st -> refund(id, 0, RefundReason.EXPIRED));
    } else {
      refund(id, 0, RefundReason.EXPIRED);
    }
    n++;
  } catch (TransferException ignored) {
    // 被并发确认/退回抢先,跳过
  }
}
```

### 回归测试

`pay-service/src/test/java/com/payim/pay/transfer/TransferExpiryTest.java`(`expiredTransferCannotBeConfirmedButIsRefunded`)。这是一个 `@SpringBootTest`,里面装配的是真实的 `OutboxPayEventPublisher`,所以如果 `refundExpired` 又退化成无事务,`MANDATORY` 会让它直接抛异常。需要承认的是,这是间接覆盖:没有一个专门断言"退款与事件同事务"的转账用例,红包侧有(`JdbcRedPacketTransactionTest#expiryRefundAndEventAreAtomic`)。

## 4. 坑三:转账过期退款没人调用,钱永远退不回来

### 现象

端到端补充场景里验证"转账过期退回"时发现:待确认的转账过期后,收款人确实不能再确认了,但钱一直躺在托管户里,发送者余额没回来。

### 根因

`TransferService.refundExpired` 写好了,单元测试直接调它也通过,但**生产代码里没有任何调用方**。红包有 `RedPacketExpiryJob`,转账没有对应物。测试绿,是因为测试自己去调了这个方法。

这类 bug 的特点:每一层单元测试都对,缺的是"谁来触发"。只有跑完整环境、把时间推过过期点、观察资金最终去向,才会发现。

### 修复

新增 `TransferExpiryJob`(`@Scheduled`,默认 30 秒一轮,每批 100 笔,有积压就连续跑),并提供内部触发接口 `POST /internal/v1/expire/run`(需 `X-Internal-Key`,红包与转账都处理),方便运维和 e2e 手动触发。

### 回归测试

- `pay-service/src/test/java/com/payim/pay/api/ExpiryApiTest.java`(`manualTriggerRefundsExpiredTransferAndRedPacketAndNeedsInternalKey`):把转账和红包的 `expire_at` 改到过去,无密钥/错密钥返回 403,带密钥触发后转账 `REFUNDED`、红包 `EXPIRED`。
- `e2e/src/scenarios.rs` 场景 4:真实容器里改 `expire_at`,触发后核对资金退回、托管清零、对账 CLEAN、双方收到 REFUNDED 事件。

### 没验证的

联调里没有等真实 TTL 到期,也没观察到定时任务先于手动触发执行,定时任务本身只有单元测试和 30 秒周期配置。

## 5. 坑四:双方同时加好友,PostgreSQL 死锁

### 现象

im-server 切到 PG 存储后,`add_friend` 在"A 加 B 与 B 加 A 同时发生"时偶发返回错误,PostgreSQL 报 `deadlock detected`。内存实现下没有这个问题,因为内存实现一把锁全包。

### 根因

好友关系双向存两行:`(a,b)` 和 `(b,a)`。原实现在一个事务里按"自己 → 对方、对方 → 自己"的顺序插入。两个方向的请求同时到达,事务 1 先插 `(a,b)`,事务 2 先插 `(b,a)`,然后各自去插对方已经持有唯一索引锁的那一行,互相等待。

```mermaid
sequenceDiagram
    participant T1 as 事务1: A 加 B
    participant T2 as 事务2: B 加 A
    T1->>T1: INSERT (a,b) 持有锁
    T2->>T2: INSERT (b,a) 持有锁
    T1->>T2: INSERT (b,a) 等待 T2
    T2->>T1: INSERT (a,b) 等待 T1
    Note over T1,T2: PostgreSQL 检测到死锁,回滚其一
```

### 修复

加锁顺序固定:两行始终按小 uid 在前写入。后到者只会在第一行排队,不会形成环。同时把返回值定义为"本次调用是否新建了关系"(任一行实际插入即为 true)。

```rust
let (lo, hi) = (a.min(b), a.max(b));
for (x, y) in [(lo, hi), (hi, lo)] {
    let r = sqlx::query(
        "INSERT INTO im.friend (uid, friend_uid, created_at_ms) VALUES ($1, $2, $3) \
         ON CONFLICT DO NOTHING",
    )
    .bind(x as i64).bind(y as i64).bind(now_ms)
    .execute(&mut *tx).await?;
    new |= r.rows_affected() > 0;
}
```

### 回归测试

`im-server/tests/pg_store.rs::group_members_and_social_tables`:里面有 20 轮,每轮 8 个并发调用,方向交错(偶数的 A→B,奇数的 B→A),要求没有一个调用失败,且恰好一个调用返回 true。需要设置 `IM_TEST_PG_URL` 才会在真实 PG 上跑,未设置时该文件的用例跳过。

注意这个测试不是确定性复现,死锁是概率事件,靠 20 轮 × 8 并发提高命中率。修复前它能不能稳定红,我没有专门做"回滚修复看是否变红"的验证,文档里也没有记录。这是一个事实,不是借口,下一步值得补上。

## 6. 坑五:kill -9 打断创建红包,幂等重放是否安全

这一节和前面不同:这次**没有发现缺陷**,但它是"设计上防住了什么"的最好例子,所以放进来。

### 风险

创建红包要做三件事:占幂等键(插红包行与槽位)、冻结资金(发送者到托管户)、把状态从 `CREATED` 改为 `OPEN`。进程在这三步之间任何位置被 `kill -9`,客户端都收不到响应,只能用同一幂等键重试。需要保证:

- 不会多建红包,不会多扣款。
- 不会留下半截红包(只有行、没扣款,或者扣了款、红包没开)。
- 重放之后红包是可以领取的,即使 Redis 里的库存没来得及加载。

### 设计怎么防

`RedPacketService.create` 里,占键、冻结、`markOpen` 都在 `tx.run(...)`(生产装配为 `TransactionTemplate`)一个事务内;Redis 库存在**事务提交之后**才写(`stock.loadIfAbsent`)。所以事务中途被杀,PostgreSQL 回滚,什么都没留下;事务提交后、Redis 加载前被杀,数据库里是完整的 `OPEN` 红包,Redis 缺库存,而领取路径遇到 `MISSING` 会从数据库重建。两种情况下,用同一个幂等键重放,要么命中已有红包返回,要么重新走完整流程。

```java
Created c = tx.run(() -> {
  long id = repo.nextId();
  var ins = repo.insertCreated(id, idemKey, senderId, conversationId, kind, amounts, ...);
  if (!ins.created()) { /* 幂等重放,同键异体抛 IDEMPOTENCY_CONFLICT */ }
  ledger.freezeToEscrow(id, senderId, totalAmount);
  return new Created(repo.markOpen(id), true);
});
if (c.fresh()) {   // 事务提交后再写 Redis
  stock.loadIfAbsent(c.packet().id(), boxed(amounts), Map.of());
}
```

### 验证

混沌场景 5(`e2e-chaos/src/main.rs::s5`,运行入口 `e2e-chaos/run.sh`):三轮,每轮 50 个并发创建,延时若干毫秒后 `docker kill -s KILL` pay-service。三轮共 145 个请求在 kill 之前没有收到响应。随后用同一批 150 个幂等键全部重放,核对:

- 150 个键对应 150 个红包,无多建无漏建;
- 没有停在非 `OPEN` 状态的红包;槽位数与红包数一致;
- 发送者余额恰好少 150 × 100;托管余额合计一致,没有孤儿冻结,没有无红包对应的 `RP_CREATE` 凭证;
- 全部 150 个红包都能被领取;
- 事件最终全部送达,共 300 条(每包 CLAIMED + FINISHED 各一),恰好一次;对账 CLEAN。

### 这个验证的限度

kill 的时机靠延时,不能保证落在事务的某条确切语句上。145 个被打断的请求里,有多少恰好在事务中间,无法区分。所以这个结果的含义是"大量并发加三轮重复,没发现问题",不是"所有崩溃点都被覆盖"。另外只对"创建红包"一个写路径做了 kill -9,领取、转账、过期退回途中被杀都没有逐一注入。

## 7. 坑六:im-server 死等 NATS,SIGTERM 退不出来

### 现象

混沌场景 7C:NATS 宕机时给 im-server 发 SIGTERM。WebSocket 已按 1001 关闭,日志里有 `shutdown signal received`,但进程不退。`docker stop -t 30` 等满 30 秒,被 SIGKILL,退出码 137。默认 `docker stop` 只给 10 秒,等于每次发布都会被强杀。

### 根因

`nats_consumer.rs` 的会话在连接成功之后的建流、建消费者步骤,以及取消时的 `client.flush()`,都不响应取消。NATS 断线时 async-nats 的这些请求一直等重连。而取消信号只在最外层的 `select!` 里处理,会话本身卡住时没人能把它打断。

### 修复

两处限时:`flush` 限 1 秒;`run` 收到取消后给会话 3 秒收尾,超时放弃。未 ack 的消息由 JetStream 重投,消费端幂等,所以放弃是安全的。

```rust
_ = cancel.cancelled() => {
    match tokio::time::timeout(SHUTDOWN_GRACE, &mut sess).await {  // SHUTDOWN_GRACE = 3s
        Ok(r) => r,
        Err(_) => { tracing::warn!("... abandoning"); return; }
    }
}
// session 内:
let _ = tokio::time::timeout(Duration::from_secs(1), client.flush()).await;
```

### 回归测试

`im-server/tests/nats_consumer.rs::shutdown_does_not_hang_when_nats_is_unresponsive`。不依赖 Docker 和 nats-server:起一个假服务端,只回 INFO 和 PONG,不回答任何 JetStream 请求,要求关闭在 4 秒内完成。修复后容器里场景 7C 约 5 秒正常退出,退出码 0。

### 取舍

这类"外部依赖不可用时能否优雅退出"的问题,靠白盒读代码很难发现,靠 `kill` 场景一下就出来。补充一点:默认 5 秒的 `IM_SHUTDOWN_SPREAD_MS` 打散窗口加 3 秒 NATS 宽限,在 `docker stop` 默认 10 秒内勉强够用。连接数很多或处理慢时,需要调大 `stop_grace_period`。这一点只测了 5 个 WebSocket 连接,没有大规模验证。

## 8. 坑七:空的 JWT 密钥被当成有效密钥

### 现象

混沌场景 6 预研时发现:环境变量写成 `IM_JWT_DEV_HS256_SECRET: ""`(比如想在配置模板里"清空"它),`main.rs` 里 `if let Ok(secret) = env::var(...)` 照样注册一把空密钥。任何人用空字符串签名都能得到被接受的令牌,并且与正式配置的公钥并存。pay-service 对空值做了 `isBlank` 拒绝,两个服务对同一配置的处理不一致。

### 根因

`Ok("")` 是 `Ok`。环境变量"存在但为空"与"不存在"被混为一谈。

### 修复

在 `JwtVerifier::add_dev_hs256` 里直接忽略空密钥。只配了空密钥时,`is_empty()` 为真,`main` 会按"没有任何 JWT 密钥"启动失败,而不是带着一个等于没有鉴权的验证器上线。

```rust
pub fn add_dev_hs256(&mut self, secret: &[u8]) {
    if secret.is_empty() { return; }
    self.keys.push(KeyEntry { kid: None, alg: Algorithm::HS256,
                              key: DecodingKey::from_secret(secret) });
}
```

### 回归测试

`im-server/src/gateway/auth.rs` 中的 `gateway::auth::tests::empty_hs256_secret_is_ignored`:注册空密钥后验证器为空,用空密钥签的 HS256 令牌被拒。混沌场景 6 的"空 HS256 开发密钥"三项在容器里再验证一遍。同一场景还验证了 ES256/RS256 公钥模式下 `alg=none`、公钥当 HS256 密钥签名(算法混淆)、过期、篡改 payload、aud 互换均被拒。

### 教训

安全配置的默认值应当失败而不是放行。凡是"可选的密钥/开关",都要问一句:空串、空白、`"0"` 会怎么处理?

## 9. 其他几个值得记一笔的真实环境发现

这些不属于"一致性"的核心,但都是只有真实环境才暴露的:

- **pay-service 缺 Redis 客户端。** `pom.xml` 里是裸 `spring-data-redis`,没有 Lettuce 和自动配置,`payim.redpacket.stock=redis` 启动报缺 `StringRedisTemplate`。单元测试用假库存,没暴露。改成 `spring-boot-starter-data-redis`。
- **换了 starter 之后 `/actuator/health` 变成 DOWN。** 自动注册了 Redis 健康检查,默认配置下用的是内存库存。默认关闭,生产配置打开。回归:`HealthEndpointTest`。
- **PG 宕机时请求最多挂 30 秒。** Hikari 默认 `connection-timeout` 30 秒,调用方无法区分失败与未知。改为 5 秒(`PAY_DB_CONNECTION_TIMEOUT_MS`),回归:`pay-service/src/test/java/com/payim/pay/DataSourceTimeoutTest.java`。
- **两个服务共用一个库时 Flyway 拒绝迁移。** im-server 的 sqlx 先在 `public` 建了 `_sqlx_migrations`,Flyway 发现 `public` 非空且无历史表。pay-service 独占 `pay` schema 解决。
- **设计稿与迁移不一致。** 以 `docs/ledger-schema.sql` 整体在 PG16 上执行并与 Flyway 结果比对,发现迁移里缺转账状态机触发器(补 `V22__transfer_triggers.sql`)、`red_packet.conversation_id` 类型不一致、`recon_batch` 缺列。
- **Redis 键与数据库重置不同步。** 库存键 `rp:{id}:*` TTL 2 天,红包 id 来自数据库序列。数据库重置而 Redis 不清,新旧红包 id 撞键,表现为抢不到、领取者为空。测试开始前清 `rp:*`,运维上要一起清。

## 10. 压测数据(任务 3.2)

> 环境:笔记本上的 Colima 虚拟机,4 vCPU / 6 GB,压测客户端与全部服务共用这台虚拟机;每个点只测一次。完整数据与局限见 [docs/performance-report.md](../performance-report.md)。下面只列与本文主题(资金一致性)有关的实测。

- **热点账户与乐观锁**:同一个账户并发转出,原实现(读 version → 条件更新 → 失败退避重试)在并发 8/32/128 下只有 431/449/453 TPS,而 PG 只用了约 0.6 核、连接池却几乎全被占着,时间耗在冲突后的退避睡眠上。改为 `SELECT ... FOR UPDATE` 行锁、一次完成后,同条件为 893/980/955 TPS(并发 128 首次运行 556 TPS 并出现 4 个连接池等待超时的 500,重跑 0 错误)。分散账户约 2350~2780 TPS,优化前后基本持平。
- **红包热点**:单个 100 份红包被 500 人以并发 128 抢,20 轮共 1 万次请求,有效领取恰好 2000 次,**超发 0**,约 1490 次请求/s,P99 367 ms。已抢空后的拒绝路径约 3000 次/s。400 个红包并发领取(每个红包的中间户都是热点账户)从 521 次/s 提到 1021 次/s,受益于同一处行锁改动。瓶颈在 pay-service 的 CPU(每次领取都同步查询群成员、验 JWT、走 Redis Lua),没有做到设计目标的 5000 次/s。
- **连接池**:默认 10。热点场景活跃连接接近 10;分散转账时平均只有 4~5 个活跃,不是瓶颈。热点转出并发 128 时出现过请求排队超过 5 s 连接超时(118 个请求在等连接)。
- **一致性没有因为优化而放松**:优化后 e2e 167 项通过,包括日终对账 CLEAN、余额守恒、红包不超发;pay-service 在真实 PostgreSQL 下的账本、转账、并发用例全部通过。
- **没有测**:outbox 中继在压力下的积压清空速度和 `attempts` 分布、NATS 抖动时资金事件到聊天卡片的端到端延迟。这两项仍是空白。

## 11. 验证体系:哪些在跑,覆盖到哪

| 层级 | 内容 | 位置 / 入口 |
|---|---|---|
| 单元与集成(H2、内存) | 默认 `mvn verify`、`cargo test`,无需 Docker | `pay-service/`、`im-server/` |
| 真实 PG | 全部 pay-service 测试切到 PG16,196 用例通过(此前 180 个首轮有失败) | `-Dspring.profiles.active=it-pg`、`RealPostgresTest` |
| 真实 Redis | 1000 人抢 100 个红包,Redis 丢数据后重建 | `RealRedisRedPacketTest#thousandUsersGrabHundredPacketsEndToEnd`、`#redisDataLossMidwayRebuildsFromDatabase` |
| 真实 NATS | 发布、去重、死信、重投 | `NatsEventBusTest`、`im-server/tests/nats_consumer.rs` |
| 端到端 | 全套容器,真实 WebSocket 与 HTTP,167 项通过 | `e2e/run.sh` |
| 混沌 | 重启、NATS/Redis/PG 故障、kill -9、JWT、优雅关闭,154 项通过 | `e2e-chaos/run.sh` |
| 对账 | 篡改余额、删分录、中间户残留、红包金额,4 类差错能被准确报出 | e2e 场景 5 |

没有覆盖的,和覆盖的同样重要:

- 只验证了单机单实例。两个 pay-service 同时跑 outbox 中继、两个 im-server 的行为,只在单元测试里(`concurrentRelaysDeliverEachEventOnce`)用 H2 验证过租约 CAS。
- 没有注入网络分区、慢网络、磁盘满、PG 主从切换。PG 故障只测了容器 stop/start,没有覆盖容器 IP 变化与 JVM DNS 缓存的情形。
- Redis 只测了单机,集群和 Sentinel 没有跑,Redis 进程宕机期间"领取失败且不入账"有 e2e 验证,但没有长时间宕机的场景。
- 对账差错只覆盖 4 类,`DUPLICATE_*`、`ORPHAN_ESCROW`、`ESCROW_MISSING` 只有单元测试。
- 在 NATS 里,服务端因 `ack_wait` 超时耗尽 `max_deliver` 的消息不会进我们的死信主题,需要订阅 advisory 补偿,没做。

## 12. 回头看

七个坑里,有四个(冻结资金无事务、好友死锁、空密钥、NATS 死等)是只有离开 H2 和内存实现后才出现的;一个(转账过期没人调用)是所有单元测试都对,缺的是"谁来触发";一个(自调用)是接入 outbox 时发现的老问题;一个(kill -9)是设计防住了。

几条我会带到下一个项目里的做法:

1. **早点上真实基础设施。** 不要等到"功能做完了再验证"。H2 与 PG 在触发器、延迟约束、锁语义上的差异,直接决定账本这类代码对不对。
2. **关键不变量下沉到数据库。** 借贷平衡、只增不改、状态机迁移、`CHECK(balance>=0)`、`UNIQUE` 幂等键,这些约束在应用层 bug 时是最后一道防线。同时也要接受它们会让原本"通过"的测试变红,这是好事。
3. **契约测试补位。** 反射检查注解、检查装配,便宜,能把真实环境才暴露的问题前置到默认构建里。
4. **"谁来调用"也要测。** 定时任务、补偿任务、对账任务,有实现不等于有调用。
5. **故障要注入,不要推理。** `kill -9`、停 NATS、清 Redis、停 PG,每一项都比读代码更快暴露问题。同时诚实地记下注入的限度,比如 kill 的时机不可控。
6. **配置的空值与缺省要有明确语义。** 默认放行,迟早出事。

代码与全部报告在仓库的 `docs/` 下:`consistency.md`、`redpacket-design.md`、`real-env-verification.md`、`e2e-report.md`、`chaos-report.md`、`security-review.md`。
