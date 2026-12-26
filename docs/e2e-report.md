# 端到端联调报告(任务 3.1)

日期:2026-12-26。一键运行:`e2e/run.sh`(起全套 -> 跑测试 -> `down -v` 清理)。

## 1. 环境

| 项 | 内容 |
|---|---|
| 容器运行时 | macOS + Colima(Docker 无 buildx,使用经典构建器) |
| 编排 | `deploy/docker-compose.yml`,项目名 `payim-e2e`,宿主机端口 25432/26379/24222/28222/28080/28081 |
| 基础设施 | postgres:16-alpine、redis:7-alpine、nats:2.10-alpine(JetStream) |
| im-server | Rust 多阶段镜像(rust:1-bookworm 构建,debian:bookworm-slim 运行,非 root),`IM_STORE=postgres`、`IM_NATS_URL`、`IM_PAY_BASE_URL` |
| pay-service | Maven 多阶段镜像(temurin 21),`payim.eventbus=nats`、`payim.outbox.relay.enabled=true`、`payim.redpacket.stock=redis`、真实 PostgreSQL(`pay` schema)、对账接口开启 |
| 启动顺序 | 三个基础设施通过健康检查后才启动两个服务;服务各有 HTTP 健康检查,`up --wait` 等待全部 healthy |
| 密钥 | 开发假密钥在 `deploy/.env.example`(JWT HS256 共享密钥、两把内部密钥);`.env` 被忽略,不提交 |

## 2. 取舍:注册/登录

后端没有注册/登录接口(web-demo 用的是 mock)。没有新增账号服务。e2e 用开发共享密钥签发 HS256 JWT(claims 与两个服务验签一致:`sub`、`did`、`exp`、`aud`、`jti`;im 的 aud 为 `payim-im`,pay 的为 `payim-pay`)。理由:账号体系属于独立模块,在联调里临时造一个会与真实方案分叉;JWT 验签链路(含伪造令牌被拒)已被真实覆盖。生产的签发方(ES256/RS256)仍是未实现项。

## 3. 步骤与结果(22 项,全部通过)

| # | 步骤 | 结果 |
|---|---|---|
| 1 | 两个服务健康检查 | 通过 |
| 2 | 签发 JWT 并通过 im-server 鉴权;伪造 JWT 返回 401 | 通过 |
| 3 | A 加 B 好友(HTTP `/v1/friends`),B 的列表含 A | 通过 |
| 4 | WebSocket 单聊:A 发文本,seq=1,B 收到推送 | 通过 |
| 5 | A 充值 100000 分,余额 +100000 | 通过 |
| 6 | A 创建红包(pay-service),返回 `payOrderNo=RP<id>`,余额 -1000(冻结) | 通过 |
| 7 | A 经 IM 发红包消息:im-server 调 pay-service bind 成功,seq=2,B 收到推送 | 通过 |
| 8 | 非会话成员 C 抢红包被拒(4xx,成员资格走 im-server 内部接口) | 通过 |
| 9 | B 抢红包得 1000 分;重复抢幂等(`firstTime=false`) | 通过 |
| 10 | 余额:B +1000,A 无多扣多退 | 通过 |
| 11 | 红包被领取事件经 outbox -> NATS JetStream -> im-server,A 收到 `RED_PACKET_EVENT`,领取人/金额正确 | 通过 |
| 12 | `/internal/reconcile/run` 无密钥 403;带密钥 `status=CLEAN`、`diffCount=0` | 通过 |

耗时:业务链路本身 0.9~1.1 秒(各步骤毫秒级,创建红包约 290 ms、事件到达约 290 ms)。整条命令 `e2e/run.sh`(镜像已缓存):约 90 秒(含容器启动等待、编译 e2e 客户端、清理);首次冷构建两个镜像约 15 分钟(下载依赖,走代理)。

落库核对(运行后抽查):Redis 有红包库存键;PostgreSQL 的 `im` schema 7 张表、`pay` schema 12 张表;`pay.outbox` 的事件全部已发布。

## 4. 发现的问题与修复

1. **pay-service 缺 Redis 客户端,`payim.redpacket.stock=redis` 无法启动。** pom 只依赖 `spring-data-redis`,没有 Lettuce 和自动配置,不会产生 `StringRedisTemplate`,启动报 "requires a StringRedisTemplate bean"。单元测试用假实现所以没暴露。修复:改依赖 `spring-boot-starter-data-redis`(`pay-service/pom.xml`)。
2. **两个服务共用一个库时 pay-service 启动失败。** im-server 的 sqlx 在 `public` 建 `_sqlx_migrations`,Flyway 发现 `public` 非空且无历史表,拒绝迁移。修复:compose 里让 pay-service 独占 `pay` schema(`currentSchema=pay`、`SPRING_FLYWAY_SCHEMAS/DEFAULT_SCHEMA=pay`),与 `application-prod.yml` 的做法一致。
3. **compose 初始化挂载了 `docs/ledger-schema.sql`,会与 Flyway 的 `V1__ledger_core.sql` 重复建表。** 已移除该挂载并注明原因(该文件是设计稿)。
4. 本机 Docker 无 BuildKit:Dockerfile 不使用 `--mount=type=cache` 和 `# syntax`,用经典构建器可构建(代价是没有依赖缓存层,冷构建慢;`mvn dependency:go-offline` 单独成层)。
5. e2e 客户端的 `platform` 必须是协议允许的值(如 `web`),`unknown platform` 会被拒;属于客户端用法,不是服务缺陷。

## 5. 单元测试

- `cargo test`(im-server):全部通过(48 + 16 + 19 + 5 + 8 + 9 个,另有 6 个 ignored)。
- `mvn verify`(pay-service):197 个测试,0 失败,0 错误(依赖变更后重跑)。

## 6. 未验证 / 限制

- (已在第 7 章补测)群红包、拼手气、转账端到端、过期退回、对账差错场景。
- im-server 的 postgres 存储仅在本流程下验证,未做重启后消息保留和多实例验证;NATS 未验证宕机恢复。
- 只用 HS256 开发密钥;ES256/RS256 公钥文件模式未在容器里验证。
- 压测、`restart: unless-stopped` 的故障自愈未验证。

## 7. 补充场景(群红包、转账、过期退回、对账差错、消息面)

日期:2026-12-26。同一个 `e2e/run.sh` 在基础链路之后继续跑 `e2e/src/scenarios.rs`,同一套容器(PostgreSQL 16、Redis 7、NATS JetStream、真实 im-server 与 pay-service)。需要宿主机能执行 `docker exec <项目名>-postgres-1 psql`(场景 5 和过期场景直接改库);容器名可用 `E2E_PG_CONTAINER` 覆盖。

结果:**167 项全部通过**(基础 22 项 + 补充 145 项),整套约 11 秒(镜像已缓存)。

### 7.1 场景结果

| 场景 | 验证内容 | 项数 | 结果 |
|---|---|---|---|
| (1) 群红包 | 建群(发送者 + 6 人);非群成员往群里发红包被拒 403;总额 < 个数、`EXCLUSIVE` 类型被拒;拼手气 100.00 元 x 5 份:6 个成员 + 1 个非成员**并发**抢,恰好 5 人成功、1 人 409、非成员 403;5 份之和 = 10000、每份 >= 1 分;成员余额增量合计 +10000、发送者 -10000;中间户(PG 直查)归零;状态 FINISHED;领取记录 5 条;领完后没抢到的人、发送者、已领的人再抢都不再入账;群会话收到 5 条 CLAIMED + 1 条 FINISHED 事件且无重复;普通(FIXED)3 份各 1000,第 4 人被拒;被移出群的成员领取被拒(成员关系实时查询);IM 绑定的拒绝:类型/个数/金额/会话不一致(4002)、非创建人发(4001);同 `client_msg_id` 重发返回首次结果 | 34 | 全部通过 |
| (2) 单聊红包 | 单聊拼手气(1 份)、普通红包;单聊个数 > 1 被拒;发送者不能抢自己的;第三人被拒;重复抢不再入账;领取事件到达发送者。**专属红包**:系统不支持(`kind=EXCLUSIVE` 创建 400;`exclusive_uid` 非 0 和旧 `kind=3` 的 IM 消息都被 bind 拒绝 4002) | 12 | 全部通过 |
| (3) 转账 | 发起(PENDING_CONFIRM,冻结在中间户)、同幂等键重放返回同一笔且不重复扣款、同键不同金额 409、余额不足 422、转给自己/金额 0 被拒、非当事人查询 404;IM 转账消息绑定(金额/收款人不一致 4002、发到群被拒、非创建人 4001、重复 `client_msg_id` 幂等、同笔再绑第二条消息 4001、不可撤回);确认到账(非收款人 403、重复确认幂等、已完成不能再拒收);拒收、发送者撤销(各自权限、`EXPIRED` 不对外开放、已退回不能再确认或再绑消息);到账/拒收/撤销事件(TRANSFER_EVENT)双方都收到 | 34 | 全部通过 |
| (4) 过期退回 | 红包:把 `expire_at` 改到过去,调 `POST /internal/v1/expire/run`:状态 EXPIRED,剩余 2000 退回发送者(已领 1000 不退),中间户归零,过期后再抢 409,未过期红包不受影响,重复触发不重复退款,群里所有人收到唯一一条 EXPIRED 事件(金额 2000)。转账:过期后收款人确认 409,触发后 REFUNDED/EXPIRED,资金退回,未过期那笔不受影响,幂等,双方收到 REFUNDED 事件。之后对账 CLEAN | 21 | 全部通过 |
| (5) 对账差错 | 在真实 PostgreSQL 里用 psql 篡改再恢复(见 7.3) | 12 | 全部通过 |
| (6) 消息面 | 群聊 seq/推送;多端同步(发送端的另一端收到,发送设备自己不重复收到);非群成员发消息 2003、sync 为空;重复 `client_msg_id` 返回首次结果且不重复推送、两端并发同 id 只落一条;离线后上线:`last_seq` 触发 `SeqNotify`,`SyncReq` 从 0 与增量(游标 3)拿到连续 seq,空游标返回未读会话;已读(累计、只增不减、超出截断、另一端同步、会话列表未读清零、群聊不广播、单聊对端收到已读);撤回(见 7.2);同平台重复登录旧连接收到 `Kick`;web/pc/ios 三端同时收到 | 32 | 全部通过 |

(场景 3 里 `A 余额 -5000` 等资金断言都用余额接口读取;场景 1、4、5 另直接查 PostgreSQL。)

### 7.2 发现并修复的问题

1. **撤回功能没有实现。** `proto` 里有 `RecallReq/RecallAck/RecallPush`,`docs/im-protocol.md` §7 也写了规则,但网关收到 `RecallReq` 只回 "unsupported frame",存储层没有撤回方法。修复:`im-server` 新增 `ImCore::recall`,存储层新增 `get_message` / `mark_recalled`(内存与 PostgreSQL 两个实现;`recalled=true`、内容清空、seq 不变),网关分发 `RecallReq`,经 `Pusher::push_recall` 向会话所有成员推 `RecallPush`(发送设备以外),错误码 `RECALL_TIMEOUT`(3001)/`RECALL_FORBIDDEN`(3002)/`MSG_NOT_FOUND`(3003)。规则:仅发送者、发送后 2 分钟内(`CoreConfig.recall_window_ms`)、红包/转账/系统消息不可撤回、重复撤回幂等。回归测试 `im-server/tests/core_delivery.rs::recall_rules_push_and_sync_placeholder`,e2e 在真实 PG 里验证了推送、sync 占位、幂等和红包/转账不可撤回。
2. **转账过期后资金永远退不回来。** `TransferService.refundExpired` 没有任何调用方(红包有 `RedPacketExpiryJob`,转账没有),待确认转账过期后只是不能再确认,资金一直留在托管户。修复:新增定时任务 `TransferExpiryJob`(默认每 30 秒,`payim.transfer.expiry.enabled` / `interval-ms` 可调),并新增内部触发接口 `POST /internal/v1/expire/run`(带 `X-Internal-Key`,红包与转账都处理,已写进 `docs/internal-api.md` §3)。回归测试 `pay-service/.../api/ExpiryApiTest`,e2e 场景 4 在真实环境验证。

其余场景首次运行即通过,没有发现其他缺陷。

### 7.3 对账差错场景(真实 PostgreSQL)

每次用不同的 `bizDate` 触发对账(同日重跑有限制)。篡改后核对报表里的具体账户和差额,恢复后再对账为 CLEAN。

| 篡改 | 对账报出 | 恢复后 |
|---|---|---|
| `UPDATE account SET balance = balance + 777`(用户账户) | `BALANCE_MISMATCH`,`refType=account`,`refId`=该账户 id,`diffAmount=+777`;同时 `GLOBAL_IMBALANCE`(试算不平) | -777 后 CLEAN |
| 删一条分录(先 `ALTER TABLE journal_entry DISABLE TRIGGER entry_immutable`,删完立即启用) | `UNBALANCED_JOURNAL`(凭证 id 正确);该账户 `BALANCE_MISMATCH`,差额 = 被删分录金额 | 用备份表按原 id 插回后 CLEAN |
| 已领完红包的中间户 +50 | `ESCROW_RESIDUAL`,`refType=red_packet`,`refId`=红包 id,`diffAmount=+50` | -50 |
| OPEN 红包 `remaining_amount` 改成 1999(总额 2000) | `PACKET_AMOUNT_MISMATCH`(差额 -1)和 `ESCROW_MISMATCH` | 改回 2000 |

篡改只在 e2e 自己创建的数据上做,每步恢复;最后一次对账(整套场景之后)为 CLEAN、0 差错,CSV 报表可下载。

### 7.4 本章未验证项

- **撤回超时(2 分钟)只有单元测试**(用手动时钟),e2e 没等 2 分钟。**群主撤回他人消息未实现**:`ImCore` 拿不到群主信息,目前只有发送者能撤回(协议 §7 写的群主/管理员撤回另行实现)。
- **支付事件消息的 `ref_msg_id` 为空**:红包/转账事件没有带回原消息的 `msg_id`(pay-service 事件载荷不含,im-server 的 `ConvResolver` 是空实现)。客户端目前只能靠 `biz_id` 关联原卡片。
- 过期场景靠 psql 改 `expire_at` + 手动触发接口,没有等真实 TTL 到期(定时任务本身有单元测试和 30 秒周期,联调中未观察到它先于手动触发执行)。
- 专属红包不存在,只验证了被明确拒绝。
- 对账差错只覆盖 4 类(余额、凭证不平、中间户残留、红包金额),`DUPLICATE_*`、`ORPHAN_ESCROW`、`ESCROW_MISSING` 等仍只有单元测试。
- 离线推送(APNs 等)、多实例 im-server、大群降级为 `SeqNotify` 在容器环境仍未验证;并发抢红包只测了 7 路,压测未做(任务 3.2)。
- 单聊没有校验好友关系(加好友只是联系人列表,发消息/红包不要求),按现有设计未改。
