# PayIM 压测与性能优化报告(任务 3.2)

> 本文所有数字都是在下面这台笔记本的 Colima 虚拟机里**实测**的;明确标为"外推"的只有 §2.4 的一行,其余没有任何推算。
> 压测全部串行执行,同一时刻只有一个压测在跑。原始数据在 `bench/results/`,复现命令见 §8。
> 测试日期:2026-12-26 ~ 2026-12-29。

## 1. 测试环境与限制

| 项 | 值 |
|---|---|
| 宿主机 | MacBook Pro(Mac14,10),Apple M2 Pro 12 核,16 GB 内存,macOS 27.3 |
| 虚拟机 | Colima 0.10.3(macOS Virtualization.Framework,aarch64),**4 vCPU、6 GB 内存(可用 5911 MiB,无 swap)**,docker 数据盘 40 GB,内核 6.8.0-117 |
| 容器 | Docker Engine 29.5.2,docker-compose 5.8.1,compose 项目 `payim-perf`(`deploy/docker-compose.yml` + `bench/docker-compose.perf.yml`) |
| PostgreSQL | 16.16(镜像默认配置:`max_connections=100`、`shared_buffers=128MB`、`synchronous_commit=on`),数据在 docker 卷上 |
| Redis / NATS | Redis 7.4.12(AOF 开)/ NATS 2.10 JetStream |
| im-server | Rust release 构建(rustc 1.100.1),`RUST_LOG=warn`,nofile 1048576,somaxconn 65535 |
| pay-service | Java 21(eclipse-temurin 21 JRE),`-XX:MaxRAMPercentage=75`,Hikari 连接池 10(默认值,未改) |
| 压测客户端 | `bench/payim-bench`(Rust,tokio)与 `scripts/loadtest-conn`,以容器方式跑在**同一个虚拟机、同一个 docker 网络**里 |

**限制(读数字前必须知道):**

1. 被测服务、PostgreSQL/Redis/NATS 和压测客户端**共用同一台 4 vCPU / 6 GB 的虚拟机**。客户端本身也吃 CPU 和内存,所有吞吐数字都偏保守,不能当作服务器上的结果,也不能直接和 §9 的设计目标(参考硬件 8 vCPU / 16 GB / NVMe)比。
2. 网络是 docker bridge 内部回环,没有真实网卡、没有跨机延迟。延迟数字只代表"服务本身 + 本机网络栈"。
3. PostgreSQL 是镜像默认参数,没有调优;磁盘是虚拟机里的虚拟盘。
4. 每个数据点只跑了一次(20~30 秒稳态 + 5~10 秒预热),没有多次取平均。§3.3 的一个点重跑过,两次差异很大,已如实列出。
5. 资源采样:每秒读一次容器 cgroup 的 `cpu.stat`/`memory.current`,CPU 以"1 核 = 100%"计;im-server 的 RSS/fd 读 `/proc/1/status`。PG 连接数取 `pg_stat_activity`。

## 2. im-server 连接压测

方法:`bench/scripts/conn-ramp.sh`。每一级重建 im-server(内存存储,排除 PG 影响),每个客户端容器最多 5 万连接(单源 IP 的临时端口 1024~65535),多级用多个客户端容器(多个源 IP)。每个连接:建 TCP → WebSocket 握手 → `AuthReq`(HS256 开发令牌)→ 收到 `AuthResp` 计为成功;之后每 25 s 一次 Ping,保持 30 s 后统一关闭。客户端爬升速率 3000 连接/s/容器。

### 2.1 结果(优化后,即当前代码)

| 目标连接数 | 鉴权成功 | 成功率 | 握手+鉴权 P50 / P90 / P99(ms) | 服务端 RSS(MB) | 每连接 RSS | 服务端 fd 峰值 | 服务端 CPU 爬升期 / 保持期(1 核=100%) | 保持期掉线 |
|---|---|---|---|---|---|---|---|---|
| 1,000 | 1,000 | 100% | 0.3 / 0.9 / 6.9 | 25.9 | 18.0 KB | 1,011 | 9.1% / 1.2% | 0 |
| 5,000 | 5,000 | 100% | 0.4 / 0.9 / 3.5 | 92.3 | 17.6 KB | 5,011 | 35.7% / 3.6% | 0 |
| 10,000 | 10,000 | 100% | 0.4 / 0.8 / 7.3 | 175.4 | 17.5 KB | 10,011 | 41.5% / 4.7% | 0 |
| 20,000 | 20,000 | 100% | 0.4 / 0.8 / 2.1 | 341.7 | 17.5 KB | 20,011 | 46.3% / 9.7% | 0 |
| 50,000 | 50,000 | 100% | 0.6 / 358.0 / 613.0 | 838.8 | 17.4 KB | 50,011 | 25.5% / 24.3% | 0 |
| **100,000** | **100,000** | **100%** | 0.6 / 825.7 / 1973.6 | **1668.3** | **17.4 KB** | 100,011 | 28.0% / 37.3% | **0** |
| 150,000 | 149,938 | 99.96% | 0.7 / 2255.6 / 4516.6 | 2432.1(峰值 2497.5) | 16.9 KB | 149,949 | 39.3% / 53.1% | **149,938(全部)** |

- 每连接 RSS = (保持期 RSS 中位数 − 空载 RSS 8.6 MB)/ 成功连接数。fd 增量与连接数一一对应。
- 延迟列取多个客户端里最差的那个客户端的分位数。
- 保持期 CPU 主要是心跳:10 万连接、25 s 心跳 ≈ 4000 Ping/s,im-server 约 0.37 核。

**10 万连接:实测达到**,100% 鉴权成功,保持 30 s 内 0 掉线,进程 RSS 1.63 GiB。

**15 万连接:失败**。im-server 在约 15 万连接时被虚拟机内核 OOM killer 杀掉(`dmesg`:`Out of memory: Killed process (im-server) anon-rss:2555896kB`),所有连接断开,容器随后被 compose 重启。原因是虚拟机总内存 6 GB:im-server 约 2.5 GB,加上 3 个客户端容器各约 0.74 GB(合计约 2.2 GB)、PostgreSQL/NATS 和内核 socket 缓冲。**限制因素是虚拟机内存(客户端与服务端共用),不是端口或 fd**。

### 2.2 握手延迟在 5 万连接以上变差

P50 一直在 1 ms 以内,但 5 万级起 P90/P99 升到数百毫秒到秒级。日志显示每个客户端前约 3 万个连接按设定速率(3000/s)建立,之后明显变慢(5 万级:前 3 万连接 10 s,后 2 万用了 26 s;10 万级两个客户端各 84 s)。服务端 CPU 此时只有 25%~40%。**根因未定位**。推测是客户端侧:同一源 IP 到同一目标的临时端口占用超过一半后,Linux `connect()` 选端口要扫描更多已用端口;要确认需要在客户端做 perf 或换更多源 IP,本次没做。

### 2.3 优化 1:每连接内存(im-server)

| 指标(同条件) | 优化前 | 优化后 | 变化 |
|---|---|---|---|
| 每连接 RSS(2 万连接) | 24,701 B | 17,460 B | −29% |
| 每连接 RSS(10 万连接) | 24,170 B | 17,403 B | −28% |
| 10 万连接 RSS | 2313.6 MB | 1668.3 MB | −645 MB |
| 10 万连接 握手 P50 / P99 | 0.8 / 2141.9 ms | 0.6 / 1973.6 ms | 持平(差异在单次波动范围内) |

依据与改动(`im-server/src/core/adapter.rs`):

- 先排除了 glibc malloc 多 arena 碎片的假设:`MALLOC_ARENA_MAX=2`(`bench/experiments/arena2.yml`)下 2 万连接每连接 24,648 B,与默认的 24,701 B 没有区别。
- 每个连接除了网关自己的 task,`CoreDispatcher::on_connect` 还 spawn 一个 worker task,带一个 `mpsc::channel::<Frame>(256)`。tokio 的 mpsc 按 32 槽一块分配,元素直接是 `Frame` 时一块就是 32 × `size_of::<Frame>()`;worker task 的 future 体积等于它 `.await` 的最大子 future(`handle()` 里包含发送、同步、撤回等全部分支的状态机),每个空闲连接都为它付内存。
- 改为队列元素 `Box<Frame>`,并对 `connect_hints()`/`handle()` 两个子 future 用 `Box::pin`。行为不变,只是在处理一帧时多一次堆分配。

### 2.4 外推(不是实测)

> **以下为外推**:按实测的约 17.4 KB/连接(仅进程 RSS,不含内核 socket 缓冲),20 万空闲连接的 im-server 进程约需 3.4 GB。本环境无法验证,因为客户端和服务端要共用 6 GB 虚拟机。要实测 20 万,需要把客户端放到另一台机器,或给虚拟机 ≥ 10 GB 内存。

## 3. 消息吞吐与延迟

方法:`bench/scripts/msg-bench.sh` + `payim-bench msg|group`。

- **单聊**:5000 对用户(1 万条 WebSocket 连接),每对 A 向 B 发文本(32 字节载荷),总发送速率固定(开环,均匀分布到 5000 个发送者)。ack 延迟 = 发出 `SendMsgReq` 到收到 `SendMsgAck`;端到端延迟 = 发出到对端收到 `PushMsg`(时间戳写在消息里,发送和接收在同一进程,同一单调时钟)。预热 5 s 不计入,计时 20 s。
- 存储两种模式:`IM_STORE=memory`、`IM_STORE=postgres`(每条消息一个 PG 事务,`synchronous_commit=on`)。
- 每个点的 client_msg_id 都是新的(否则会命中服务端去重,测到的是去重路径,见 §7)。

### 3.1 单聊,内存存储

| 目标速率(msg/s) | 实际发送 | 实际送达 | ack 错误 | 端到端 P50 / P95 / P99(ms) | im-server CPU |
|---|---|---|---|---|---|
| 2,000 | 2,003 | 2,016 | 0 | 0.20 / 0.70 / 1.55 | 23% |
| 5,000 | 5,008 | 5,040 | 0 | 0.28 / 0.95 / 3.03 | 42% |
| 10,000 | 10,022 | 10,080 | 0 | 0.38 / 0.92 / 1.73 | 65% |
| 20,000 | 20,033 | 20,157 | 0 | 0.59 / 4.81 / 30.04 | 97% |
| 40,000 | 39,963 | 40,161 | 0 | 1.41 / 16.4 / 59.22 | 126% |

(送达略大于发送,是因为送达计数包含计时窗口结束后 3 s 收尾期收到的消息。)内存模式 4 万 msg/s 仍能跟上,P99 59 ms;再往上没有测,压测客户端和服务端在同一个 4 核虚拟机里争 CPU。

### 3.2 单聊,PostgreSQL 存储(优化 2 前后)

| 目标速率 | 优化前:端到端 P50 / P95 / P99(ms) | 优化前:送达/s | 优化后:端到端 P50 / P95 / P99(ms) | 优化后:送达/s | 优化后 im / PG CPU |
|---|---|---|---|---|---|
| 1,000 | 1.00 / 1.72 / 3.24 | 1,008 | 0.80 / 1.53 / 3.08 | 1,008 | 27% / 32% |
| 2,000 | 1.10 / 22.71 / 142.01 | 2,016 | 0.68 / 1.38 / 2.78 | 2,016 | 40% / 47% |
| 4,000 | **1891.72 / 3690.59 / 3845.26(已饱和)** | 4,030 | 0.76 / 2.15 / 11.17 | 4,033 | 57% / 73% |
| 8,000 | 7009.94 / 10094.0 / 10331.14(饱和) | 5,661 | 5.59 / 155.93 / 241.26 | 8,064 | 90% / 140% |
| 12,000 | 未测 | | 4258.03 / 6289.81 / 6687.37(饱和) | 10,127 | 99% / 160% |

- 判定"饱和":送达速率跟不上发送速率,或延迟随时间持续增长(P50 到秒级)。
- **优化前可持续约 2000 msg/s,优化后可持续约 8000 msg/s**(8000 时 P50 5.6 ms、P99 241 ms;4000 时 P99 11 ms)。12000 时饱和。
- 饱和时 im-server 约 1 核、PostgreSQL 约 1.6~1.8 核,加上压测客户端,4 核虚拟机已用满。PG 活跃连接平均只有 4~5 个(池上限 20),连接池不是瓶颈。

**优化 2:单条消息落库的语句数(`im-server/src/core/pg.rs`)**

依据:优化前 4000 msg/s 时 PG 用 1.66 核、im-server 0.92 核就饱和,而每条消息的事务里有 8~9 次往返:`INSERT conversation ON CONFLICT` → `SELECT max_seq ... FOR UPDATE` → 去重 `SELECT` → `INSERT message` → `UPDATE conversation` → 单聊 2 次 `INSERT user_conv` → 发送者 `user_conv` upsert → `COMMIT`。

改动:

1. 一条 CTE 完成"会话行 upsert 并 `max_seq+1`(行锁串行化同会话写入)+ 用返回的 seq 插入消息"。seq 在同一事务里分配,回滚则一起回滚,**仍然无空洞**。
2. 去掉事务内的去重 `SELECT`:重发由 `(sender_uid, client_msg_id)` 唯一约束拦截,违反时事务回滚,走原来就有的"唯一约束冲突 → 回查首次结果"路径(返回 `duplicated=true` 的首次 Ack)。
3. 单聊双方的会话索引和发送者已读游标合并成一条 `INSERT ... SELECT unnest(...) ON CONFLICT DO UPDATE ... WHERE read_seq < EXCLUDED.read_seq`,没有变化的行不再产生新元组。

事务内从 8~9 次往返降到 3 次(CTE、user_conv、COMMIT)。同条件下 4000 msg/s 的 PG CPU 从 1.66 核降到 0.73 核。正确性:`cargo test` 含真实 PG 的 `pg_store`(9 个)与 `core_delivery`(17 个,PG 模式)全部通过;e2e 167 项通过(含去重、seq 连续、撤回、离线同步)。

### 3.3 群聊扇出(200 人群,PostgreSQL 存储)

方法:10 个 200 人群(2000 条连接,全部在线),每群成员 0 发消息,其余 199 人接收。延迟 = 发出到每个接收者收到 `PushMsg`,每条消息有 199 个样本。

| 总发送速率(群消息/s) | 推送扇出(条/s) | 扇出延迟 P50 / P95 / P99(ms)— 优化 2 前 | 扇出延迟 P50 / P95 / P99(ms)— 优化 2 后 | im-server CPU(后) |
|---|---|---|---|---|
| 20 | 约 4,000 | 4.69 / 10.1 / 11.74 | 4.99 / 41.32 / 113.14 | 17% |
| 50 | 约 9,950 | 4.05 / 7.84 / 11.58 | 未测 | |
| 100 | 约 19,900 | 3.01 / 5.06 / 6.28 | 3.15 / 6.74 / 15.39 | 30% |
| 200 | 约 39,600 | 2.06 / 3.53 / 5.48 | 5.37 / 46.3 / 154.74 | 65% |

- 群聊落库每条消息只写一次(读扩散),推送是写扩散;20 条/s 到 200 条/s 都没有饱和,0 掉线、0 ack 错误。
- 优化 2 对群聊没有带来改善:优化后两个点的 P95/P99 反而更高。群聊每条消息只有一次落库,瓶颈在扇出,优化 2 不改扇出路径;差异更可能是单次运行的波动(本环境 CPU 与客户端共享),本次没有重复测量来确认。两组数据都保留。
- 优化前那组的"推送扇出"只有期望值的约 90%:那次复用了之前单聊压测用过的 uid,部分消息的 client_msg_id 与旧消息重复,命中去重,没有扇出(见 §7)。延迟数字来自实际收到的推送,仍然有效;优化后的那组已修正,送达 = 发送 × 199。
- 没有测 500 人群,也没有测大群(> 1000 人)降级为 `SeqNotify` 的路径。

## 4. pay-service 转账与红包

方法:`bench/scripts/pay-bench.sh` + `payim-bench transfer|redpacket`。闭环压测:C 个并发 worker,每个 worker 发完一个请求等到响应再发下一个。每个请求都签新的 JWT 和新的 `Idempotency-Key`。真实 PostgreSQL + Redis(红包库存用 Redis Lua),pay-service 连接池 10(默认)。预热 8 s 不计入,计时 20 s。

- 转账 = `POST /transfers`(创建,PENDING_CONFIRM:发送者 → 转账中间户,一个事务含分录、余额、outbox),不含确认。
- `spread`:2000 个账户随机两两转账;`hot-sender`:所有转账都从同一个账户转出;`hot-receiver`:所有转账都转给同一个账户。

### 4.1 转账(优化 3 后,即当前代码)

| 场景 | 并发 | TPS | 错误率 | P50 / P95 / P99(ms) | pay CPU | PG CPU | PG 连接 平均/峰值(活跃平均) |
|---|---|---|---|---|---|---|---|
| spread | 8 | 2,376 | 0 | 3.08 / 5.91 / 10.51 | 123% | 196% | 12 / 12(4.0) |
| spread | 32 | 2,775 | 0 | 9.72 / 24.71 / 44.94 | 108% | 228% | 12 / 12(5.5) |
| spread | 64 | 2,598 | 0 | 22.3 / 55.58 / 78.23 | 105% | 223% | 12 / 13(4.6) |
| spread | 128 | 2,350 | 0 | 49.95 / 127.67 / 172.86 | 104% | 214% | 12 / 12(3.4) |
| hot-sender | 8 | 893 | 0 | 6.12 / 24.45 / 44.08 | 60% | 116% | 12 / 13(7.7) |
| hot-sender | 32 | 980 | 0.005%(1 个 409) | 29.14 / 56.67 / 81.42 | 61% | 115% | 12 / 13(10.1) |
| hot-sender | 64 | 943 | 0 | 59.33 / 116.47 / 184.17 | 60% | 114% | 12 / 12(9.8) |
| hot-sender | 128(第 1 次) | 556 | 0.04%(4 个 500) | 132.93 / 380.06 / 3339.17 | 70% | 130% | 12 / 13(10.3) |
| hot-sender | 128(重跑) | 955 | 0 | 127.0 / 181.08 / 227.52 | 58% | 115% | 12 / 13(10.2) |
| hot-receiver | 8 | 2,081 | 0 | 3.5 / 6.72 / 10.35 | 92% | 203% | 12 / 13(4.1) |
| hot-receiver | 32 | 1,717 | 0 | 13.36 / 36.85 / 154.32 | 95% | 182% | 12 / 12(5.2) |
| hot-receiver | 128 | 2,079 | 0 | 56.54 / 145.13 / 204.46 | 100% | 216% | 13 / 13(5.4) |

- "PG 连接"是整个数据库的会话数(pay-service 池 10 + im-server 等),活跃平均是同一时刻在执行语句的会话数。
- hot-sender c128 第 1 次出现 4 个 HTTP 500:日志为 `HikariPool-1 - Connection is not available, request timed out after 5000ms (total=10, active=10, waiting=118)`,即 118 个请求排队等连接、等待超过 5 s 连接超时(`PAY_DB_CONNECTION_TIMEOUT_MS`,任务 3.1 为故障快速失败设的 5 s)。同条件重跑一次 0 错误、P99 228 ms。两次都保留;造成第 1 次长时间停顿的原因没有定位。
- hot-sender c32 的 1 个 409:压测客户端用 `uid + 纳秒时间戳` 作幂等键,同一热点 uid 的两个并发请求拿到了相同的纳秒值,被服务端当作同一幂等键、负载不同而拒绝。这是客户端的问题,不是服务端错误。
- spread 在并发 32 时 TPS 最高(约 2800),再加并发只增加排队延迟。此时 PG 约 2.2 核、pay-service 约 1 核,加上客户端,4 核虚拟机已用满。

### 4.2 优化 3:账户余额更新由乐观锁重试改为行锁(`pay-service/.../account/LedgerServiceImpl.java`)

依据:基线 hot-sender 并发 8/32/128 的 TPS 只有 431/449/453,而 PG 只用了 0.6 核、pay-service 0.33 核,CPU 明显没用满;同时池里的连接几乎都在活跃(活跃平均 8.3~10.1 / 池 10)。原实现是"读 `(balance, version)` → 应用层校验 → `UPDATE ... WHERE version=?` → 0 行则随机睡 0.05~2 ms 后重读,最多 200 次"。热点账户上,并发事务在 UPDATE 的行锁上排队;前一个提交后,后一个拿到锁时版本已变,更新 0 行,睡眠后整套重来。连接在睡眠期间仍被占着。

改动:`SELECT ... FOR UPDATE` 锁住账户行 → 应用层校验(状态、溢出、余额不得为负,与原来相同的异常)→ 无条件 `UPDATE`,一次完成、不重试。多账户仍按 id 升序加锁,不会死锁;`version` 仍自增。

| 场景(同条件) | 优化前 TPS | 优化后 TPS | 优化前 P50 / P99(ms) | 优化后 P50 / P99(ms) |
|---|---|---|---|---|
| hot-sender c8 | 431 | 893 | 17.69 / 37.22 | 6.12 / 44.08 |
| hot-sender c32 | 449 | 980 | 69.61 / 111.1 | 29.14 / 81.42 |
| hot-sender c128 | 453 | 556(第 1 次)/ 955(重跑) | 276.78 / 473.56 | 132.93 / 3339.17(第 1 次);127.0 / 227.52(重跑) |
| hot-receiver c8 | 2,006 | 2,081 | 3.49 / 13.65 | 3.5 / 10.35 |
| hot-receiver c32 | 1,973 | 1,717 | 13.81 / 61.92 | 13.36 / 154.32 |
| hot-receiver c128 | 2,066 | 2,079 | 55.13 / 203.09 | 56.54 / 204.46 |
| spread c8 | 2,652 | 2,376 | 2.73 / 8.82 | 3.08 / 10.51 |
| spread c32 | 3,077 | 2,775 | 9.24 / 33.51 | 9.72 / 44.94 |
| spread c64 | 2,616 | 2,598 | 21.84 / 83.76 | 22.3 / 78.23 |
| spread c128 | 2,341 | 2,350 | 50.05 / 171.38 | 49.95 / 172.86 |
| 多红包并发领取(400 个红包 × 100 份,c128) | 521.5 | 1,021.5 | 237.94 / 464.98 | 119.59 / 248.37 |

- 热点转出账户 TPS 约翻倍;多红包并发领取(每个红包的中间户是热点账户)也约翻倍。
- spread c8/c32 优化后低约 10%(c64/c128 持平)。两组都在 `down -v` 后的新库上运行,但每点只测了一次,这 10% 是行锁带来的开销还是单次波动,本次数据不足以判断。
- hot-receiver 优化前就有约 2000 TPS,优化前后基本持平(c32 优化后 P99 更高,单次数据)。为什么热点转入不像热点转出那样受乐观锁影响,本次没有统计重试次数,原因未确认。
- 正确性:H2 下 `mvn verify` 198 个用例:180 通过、17 跳过、1 个失败(见 §6,与本改动无关,改动前的代码同样失败);真实 PostgreSQL(`-Dspring.profiles.active=it-pg`)下 198 个:190 通过、7 跳过、1 个错误,该错误是测试与运行中的压测服务共用一个库导致 `too many clients`,单独重跑该类及账本/转账/并发相关的 36 个用例全部通过。e2e 167 项通过(含对账 CLEAN、红包不超发、余额守恒)。

### 4.3 红包抢占(Redis 库存)

| 场景 | 优化前 | 优化后 |
|---|---|---|
| 单红包突发:20 轮,每轮新建 1 个 100 份红包,500 个不同成员以并发 128 同时抢 | 1,196 次请求/s;有效领取 2000 / 应有 2000,**超发 0**;P50 / P95 / P99 70.11 / 286.44 / 505.37 ms | 1,488 次请求/s;有效 2000 / 2000,**超发 0**;P50 / P95 / P99 60.89 / 217.77 / 366.59 ms |
| 已抢空红包持续请求(c128,10 s;请求走"已领过返回首次金额 / 已抢完 409") | 3,317 次请求/s,P99 128.55 ms | 3,033 次请求/s,P99 137.36 ms |
| 多红包并发(400 个红包,c128,20 s) | 521.5 次有效领取/s | 1,021.5 次有效领取/s |

- 单红包抢占请求量的设计目标是 ≥ 5000 次/s,本环境实测最高约 3300 次/s(拒绝路径)、约 1500 次/s(含成功领取的突发)。抢占期间 pay-service 用约 1.5~1.8 核,是瓶颈所在:每次领取都要同步调 im-server 的成员查询接口(`docs/internal-api.md` §1,按要求不缓存)、验 JWT、走 Redis Lua,成功的还要写 PG 分录。本次没有对 pay-service 做火焰图,没有进一步定位到具体方法。

## 5. 瓶颈汇总

| 压测 | 瓶颈(依据) | 是否已优化 |
|---|---|---|
| 连接数 | 虚拟机内存:15 万连接时 OOM(dmesg)。客户端与服务端共用 6 GB | 每连接内存 −28%(优化 1) |
| 连接爬升 | 5 万级以上握手 P90 变差,单客户端约 3 万连接后爬升变慢;服务端 CPU 低 | 否,根因未定位 |
| 单聊 PG | 每条消息事务 8~9 次往返,PG CPU 先饱和(4000 msg/s 时 1.66 核) | 是(优化 2),可持续吞吐约 2000 → 约 8000 msg/s |
| 单聊 PG(优化后) | 虚拟机 CPU 用满(im 约 1 核 + PG 约 1.6 核 + 客户端) | 否 |
| 热点账户转账 | 乐观锁冲突重试 + 退避睡眠,CPU 未用满、连接被占满 | 是(优化 3),约 450 → 约 950 TPS |
| 分散转账 | 虚拟机 CPU 用满(PG 约 2.2 核 + pay 约 1 核) | 否 |
| 红包抢占 | pay-service CPU(每次领取同步查询成员 + JWT + Lua) | 否(只受益于优化 3 的写入路径) |

候选但没有做的优化(都需要先有数据支撑,本次没有采集到):pay-service 连接池调大(当前热点场景活跃连接接近池上限 10,但分散场景只有 4~5 个活跃,不是瓶颈);成员查询加短 TTL 缓存(违反 `docs/internal-api.md` §1 "不能带缓存"的要求,需要先改契约);PG 参数调优(`shared_buffers`、`wal_buffers`、组提交)。

## 6. 正确性回归(优化后)

| 检查 | 结果 |
|---|---|
| `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`(im-server) | 通过 |
| `cargo test`(im-server,含 `--include-ignored`:真实 PG `IM_TEST_PG_URL`、真实 NATS) | 125 个用例全部通过 |
| `mvn verify`(pay-service,H2,含 spotless check) | 198 个:180 通过、17 跳过(真实环境用例)、**1 失败:`OutboxFaultInjectionTest.failureBeforeDeliveryRetriesWithBackoffThenSucceeds`**。在未修改的 HEAD(0d12af2)代码上单独运行同样失败(`expected: 1 but was: 0`,第 179 行),与本次改动无关,原因未查。`spotless:check` 单独执行通过 |
| `mvn verify -Dspring.profiles.active=it-pg`(真实 PG) | 198 个:190 通过、7 跳过,1 个因共用库连接数满(`too many clients`)报错;该类与账本/转账/并发共 36 个用例单独重跑全部通过 |
| `e2e/run.sh`(`SKIP_UP=1`,指向 payim-perf 全新环境,优化后的两个镜像) | 167 通过,0 失败 |

## 7. 局限与未验证项

- **测试环境**:客户端与服务端共用 4 vCPU / 6 GB 虚拟机,所有吞吐偏保守;不是服务器结论。
- 每个点只测一次,没有置信区间;hot-sender c128 两次结果相差很大。
- **20 万连接**未测(内存不够);15 万连接失败于 OOM。§2.4 的 20 万内存需求是外推。
- 连接压测是空闲连接(只有心跳),没有测"10 万连接 + 1% 活跃"混合负载。
- 握手延迟在 5 万级以上变差的根因未定位。
- 消息持久化目标 ≥ 2 万条/s:本环境实测可持续约 8000 msg/s(PG 模式),未达到;12000 时饱和。
- 500 人群、大群 `SeqNotify` 降级、离线同步(`SyncReq`)、已读回执、撤回在压力下的表现都没测。
- 转账只测了创建,没有测"创建 + 确认"的完整链路(压测客户端支持 `--confirm`,未运行)。
- **资金事件 → 聊天卡片延迟(outbox → NATS → im-server)没有压测**,README 里该行仍为单次观测值。
- 没有做火焰图(没有在镜像里装 perf/async-profiler);瓶颈判断依据是 CPU/连接池采样、日志和代码路径,不是 profile。
- 压测客户端的已知缺陷:幂等键用纳秒时间戳,同 uid 并发时偶发重复(§4.1 的 1 个 409);早期一组群聊复用了旧 uid 导致约 10% 消息命中去重(§3.3),已修正但没有重跑那组基线。
- `docs/real-env-verification.md` 里"1000 线程抢红包约 14 秒"是正确性测试耗时,不是本报告的吞吐数据。

## 8. 复现

前提:Docker + docker-compose 可用。本机用的 Colima:

```bash
export PATH=/opt/homebrew/bin:$PATH DOCKER_HOST=unix://$HOME/.colima/default/docker.sock
cd pay-im
bench/scripts/build-images.sh                                                   # im-server / pay-service / 压测客户端镜像
LEVELS="1000 5000 10000 20000 50000 100000" HOLD=30 bench/scripts/conn-ramp.sh  # §2
STORE=memory PAIRS=5000 RATES="2000 5000 10000 20000 40000" DURATION=20 bench/scripts/msg-bench.sh   # §3.1
STORE=postgres FRESH=1 PAIRS=5000 RATES="1000 2000 4000 8000 12000" DURATION=20 bench/scripts/msg-bench.sh  # §3.2
MODE=group STORE=postgres GROUPS_N=10 MEMBERS=200 GRATES="20 100 200" DURATION=20 bench/scripts/msg-bench.sh  # §3.3
MODES="spread hot-sender hot-receiver" CONCS="8 32 64 128" DURATION=20 WARMUP=8 bench/scripts/pay-bench.sh   # §4
python3 bench/scripts/show-msg.py bench/results/msg/*/results.jsonl
python3 bench/scripts/show-pay.py bench/results/pay/*/results.jsonl
docker-compose -f deploy/docker-compose.yml -f bench/docker-compose.perf.yml --env-file deploy/.env.example -p payim-perf down -v
```

或一键:`bench/run-all.sh`(`QUICK=1` 为冒烟)。原始数据目录:

| 数据 | 目录 |
|---|---|
| 连接,优化前 / 后 | `bench/results/conn/base/`、`bench/results/conn/opt/` |
| 单聊内存 | `bench/results/msg/base-memory-single/`、`bench/results/msg/base2-memory-single/` |
| 单聊 PG,优化前 / 后 | `bench/results/msg/base-postgres-single/`、`bench/results/msg/opt1-postgres-single/` |
| 群聊,优化前 / 后 | `bench/results/msg/base-postgres-group/`、`bench/results/msg/opt1-postgres-group/` |
| 转账/红包,优化前 | `bench/results/pay/base-spread/`、`bench/results/pay/base-hot-rp/`、`bench/results/pay/base-rp/` |
| 转账/红包,优化后 | `bench/results/pay/opt-transfer/`、`bench/results/pay/opt-hot-rerun/`、`bench/results/pay/opt-hotrecv-rp/` |

## 9. 曲线

10 万连接以内,im-server 进程 RSS 与连接数(优化后,实测点):

```mermaid
xychart-beta
    title "im-server RSS (MB) vs 连接数(优化后)"
    x-axis ["1k", "5k", "10k", "20k", "50k", "100k", "150k*"]
    y-axis "RSS (MB)" 0 --> 2600
    line [25.9, 92.3, 175.4, 341.7, 838.8, 1668.3, 2432.1]
```

\* 150k 一级在保持期被 OOM 杀掉,RSS 是被杀前的采样。

单聊 PG 模式端到端 P99(ms)与发送速率,优化前后(饱和点 P99 为秒级,图中截断到 1000 ms):

```mermaid
xychart-beta
    title "单聊 PG 端到端 P99 (ms),截断到 1000"
    x-axis ["1000", "2000", "4000", "8000"]
    y-axis "P99 (ms)" 0 --> 1000
    line [3.24, 142.01, 1000, 1000]
    line [3.08, 2.78, 11.17, 241.26]
```

第一条线是优化前(4000、8000 实际为 3845 ms、10331 ms),第二条是优化后。
