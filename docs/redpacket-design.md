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
