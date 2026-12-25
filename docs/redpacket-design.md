# 红包引擎设计

代码:`/Users/suzheng/Documents/pay-im/pay-service/src/main/java/com/payim/pay/redpacket/`。账本与表结构见 `/Users/suzheng/Documents/pay-im/docs/ledger-design.md`、`/Users/suzheng/Documents/pay-im/docs/ledger-schema.sql`。金额单位全部为分。

## 1. 组件

| 类 | 职责 |
|---|---|
| `AmountSplitter` | 拼手气(二倍均值法)与普通红包拆分 |
| `RedPacketStatus` | 状态机,与 DDL 触发器 `trg_rp_transition` 一致 |
| `RedPacketService` | 创建、领取、过期退回的编排 |
| `ClaimStock` / `InMemoryClaimStock` / `RedisClaimStock` | Redis 预扣抽象;内存实现用于测试,Redis 实现用 Lua |
| `RedPacketRepository` / `InMemoryRedPacketRepository` | 持久化抽象(数据库裁判);内存实现模拟行锁与唯一约束 |
| `LedgerPort` / `InMemoryLedgerPort` / `LedgerServiceAdapter` | 红包对账本的依赖,按业务键幂等;适配器对接 `LedgerService` |
| `RedPacketExpiryJob` | `@Scheduled` 过期扫描;`RedPacketConfiguration` 默认关闭(`payim.redpacket.enabled=true`) |

## 2. 拆分算法

拼手气:剩余金额 R、剩余份数 m,本份在 `[1, max]` 均匀取值,`max = min(⌊2R/m⌋, R-(m-1))`;最后一份取剩余。

- 每份 ≥ 1 分:`max ≤ R-(m-1)`,取走后 `R' ≥ m-1`,后面每人至少 1 分。
- 总和精确:前 n-1 份依次扣减,最后一份等于剩余,全程整数运算。
- 期望公平:忽略取整与截断,本份期望 `(1+2R/m)/2 ≈ R/m`。设 `E[R_k] = m_k·T/n`(k=1 成立),则 `E[R_{k+1}] = E[R_k]·(m_k-1)/m_k = (m_k-1)·T/n`,归纳得每个位置期望都是 T/n,与抢的先后无关。取整偏差小于半分且不累积。
- 单份上界约为当前均值的 2 倍,不会出现一人拿走几乎全部。
- 测试 `AmountSplitterTest.positionMeansAreFair`:10 份 100 元、10 万次,各位置均值落在 [9.85, 10.15] 元内。

普通红包:每份 `total/count`,要求整除,否则拒绝(不静默地把零头给某个人)。限制:份数 1~200,总额 ≥ 份数。

## 3. 创建(冻结)

1. 拆分金额,`insertCreated` 以 CREATED 插入并预分配槽位;`idem_key` 唯一,重复请求直接返回已有红包,不再扣款。先占键后扣款,所以并发同键不会双扣。
2. `LedgerPort.freezeToEscrow`:发送者 -> 红包中间户(`rp:create:{id}`)。余额不足时丢弃 CREATED 订单,幂等键释放,可重试。
3. `markOpen`(CREATED -> OPEN),再把份额写入 Redis(`loadIfAbsent`)。

SQL 版本里 1~3 在同一事务(`red_packet_create`),失败自动回滚;内存/应用层编排版用"先占键、失败丢弃"达到同样效果。

## 4. 领取:Redis 预扣 + 数据库兜底

```
tryClaim (Lua: 查重 + LPOP + HSET 原子)
   |-- MISSING -> 从数据库重建库存(SETNX 语义)后重试一次
   |-- EMPTY   -> 直接拒绝(绝大多数无效请求在这里被挡掉)
   |-- OK/ALREADY
        v
reserveClaim (数据库,红包行锁内)
   检查: 已领过?(唯一键,返回首次金额) / 状态 OPEN 且未过期 / 有空槽 / remaining 不为负
        v
payFromEscrow (账本,幂等键 rp:claim:{id}:{user})
```

- Redis 键:`rp:{id}:q`(list,未领份额)、`rp:{id}:c`(hash,用户 -> 金额),共用 hash tag 以便集群下同槽。脚本:`CLAIM_LUA`、`ROLLBACK_LUA`、`LOAD_LUA`,见 `RedisClaimStock`。
- 数据库是最终裁判:Redis 与数据库不一致时以槽位金额为准,并回滚 Redis 预扣。
- 任一步失败的补偿:数据库拒绝 -> `rollback` 把份额放回 Redis;记账失败 -> `revertClaim` + `rollback`。
- Redis 丢失:`MISSING` 时按数据库的未领/已领槽位重建;已领用户重复请求仍幂等。
- 重复领取:返回首次金额,`firstTime=false`,不会重复入账(Redis hash、槽位唯一键、账本幂等键三层)。

## 5. 过期退回

`RedPacketExpiryJob` 每 30 秒(`payim.redpacket.expiry-interval-ms`)调用 `expireDue`:

1. `repo.expire`:在红包锁内原子 `OPEN -> EXPIRED`,返回剩余金额;非 OPEN 或未到期返回空,所以重复执行是空操作。
2. 删除 Redis 库存;`refundFromEscrow` 退回发送者(`rp:refund:{id}`)。
3. 退回记账失败 -> `EXPIRED -> REFUNDED_FAILED`,留待人工。

领取与过期的竞态:二者都在红包锁内串行。领取先到则剩余金额已扣减,退回只退余下部分;过期先到则领取收到 NOT_CLAIMABLE 并回滚 Redis。两种顺序下资金总额都守恒(见 `claimRacingWithExpiryKeepsFundsConserved`)。

## 6. 测试

| 测试 | 覆盖 |
|---|---|
| `AmountSplitterTest` | 总和、每份 ≥ 1 分、期望公平、边界、参数校验 |
| `RedPacketStatusTest` | 合法/非法状态迁移 |
| `RedPacketServiceTest` | 创建冻结、幂等、余额不足、普通红包、重复领取、领完、过期、Redis 丢失重建、记账失败补偿 |
| `RedPacketConcurrencyTest` | 1000 人 × 100 个红包同时抢(拼手气、普通各一遍):每包恰好发完、总额守恒、中间户清零、每人每包最多一次、用户入账等于领取记录;Redis 层故意无限放行时数据库兜底仍不超发;抢与过期并发 |
| `RedisClaimStockTest` | 键、参数、结果解析(Mockito) |

## 7. 未验证项与限制

- Lua 脚本未在真实 Redis 上执行(本机无 Redis)。其语义由 `InMemoryClaimStock` 的同语义实现与测试覆盖,上线前需用 Testcontainers 或真实 Redis 补集成测试。
- 数据库侧用 `InMemoryRedPacketRepository` 模拟行锁与唯一约束;PostgreSQL 实现(调用 `red_packet_create/claim/expire` 函数)尚未编写,也未在真实 PG 上压测。
- `LedgerServiceAdapter` 已对接 `com.payim.pay.account.LedgerService`(幂等键 `rp:create/claim/refund`),但只用 Mockito 验证了调用参数;并发测试走的是 `InMemoryLedgerPort`,尚未用真实 `LedgerServiceImpl` + 数据库跑端到端。
- 红包过期时间、单包金额上限、每人每日限额等风控规则未实现。

## 8. 对外能力(HTTP、持久化、资格校验、对账)

本节是在 §1~§7 的引擎之上补齐的对外部分,§7 里"PostgreSQL 实现尚未编写""红包 HTTP 接口不存在"的限制由此取代(PostgreSQL 与 Redis 的真实环境验证仍未做,见 §8.7)。

### 8.1 HTTP 接口

路径前缀 `/api/pay/v1/red-packets`,与转账等接口一致:`Authorization: Bearer <JWT>`(身份只来自令牌),所有 POST 必须带 `Idempotency-Key`(最长 100 字符,按用户隔离,内部存为 `u{uid}:{key}`),错误体统一为 `{"code","message"}`。

| 方法 路径 | 作用 | 成功 | 错误 |
|---|---|---|---|
| `POST /red-packets` | 发红包。体:`conversationId`、`kind`(`RANDOM`/`FIXED`)、`totalAmount`(分,≤1 亿)、`count`(1~200)、`ttlSeconds`(60~604800,缺省 24 小时,可选) | 200,红包详情 | 400 参数;403 不是该会话成员;409 同键异体;422 余额不足;503 成员源不可用 |
| `POST /red-packets/{id}/claim` | 领取;同一用户重复领取返回首次金额,`firstTime=false` | 200 `{packetId, amount, firstTime}` | 403 无资格(含红包不存在);409 `EMPTY`(已领完)/`NOT_CLAIMABLE`(过期或非 OPEN);503 |
| `GET /red-packets/{id}` | 详情,含 `myAmount`(我领到的金额,未领为空) | 200 | 404(不存在与无权查看同样返回 404) |
| `GET /red-packets/{id}/claims` | 领取记录,按领取先后 | 200 `{packetId, claims:[{userId, amount, claimedAt}]}` | 404 |

规则:

- 单聊红包只能发 1 份(`count=1`),发送者不能领自己的单聊红包。群红包的发送者是群成员,可以领自己的。
- 红包不存在与无权领取都返回 403,不存在与无权查看都返回 404,外人不能靠状态码探测哪些红包 id 存在。
- 同一幂等键同一内容重放返回同一红包、只扣一次款;同键不同内容(发送者、会话、类型、总额、份数任一不同)返回 409 `IDEMPOTENCY_CONFLICT`。
- 过期后已领的用户再点领取也是 409 `NOT_CLAIMABLE`(库存重建检查在幂等检查之前),要看自己领到多少请用详情的 `myAmount`。

### 8.2 持久化

迁移 `V10__red_packet.sql`(可移植子集,H2 与 PostgreSQL 都能执行)和仅 PostgreSQL 的 `postgresql/V10_1__red_packet_triggers.sql`(状态迁移触发器,与 `ledger-schema.sql` 的 `trg_rp_transition` 一致)。表 `red_packet`、`red_packet_slot` 与 `ledger-schema.sql` §4 的列与约束一致,差异只有可移植性所需的四处:

- `id` 来自序列 `red_packet_id_seq`(服务先取号再插入,所以不用 `GENERATED ALWAYS AS IDENTITY`);
- `idem_key` 为 `varchar(200)` 且是命名约束 `red_packet_idem_uk`;
- 部分唯一索引 `rp_slot_claimer_uk (red_packet_id, claimer_id) WHERE claimer_id IS NOT NULL` 改为普通 `UNIQUE`(两种库都把 NULL 视为互不相等,未领槽位不冲突,效果相同);
- 时间列用 `timestamp with time zone`。

`red_packet_slot` 同时是领取记录表:`claimer_id`、`claimed_at` 记录谁在何时领了哪一份,`UNIQUE (red_packet_id, claimer_id)` 是"同一用户同一红包只能领一次"的数据库兜底(`JdbcRedPacketRepositoryTest` 绕过服务直接改库验证)。`CHECK rp_remaining_ok` 兜底不超发。

`JdbcRedPacketRepository` 替换内存实现用于生产装配;`InMemoryRedPacketRepository` 保留给单元测试。领取、过期、撤销先 `SELECT ... FOR UPDATE` 红包行串行化同一红包。过期时 `remaining_*` 保留为应退回金额(对账依赖"总额 = 剩余 + 已领")。`revertClaim` 在 JDBC 实现里是空操作:领取与记账同一事务,失败整体回滚。

### 8.3 事务边界(outbox 真正在事务内)

`RedPacketService.TxRunner`(生产装配为 `TransactionTemplate`)包住:

| 操作 | 同一事务内 |
|---|---|
| 创建 | 占幂等键(插入 `red_packet` + 槽位)、冻结资金(发送者 -> 中间户)、`CREATED -> OPEN` |
| 领取 | 占槽位(`reserveClaim`)、记账(中间户 -> 领取者)、写 `redpacket.claimed`,领完时写 `redpacket.finished` |
| 过期退回 | 退回记账、写 `redpacket.expired`;`OPEN -> EXPIRED` 状态迁移本身是仓储内的独立原子操作,退回事务失败则转 `REFUNDED_FAILED` |

Redis 库存只在事务提交后写入(创建)或在事务失败后回滚(领取),Redis 永远不会领先于数据库。`OutboxPayEventPublisher` 要求事务(`MANDATORY`),不在事务内调用会直接报错。`JdbcRedPacketTransactionTest` 验证:记账失败时槽位与事件都不留;事件写入后崩溃时入账、槽位、事件一起回滚,重试成功;过期事件写入失败时退回记账回滚、状态转 `REFUNDED_FAILED`。事件载荷带 `conv_id`。

创建红包没有事件(`redpacket.created` 未发布,IM 侧无对应事件类型,见 `docs/consistency.md` §5),所以创建事务里没有 outbox 写入。

### 8.4 领取资格(SEC-04)与会话成员源

`ClaimAuthorizer` 的生产实现是 `MembershipClaimAuthorizer`,成员数据来自接口 `MembershipSource`:

- 群红包:领取者必须是红包所在群的当前成员;
- 单聊红包:只有会话里的另一方能领,发送者不能领;
- 红包不存在、没有绑定会话、会话不存在:拒绝;成员源故障:拒绝并返回 503(fail closed);
- 校验在碰库存之前。每次领取都会实时查一次成员(没有缓存,退群后立即失效),代价是领取路径多一次内部调用。

`HttpMembershipSource` 调 im-server 的 `GET /internal/v1/conversations/{id}/members`,契约见 `docs/internal-api.md`。该接口 im-server 侧尚未实现,所以现在没有跨服务联调,测试用 `FakeMembershipSource`。

### 8.5 装配与配置

`payim.redpacket.enabled=true` 开启(默认关闭)。`payim.redpacket.stock` 必须显式设置为 `redis` 或 `memory`;`memory` 只适合单进程开发/测试。`unrestricted-claim=true` 才允许不接成员源。生产要求设置 `payim.im.base-url` 与 `payim.im.internal-key`(环境变量 `PAYIM_IM_BASE_URL`、`PAYIM_IM_INTERNAL_KEY`)。`stock=redis` 需要应用提供 `StringRedisTemplate` Bean(项目目前没有引入 spring-boot-starter-data-redis,没有 Redis 连接配置)。

### 8.6 对账

`JdbcRedPacketFactSource` 读 `red_packet` 与 `red_packet_slot`(已领金额取自槽位表),是对账模块的默认红包事实来源,红包核对不再"跳过",`ORPHAN_ESCROW` 的红包部分也开始生效。应用仍可提供自己的 `RedPacketFactSource` Bean 覆盖(`ReconciliationTest` 就是这样做的)。`RedPacketReconcileTest` 用真实红包生命周期(部分领取、领完、过期退回、未领)验证零差错,并验证篡改红包行、篡改领取记录、过期未退回、无单据的中间户都会被报告。

### 8.7 未验证项

- PostgreSQL:迁移、`FOR UPDATE`、`ON CONFLICT`、触发器都只在 H2(PostgreSQL 模式)上跑过;`V10_1` 触发器迁移从未执行。H2 与 PostgreSQL 在行锁等待、唯一冲突后事务状态上的行为不同(PostgreSQL 冲突会使事务进入 aborted,所以创建走 `ON CONFLICT DO NOTHING`)。
- Redis:`stock=redis` 路径与 Lua 脚本仍未在真实 Redis 上执行,测试一律用内存库存。
- im-server 会话成员接口、事件消费端与 `conv_id` 的联调。
- 迁移版本号:V10 小于已存在的 V20_1,已经应用过 V20_1 的数据库会因乱序被 Flyway 拒绝(需 `outOfOrder`);目前没有部署过的数据库。
- 红包风控(单人日限额、单包金额上限、限流)仍未实现。
