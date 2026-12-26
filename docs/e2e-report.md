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

- 只验证了单聊红包(FIXED,1 个);拼手气红包、群红包、转账端到端、红包过期退回未在容器环境跑。
- 对账在一次联调数据上为 CLEAN;未造差错场景(差错路径只有单元测试覆盖)。
- im-server 的 postgres 存储仅在本流程下验证,未做重启后消息保留和多实例验证;NATS 未验证宕机恢复。
- 只用 HS256 开发密钥;ES256/RS256 公钥文件模式未在容器里验证。
- 压测、`restart: unless-stopped` 的故障自愈未验证。
