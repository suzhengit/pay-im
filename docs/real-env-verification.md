# 真实环境验证记录(PostgreSQL / Redis / NATS)

日期:2026-12-26。此前所有测试用 H2 与内存实现,PostgreSQL、Redis 的真实路径没有跑过。本文记录在真实服务上逐项验证的命令、结果、发现的问题和修复。

## 环境

本机 Colima + Docker,三个容器(名称前缀 `payim-it-`,宿主端口避开默认端口):

```bash
export PATH=/opt/homebrew/bin:$PATH DOCKER_HOST=unix:///Users/suzheng/.colima/default/docker.sock
docker run -d --name payim-it-pg    -e POSTGRES_USER=pay -e POSTGRES_PASSWORD=pay -e POSTGRES_DB=payim \
  -p 15432:5432 postgres:16-alpine -c max_connections=300
docker run -d --name payim-it-redis -p 16379:6379 redis:7-alpine
docker run -d --name payim-it-nats  -p 14222:4222 nats:2.10-alpine -js
```

PostgreSQL 16、Redis 7、NATS 2.10(JetStream)。pay-service 用 Spring Boot 3.4.1 + Lettuce,im-server 用 sqlx 0.8。

## 结果总览

| # | 验证项 | 命令 | 结果 |
|---|---|---|---|
| 1a | Flyway 迁移 V1、V1_1、V2_5、V10、V10_1、V20_1、V21、V22 在 PG16 全部执行 | 见下 | 通过(新增 V22) |
| 1b | `docs/ledger-schema.sql` 在 PG16 整体执行,与迁移对齐 | `psql -v ON_ERROR_STOP=1 < docs/ledger-schema.sql` | 通过;对齐了 3 处差异 |
| 1c | pay-service 全部测试切到真实 PG(账本、转账、红包、对账、bind、outbox) | `mvn verify -Dspring.profiles.active=it-pg` | 196 通过 / 0 失败 |
| 1d | 并发超扣、热点账户、同幂等键并发、ON CONFLICT、触发器、READ COMMITTED | `RealPostgresTest`(含在 1c) | 通过 |
| 2 | 红包 Lua 脚本 + Lettuce:1000 人抢 100 个红包、Redis 丢数据后重建 | `-Dpayim.it.redis=true`,`RealRedisRedPacketTest` | 通过 |
| 3 | im-server `IM_STORE=postgres`:迁移、落库、seq 并发、去重、离线拉取、好友与群 | `IM_TEST_PG_URL=... cargo test` | 通过(修复 1 个死锁) |
| 3b | `tests/core_delivery.rs` 16 个用例对 PG 实现重跑 | 同上 | 16/16 通过 |
| 3c | 二进制 `IM_STORE=postgres` 启动冒烟 | 见下 | 迁移执行,`/health` 返回 ok |
| 4a | pay-service `NatsEventBusTest` 对容器 NATS | `NATS_TEST_URL=nats://127.0.0.1:14222 mvn verify ...` | 5/5 通过,0 跳过 |
| 4b | im-server `nats_consumer` 对容器 NATS | `NATS_TEST_URL=... cargo test --test nats_consumer -- --ignored --test-threads=1` | 6/6 通过(2 个需重启服务端的用例在此模式下直接返回,见未验证项) |
| - | 默认(无 Docker)`mvn verify`、`cargo test`、`cargo clippy --all-targets -- -D warnings`、`cargo fmt --check` | | 全部通过 |

## 怎么跑

pay-service(`/Users/suzheng/Documents/pay-im/pay-service`):

```bash
# 默认:H2,无需 Docker
mvn verify

# 全部测试切到真实 PostgreSQL(每个 Spring 上下文一个独立 schema,由 Flyway 建表)
mvn verify -Dspring.profiles.active=it-pg \
  -Dpayim.it.pg-url=jdbc:postgresql://localhost:15432/payim   # 默认值;用户/密码默认 pay/pay

# 加上真实 Redis(默认 localhost:16379)与真实 NATS
NATS_TEST_URL=nats://127.0.0.1:14222 \
mvn verify -Dspring.profiles.active=it-pg -Dpayim.it.redis=true
```

实现:`src/test/java/com/payim/pay/it/ItPgEnvironmentPostProcessor.java`(仅 `it-pg` profile 生效,为每个上下文生成独立 schema 并覆盖数据源与 Flyway 设置,同时发布 `payim.test.db-url` 供原来写死 H2 地址的三个测试引用)。`RealPostgresTest` 只在 `it-pg` 下运行,`RealRedisRedPacketTest` 只在 `-Dpayim.it.redis=true` 下运行,`NatsEventBusTest` 在设置 `NATS_TEST_URL` 时连已有服务器而不启动本地进程(此时会删除该服务器上全部 JetStream 流,只能指向专用测试服务器)。

im-server(`/Users/suzheng/Documents/pay-im/im-server`):

```bash
cargo test                                                    # 默认:内存实现,pg_store 用例直接跳过
IM_TEST_PG_URL=postgres://pay:pay@localhost:15432/payim cargo test   # 同一批用例改跑 PG;每个用例新建独立数据库 imt_*
NATS_TEST_URL=nats://127.0.0.1:14222 cargo test --test nats_consumer -- --ignored --test-threads=1
```

## 1. pay-service 与 PostgreSQL

### 迁移

Flyway 在 PG16 上执行 8 个迁移全部成功(`flyway_schema_history` 全部 `success = true`)。`docs/ledger-schema.sql` 整体执行成功(`BEGIN ... COMMIT`)。

对比 `docs/ledger-schema.sql` 与迁移建出的结构(列、约束、触发器),发现并对齐:

- 迁移里没有转账状态机触发器 `trf_transition`,文档里有。新增 `db/migration/postgresql/V22__transfer_triggers.sql`(INIT → PENDING_CONFIRM → COMPLETED/REFUNDED 之外的状态变更被数据库拒绝)。全部转账测试在加触发器后仍通过。
- 文档 `red_packet.conversation_id` 是 `bigint`,迁移是 `text`(会话键如 `g:1`)。文档与 `transfer_create` 之外的红包存储过程参数改为 `text`。
- 文档 `recon_batch` 缺少 `trigger_type` 列。已补。
- 文件头注明:迁移另有 `outbox`、`pay_order_binding` 两张表;文档另有 `channel_statement`、对账视图、存储过程示例,迁移未采用。`journal.reverses_id` 的唯一性在文档里是部分唯一索引,迁移里是 `UNIQUE`(NULL 可重复),效果相同,未改。

### 全部现有测试切到真实 PG

第一次运行(180 个用例)暴露的问题见"发现的问题"。修复后 196 个用例(含新增)全部通过。

H2 下无法测的这些行为,现在有真实验证(`RealPostgresTest`):

- PG 版本为 16,事务隔离级别为 read committed,5 个触发器在当前 schema 内存在。
- `journal`、`journal_entry` 只增不改:UPDATE、DELETE 被触发器拒绝。
- 借贷平衡是 DEFERRED 约束触发器:事务提交时检查,只有一条分录的凭证被拒。
- 红包与转账状态机非法迁移被触发器拒绝。
- 同一幂等键 64 个并发请求:`ON CONFLICT DO NOTHING` 之后只有 1 张凭证,金额只动一次。
- 并发创建同一用户账户:只有 1 个账户。
- 100 个并发各转 100,账户只有 1000:恰好 10 个成功,余额不为负,账本一致(乐观锁在 READ COMMITTED 下重读重试)。
- 热点账户 200 个并发各入账 1 分:200 个全部成功,无丢失更新,账户余额等于分录累计。
- CHECK 约束拒绝负余额。

原有的 `ConcurrencySecurityTest`(双花、重复收款、重复退回)、`RedPacketRestartTest`(跨重启,同一 schema 三次启停应用上下文)、`ReconciliationTest` 等在 PG 上同样通过。

## 2. 红包 Lua 脚本与 Redis

`StringRedisTemplate` 由 `spring-boot-starter-data-redis` 自动装配(Lettuce)。`pom.xml` 里原来是裸 `spring-data-redis`,没有 Lettuce 客户端,实际无法连 Redis;现改为 starter。`application-prod.yml` 增加 `spring.data.redis.host/port/password`(环境变量 `PAY_REDIS_HOST`、`PAY_REDIS_PORT`、`PAY_REDIS_PASSWORD`)。

`RealRedisRedPacketTest`(真实 Redis 7 + 真实 PG):

| 用例 | 验证内容 | 结果 |
|---|---|---|
| `stockBeanIsRedisBackedByLettuce` | 库存 Bean 是 `RedisClaimStock`,连接工厂是 Lettuce,PING 返回 PONG | 通过 |
| `luaClaimIsAtomicUnderThousandThreads` | 100 份、1000 线程同时 `tryClaim`:恰好 100 个 OK、900 个 EMPTY,金额合计等于总额;重复领取返回 ALREADY 与首次金额;回滚金额不一致时无效,一致时份额回到队列;TTL 已设置;`loadIfAbsent` 不覆盖已有库存;`remove` 后返回 MISSING | 通过 |
| `luaLoadWithClaimedMapRestoresState` | 带"已领取者"重建;份额领完、队列键消失后已领取者仍返回 ALREADY,不被误判为 MISSING | 通过 |
| `thousandUsersGrabHundredPacketsEndToEnd` | 1000 人、64 线程,抢 100 个红包(RANDOM/FIXED 各半,每包 5000 分 10 份),每人每包请求两次。每包恰好 10 人、金额合计 5000、状态 FINISHED、中间户清零、领取者余额等于领取额、发送者清零、全库账本一致 | 通过(约 14 秒) |
| `redisDataLossMidwayRebuildsFromDatabase` | 300 人先抢一轮,清空全部库存键,再让 1000 人抢,同时另一线程反复删库存键。每个包仍恰好 10 个领取者、总额守恒、无人重复领取 | 通过 |

## 3. im-server 与 PostgreSQL

`tests/common/mod.rs` 提供 `pg_store()`:设置 `IM_TEST_PG_URL` 时为每个用例新建数据库、执行 `migrations/`,未设置返回 `None`。`tests/core_delivery.rs` 的存储改为按此选择,16 个用例未改断言,对 PG 全部通过。新增 `tests/pg_store.rs`(9 个用例,未设置 `IM_TEST_PG_URL` 时跳过):

- 迁移:`im` schema 下 7 张表,2 条迁移成功,再次执行为空操作。
- 落库往返无损(prost 编码内容、时间、对端字段),单聊双方会话索引,发送者已读自动推进。
- 去重:同发送者同 `client_msg_id` 返回首次消息;不同发送者可用相同 `client_msg_id`。
- 同一 `client_msg_id` 并发打到 16 个不同会话:恰好 1 条落库,15 个返回首次结果,无错误(`23505` 兜底路径)。
- 8 线程 × 4 会话 × 800 条并发写:每个会话 seq 连续无空洞,`conversation.max_seq` 与实际条数一致。
- `msg_id` 冲突导致写入失败:事务整体回滚,seq 不被消耗。
- 离线拉取:26 条分 3 页拉完,`latest`,系统消息(sender 0)。
- 已读游标、设备确认游标在 20 路并发下单调,回退无效。
- 群成员、入群前历史视为已读、退群清理会话索引;好友表双向幂等;群 `BIGSERIAL`;`group_infos` 批量查询。
- 重新连接并再次迁移后(模拟重启)数据与 seq 延续。

二进制冒烟:`IM_STORE=postgres IM_DATABASE_URL=postgres://pay:pay@localhost:15432/imsmoke IM_NATS_URL=nats://127.0.0.1:14222 ./target/debug/im-server`,启动时自动迁移,`/health` 返回 `ok`,`im.conversation` 表已建。

## 4. NATS JetStream

- pay-service `NatsEventBusTest`:对容器 NATS 5/5 通过,0 跳过(发布 ack、`Nats-Msg-Id` 去重、流持久化、第二个实例复用流)。
- im-server `nats_consumer`:对容器 NATS 6 个 `#[ignore]` 用例全部通过(重复投递去重、瞬时失败重投、毒消息与超过 max_deliver 进死信、发布端先建流时补死信主题)。

## 发现的问题与修复

1. **`LedgerService.freezeToEscrow` / `releaseFromEscrow` 在无外层事务时失败(严重)**
   这两个是接口默认方法,没有 `@Transactional`。经 Spring 代理调用时不开事务,内部再调 `this.transfer` 是自调用,同样不开。PostgreSQL 的借贷平衡约束触发器是 DEFERRED,需要两条分录在同一事务里提交时检查;没有事务时每条分录单独提交,第一条就报 `journal N unbalanced: D=0 C=400 n=1`。H2 没有触发器,此前从未暴露。红包创建/领取/退回自己开事务所以没出事,但任何在事务外直接调用的路径(如对账测试里的补退回)都会失败。
   修复:`LedgerServiceImpl` 覆盖两个方法并加 `@Transactional`。回归测试:`LedgerTransactionalContractTest`(默认运行,检查覆盖与注解)和 `RealPostgresTest.escrowDefaultMethodsRunInsideTransactionWithRealTriggers`(PG 下真实调用)。
2. **im-server `PgStore::add_friend` 双向同时加好友会死锁**
   两个事务按各自的方向写 `(a,b)`、`(b,a)` 两行,顺序相反,PostgreSQL 报 `deadlock detected`,接口返回错误。
   修复:两行按固定顺序(小 uid 在前)写入;返回值改为"本次调用是否新建了关系"(任一行实际插入即为 true),并发下恰好一个调用得到 true。回归测试:`tests/pg_store.rs::group_members_and_social_tables`(20 轮、每轮 8 个方向交错的并发调用)。
3. **`/actuator/health` 在默认配置下变成 DOWN**
   把 `spring-data-redis` 换成 starter 后,Spring Boot 自动注册 Redis 健康检查;默认库存是内存实现,没有 Redis,健康检查失败。
   修复:`application.yml` 默认 `management.health.redis.enabled=false`;`application-prod.yml` 打开(环境变量 `PAY_HEALTH_REDIS` 可关)。`HealthEndpointTest`、`ApiAuthSecurityTest.healthStaysPublic` 回归。
4. **`pom.xml` 缺少 Lettuce**:见第 2 节,已改为 `spring-boot-starter-data-redis`。
5. **测试对真实 PG 的假设**(测试代码调整,非产品缺陷):
   - 对账测试里"篡改数据"的语句被 append-only 与平衡触发器拒绝(这正是触发器在起作用)。新增 `TestSupport.tamper()`,在 PG 上临时 `DISABLE TRIGGER USER` 后执行并恢复,H2 上直接执行。
   - `JdbcRedPacketRepositoryTest` 里把状态改成 `'BOGUS'`:H2 由 CHECK 拒绝,PG 由状态机触发器先拒绝(`P0001`),断言放宽为 `DataAccessException`。

## 未验证项与注意事项

- **Redis 键与数据库重置**:库存键 `rp:{id}:*` 的 TTL 是 2 天,红包 id 来自数据库。测试里每个上下文新建 schema,id 从 1 重新开始,会与上次运行遗留在 Redis 的键撞上(表现为抢不到、领取者为空)。测试在开始前清掉 `rp:*`。生产里"重置数据库但不清 Redis"同样会撞键,运维上应一起清。
- **Redis 单点故障、集群模式、Sentinel**:只测了单机 Redis 7。hash tag `{id}` 设计支持集群槽位,未在集群上跑。Redis 进程宕机期间的行为(连接超时后 `claim` 抛异常)没有实测,只测了"数据丢失后重建"。
- **NATS 服务端宕机重启**:`consumer_resumes_after_server_and_consumer_restart` 与 `starts_before_server_is_up_and_connects_with_backoff` 在容器模式下直接返回(不能从测试里重启容器)。这两个用例此前用本地 `nats-server` 二进制跑过。
- **pay-service outbox → NATS → im-server 的跨服务链路**未在本项里跑(属于 e2e/deploy 的范围)。
- 大并发下的性能数字(吞吐、延迟)没有测量,这里只验证正确性。PG 连接池用默认 10,1000 线程抢红包的耗时约 14 秒(含建数据)。
- `deploy/` 需要的改动(由 deploy 所有者处理):pay-service 生产环境要设置 `PAY_REDIS_HOST`、`PAY_REDIS_PORT`(以及 `PAY_REDIS_PASSWORD`),并设置 `payim.redpacket.stock=redis`(环境变量 `PAYIM_REDPACKET_STOCK=redis`);Redis 容器的健康检查与 `depends_on` 也需要。未改 `deploy/`。
