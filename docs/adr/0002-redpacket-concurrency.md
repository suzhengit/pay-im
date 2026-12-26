# ADR 0002:红包并发方案选型

- 状态:已采纳(对应 `docs/architecture.md` §4.4、D7;细节见 `docs/redpacket-design.md`)
- 日期:2026-12

## 背景

抢红包是典型热点:大量用户在短时间内争抢同一个红包的有限份额。要求:
1. 不超发:总额守恒,每份只被领一次;
2. 每人每包只能领一次,重复请求幂等;
3. 无效请求(已领完)尽早挡掉,不压垮数据库;
4. Redis 丢失或故障时不丢钱、不多发。

## 考虑的选项

**A. 纯数据库行锁**:领取时 `SELECT ... FOR UPDATE` 红包行,在事务内占槽位并入账。
- 优点:一致性最简单,只有一个事实来源;没有双写问题。
- 缺点:同一红包的所有请求(包括注定失败的)都要排队进数据库事务,抢完后仍有大量请求打到库;连接池(默认 10)成为瓶颈。

**B. 队列串行**:所有领取请求投递到按红包 id 分区的队列,单消费者顺序处理。
- 优点:天然串行,无锁竞争。
- 缺点:领取变成异步,客户端要等结果回调或轮询;多一个组件和一套"结果通知"机制;消费者故障时需要处理重复投递,最终仍要靠数据库唯一约束去重。

**C. Redis Lua 预扣 + 数据库兜底(采纳)**:发红包时把预拆好的金额放进 Redis list;领取时 Lua 脚本原子完成"查重 + LPOP + 记录",成功后再在数据库红包行锁内占槽位、入账。
- 优点:已领完的请求在 Redis 层直接返回 EMPTY,不进数据库;Lua 保证 Redis 内部原子。
- 缺点:引入 Redis 与 PG 的双写一致性问题,要写补偿与重建逻辑。

## 决策

采用 C,并明确分工:**数据库是最终裁判,Redis 只是加速层。**

- 创建:数据库事务内插入红包和全部槽位、冻结资金,事务提交后才把库存写入 Redis,所以 Redis 不会领先于数据库(`pay-service/.../redpacket/RedPacketService.java`、`RedisClaimStock.java`)。
- 领取:`CLAIM_LUA`(查重 + LPOP + HSET)→ 数据库红包行 `FOR UPDATE` 内 `reserveClaim` → 入账(幂等键 `rp:claim:{id}:{user}`)。三层去重:Redis hash、槽位 `UNIQUE (red_packet_id, claimer_id)`、账本幂等键。
- 失败补偿:数据库拒绝则 `rollback` 把份额放回 Redis;库存 `MISSING`(Redis 丢失)则按数据库的未领/已领槽位重建后重试一次。
- 过期与领取都在红包行锁内串行,资金总额在两种顺序下都守恒。

## 后果

正面:
- 即使 Redis 层被故意放开(无限放行),数据库兜底仍不超发(`RedPacketConcurrencyTest`)。
- Redis 数据丢失可恢复(见证据)。

负面与已知风险:
- 复杂度高于方案 A:`RedPacketService` 要编排 Redis、仓储、账本三方,并处理各步失败的补偿。
- Redis 故障时领取 fail closed:领取抛异常、不入账,恢复后重试(`docs/chaos-report.md` 场景 3c)。Redis 不可用就等于抢红包不可用,没有降级到纯数据库路径。
- Redis 键与数据库 id 耦合:库存键 `rp:{id}:*` 的 TTL 为 2 天,如果重置数据库而不清 Redis,id 会与遗留键撞上,表现为抢不到(`docs/real-env-verification.md`「未验证项与注意事项」)。
- 只测了单机 Redis 7;Cluster、Sentinel 未验证(键用了 hash tag,设计上支持同槽,但未实测)。
- **没有对 A 和 B 做过对照压测**,选择 C 的理由来自设计推理,不是实测对比。1000 线程抢 100 个红包耗时约 14 秒(含建数据,PG 连接池 10),这是正确性测试的耗时,不是吞吐指标。
- 每次领取还要实时向 im-server 查一次会话成员(无缓存),领取路径多一次内部调用;im-server 不可用时领取返回 503。

## 证据

- `pay-service/src/test/java/com/payim/pay/redpacket/RedPacketConcurrencyTest.java`:1000 人 × 100 个红包(拼手气、普通各一遍),每包恰好发完、总额守恒、中间户清零、每人每包最多一次(内存实现)。
- `pay-service/src/test/java/com/payim/pay/it/RealRedisRedPacketTest.java`,真实 Redis 7 + PG 16(`docs/real-env-verification.md` §2):
  - 100 份、1000 线程同时 `tryClaim`:恰好 100 个 OK、900 个 EMPTY;
  - 1000 人、64 线程抢 100 个红包(每包 10 份),每包恰好 10 人、总额守恒、中间户清零;
  - 清空全部库存键、并在抢红包过程中反复删键:每包仍恰好 10 个领取者、无人重复领取。
- `docs/chaos-report.md` 场景 3:领取前 `FLUSHALL`,6 人抢 3 个,恰好 3 人成功;领一半后 `FLUSHALL`,已领者重复领取返回原金额,其余抢剩下的份额;Redis 容器停机时领取失败且不入账。托管清零,对账 CLEAN。
- `docs/e2e-report.md` §7.1 场景 1:6 个成员 + 1 个非成员并发抢 5 份,恰好 5 人成功、1 人 409、非成员 403。注意只有 7 路并发。
- `docs/chaos-report.md` 场景 5:创建红包过程中 `kill -9`,三轮共 145 个请求在 kill 前无响应;同幂等键重放后 150 个键对应 150 个红包,无多建无漏建。

## 若重做会怎么改

- 先写纯数据库行锁版本(方案 A)作为基线并压测,拿到实际数字后再决定是否值得引入 Redis;现在缺这组对照数据。
- 领取路径加成员资格的短 TTL 缓存或批量接口,减少对 im-server 的同步依赖。
- Redis 键里带上数据库的"纪元"(例如部署 id),避免重置数据库后撞键。
- 增加 Redis 不可用时的降级开关(直接走数据库路径),让缓存故障只降低性能而不是停服。
