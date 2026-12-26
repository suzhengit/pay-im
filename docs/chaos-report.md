# 故障与恢复(混沌)验证报告

日期:2026-12-26。一键运行:`e2e-chaos/run.sh`(起全套 → 注入故障 → 校验 → `down -v`,只清理 `payim-chaos` 项目)。用法见 `e2e-chaos/README.md`。

最终一次完整运行(全新环境):**154 项检查全部通过**,总耗时约 147 秒(镜像已缓存)。

## 1. 环境与方法

- 与 `docs/e2e-report.md` 相同的真实环境:Colima + `deploy/docker-compose.yml`(PostgreSQL 16、Redis 7、NATS 2.10 JetStream、im-server、pay-service),项目名 `payim-chaos`,宿主端口 35432/36379/34222/38222/38080/38081。覆盖层文件在 `e2e-chaos/`,没有改 `deploy/`。
- 注入/校验程序是 `e2e-chaos/src/main.rs`(Rust,复用 im-server 的 protobuf 类型,走真实 WebSocket 和 HTTP)。故障由 `docker-compose stop/start/restart`、`docker kill -s KILL`、`docker stop`(SIGTERM)、`redis-cli FLUSHALL` 注入;状态用 `psql` 直接查库核对。
- 资金核对三个口径:API 余额;库内托管账户(`RP_ESCROW`)与红包剩余是否一致(孤儿冻结查询);`/internal/reconcile/run` 对账必须 `CLEAN` 且 `diffCount=0`。事件核对用 IM 的 `SyncReq` 读存储里的消息,不只看推送。
- 被测代码是镜像里的版本(包含本次修复)。pay-service 的镜像里同时带有另一位开发者尚未提交的改动(`ExpiryController` 等),与本次场景无关。

## 2. 结果总览

| # | 场景 | 结果 | 要点 |
|---|---|---|---|
| 1 | 服务重启后数据保留 | 通过(23 项) | im-server 优雅重启与 `kill -9`,pay-service 优雅重启:消息(msg_id/seq/类型逐条一致)、好友、余额、红包状态与领取记录、绑定关系都保留;同一 `client_msg_id` 重发命中去重;重启后整条链路(bind、领取、事件回流)和对账正常。im-server 重启到就绪 0.6 秒,pay-service 3 秒 |
| 2 | NATS 宕机恢复 | 通过(14 项) | NATS 停机 8 秒,期间 3 人领取照常成功,4 条事件(3 次领取 + 领完)留在 outbox,`attempts>0` 说明中继器在退避重试;NATS 启动后几秒内 4 条事件全部送达 IM,再观察 10 秒无重复;IM 存储里恰好 4 条事件消息、seq 连续;outbox 全部 `PUBLISHED`,无 `DEAD` |
| 3 | Redis 丢失 | 通过(18 项) | (a)领取前 `FLUSHALL`,6 人并发抢 3 个:恰好 3 人成功、3 人抢完,合计 3000;(b)领一半后 `FLUSHALL`:已领 2 人重复领取返回原金额,其余 4 人抢剩 2 份,合计 4000,库内槽位 4 个;(c)Redis 容器停机:领取失败且不入账,恢复后领取成功。托管清零,无孤儿冻结,对账 CLEAN |
| 4 | PG 短暂不可用 | 通过(20 项) | 停 PG 约 15 秒。后台 25 个带幂等键的请求(20 笔充值 + 5 个红包)在恢复后全部成功(重试 4 次),红包没有多建,余额恰好一次;PG 启动后约 5 秒两个服务自动恢复就绪,无需重启服务;同键同请求重放返回原结果,同键不同金额返回 409;全库(用户 + 托管 + 手续费)总额只增加了实际入账的充值;IM 在 PG 宕机期间不返回成功 ack,恢复后重发同一 `client_msg_id` 只有一条;对账 CLEAN |
| 5 | 创建红包中途 `kill -9` | 通过(18 项) | 三轮,每轮 50 个并发创建后 kill -9 pay-service,三轮共 145 个请求在 kill 前没有收到响应(其中有多少恰好处于事务中间无法区分)。用同一批幂等键全部重放:150 个键对应 150 个红包(无多建、无漏建),没有停在 `CREATED` 的红包,槽位数一致,A 的余额恰好少 150×100,托管合计一致,没有孤儿冻结,没有无红包对应的 `RP_CREATE` 凭证;全部 150 个红包都能领取(包括 Redis 库存没来得及加载的);事件最终全部送达(300 条,恰好一次);对账 CLEAN |
| 6 | JWT ES256 / RS256 公钥模式 | 通过(两种算法各 16 项 + 空密钥 3 项) | 两个服务只配公钥(没有 HS256 开发密钥)。合法令牌通过;已过期、篡改 payload、`alg=none/None/NONE`、用公钥当 HS256 密钥签名(算法混淆)、HS256 开发密钥签名、别人的私钥(RS256 下用 ES256)、aud 互换,全部被 im-server(HTTP 与 WS)和 pay-service 拒绝(401 / 认证失败)。公钥模式下的整条链路(消息、红包、领取、事件回流、对账)正常 |
| 7 | 优雅关闭 | 通过(26 项,修复后) | 5 个 WS 客户端在 SIGTERM 后都收到 1001 关闭帧,进程退出码 0。A 组 NATS 开启(领取事件在途时关闭):重启后事件恰好一条;B 组 `IM_NATS_URL` 关闭;C 组 NATS 宕机时关闭(修复前超时被 SIGKILL,见 §3)。三组耗时约 4~5 秒(含默认 5 秒的 `IM_SHUTDOWN_SPREAD_MS` 打散窗口) |

## 3. 发现的问题与修复

1. **NATS 不可用时 SIGTERM,im-server 退不出来,被 SIGKILL(退出码 137)。**
   现象:场景 7C。WS 已按 1001 关闭,日志有 `shutdown signal received`,但进程一直不退,`docker stop -t 30` 等满 30 秒后被强杀。原因:`src/nats_consumer.rs` 的 `session` 在连接成功之后的建流/建消费者步骤,以及取消时的 `client.flush()`,都不响应取消;NATS 断线时这些请求一直等重连。默认 `docker stop` 只给 10 秒,生产里会变成每次发布都强杀。
   修复:`flush` 限时 1 秒;`run` 在收到取消后给会话 3 秒收尾,超时放弃(未 ack 的消息由 JetStream 重投,消费端幂等)。
   回归测试:`im-server/tests/nats_consumer.rs::shutdown_does_not_hang_when_nats_is_unresponsive`(假 NATS 服务端只回 INFO/PONG,不答 JetStream 请求,要求 4 秒内退出;不依赖 Docker 和 nats-server)。容器验证:修复后场景 7C 约 5 秒正常退出,退出码 0。
2. **PG 宕机时 pay-service 的请求最多挂 30 秒。**
   现象:场景 4。Hikari 默认 `connection-timeout` 是 30 秒,PG 停机期间每个请求都要等满才失败,客户端先超时,调用方无法区分失败与未知。
   修复:`pay-service/src/main/resources/application.yml` 增加 `spring.datasource.hikari.connection-timeout: ${PAY_DB_CONNECTION_TIMEOUT_MS:5000}`。
   回归测试:`pay-service/src/test/java/com/payim/pay/DataSourceTimeoutTest.java`(连接超时 ≤ 10 秒)。
3. **im-server 把空字符串的 `IM_JWT_DEV_HS256_SECRET` 当成有效 HS256 密钥。**
   现象:场景 6 的预研。环境变量写成 `IM_JWT_DEV_HS256_SECRET: ""`(例如模板里想"清空"它)时,`main.rs` 的 `if let Ok(secret)` 照样注册一把空密钥,任何人都能用空密钥签出令牌,与配置的公钥并存。pay-service 对空值是拒绝的(`isBlank`),两边不一致。
   修复:`im-server/src/gateway/auth.rs::add_dev_hs256` 忽略空密钥(只配了空密钥时 `is_empty()` 仍为真,`main` 会按"没有 JWT 密钥"启动失败)。
   回归测试:`gateway::auth::tests::empty_hs256_secret_is_ignored`;容器验证:场景 6 的"空 HS256 开发密钥"三项。
4. **镜像构建把 `im-server/target`(约 4.7 GB)打进构建上下文,多次撑满 Colima 磁盘。** 根目录 `.dockerignore` 的 `target/` 只匹配根目录。改为 `**/target/`,并追加 `e2e-chaos/`。这是共用文件,只改了这两行。
5. 场景代码自身的问题(不是被测系统缺陷,记录以便复查):PG 宕机期间发出的无结果请求(777 充值)客户端超时,但服务端在 PG 恢复后把它执行了。这是"结果未知"的正常语义,正确做法是用同一幂等键重试,最终恰好生效一次(已按此写入检查);Colima 在 `stop` 后立刻 `start` 同一容器偶发 `address already in use`(宿主端口转发未释放),脚本里 `start` 带重试。

## 4. 观察到的设计特性(不是缺陷)

- im-server 停机时 pay-service 无法校验会话成员,创建/领取红包返回 503(fail-closed),不会放行。
- Redis 停机时领取失败(不放行),恢复后可重试。
- NATS 恢复后事件几秒内补投,中继器的退避(1 秒起,封顶 5 分钟)在 8 秒级中断里没有造成明显延迟。

## 5. 未验证 / 限制

- 只验证了单机单实例。多实例(两个 pay-service 同时跑 outbox 中继、两个 im-server)下的故障行为未测。
- 没有注入网络分区、慢网络、磁盘满、PG 主从切换;PG 故障只测了容器 stop/start(数据保留、IP 不变),没有覆盖 PG 重启后容器 IP 变化与 JVM DNS 缓存的情形。
- `kill -9` 只对 pay-service 做了"创建红包"一个写路径(并对 im-server 做了发消息后的 kill);领取、转账、过期退回途中被杀没有逐一注入。kill 的时机靠延时,不能保证落在事务的某个确切语句上,所以用大量并发和三轮重复提高命中概率(三轮共 145 个请求被打断)。
- JWT:没有测 JWKS 轮换、`kid` 不匹配、`nbf` 在未来;ES256/RS256 公钥只测了文件模式。
- 优雅关闭只测了 5 个 WS 连接,没有测大量连接的打散关闭;`docker stop` 默认 10 秒超时在 5 秒打散窗口加 3 秒 NATS 宽限下勉强够用,连接很多或消息处理慢时需要调大 `stop_grace_period`。
- 本次没有用 `Idempotency-Key` 之外的重试策略(如客户端自动重试)测试 PG 宕机期间的转账确认/退款路径。

## 6. 测试结果(代码改动后)

- `cargo clippy --all-targets -- -D warnings`:通过;`cargo fmt --check`:通过;`cargo test`:全部通过(49 + 17 + 19 + 5 + 8 + 9 + 11 个,另有 6 个需真实 nats-server 的 `ignored`)。
- `mvn verify`(在 `maven:3.9-eclipse-temurin-21` 容器内运行,本机没有 mvn):全部通过,0 失败 0 错误(含新增 `DataSourceTimeoutTest`)。
