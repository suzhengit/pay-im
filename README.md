# PayIM

带支付能力(转账、红包)的开源 IM 系统:IM 实时层用 Rust,支付层用 Java 21 / Spring Boot 3,账本是 PostgreSQL 复式记账,资金事件经 Transactional Outbox 与 NATS JetStream 送达聊天。

> 状态:核心链路已在容器环境中端到端跑通(见[验证结果](#验证结果))。压测(任务 3.2)尚未做,生产就绪度见[已知限制](#已知限制)与[安全说明](#安全说明)。

## 目录

- [架构](#架构)
- [快速启动](#快速启动)
- [核心设计亮点](#核心设计亮点)
- [验证结果](#验证结果)
- [压测结果](#压测结果)
- [目录结构](#目录结构)
- [安全说明](#安全说明)
- [已知限制](#已知限制)
- [路线图](#路线图)
- [许可证](#许可证)

## 架构

IM 层不碰资金,支付层不管连接。客户端用 WebSocket(二进制 Protobuf 帧)连 IM 层,用 HTTPS REST 直连支付层;资金事件由支付层经 outbox 异步送到 IM 层,生成聊天里的红包/转账卡片。下图与 [docs/architecture.md §2.3](docs/architecture.md) 相同。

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

说明:图是设计图。当前实现中,两个服务之间的同步调用(绑定支付单、查会话成员)用带 `X-Internal-Key` 的内部 HTTP 接口,契约见 [docs/internal-api.md](docs/internal-api.md),不是 gRPC。已实现的接口与协议细节见 [docs/im-protocol.md](docs/im-protocol.md)。

## 快速启动

### 一键启动全套服务

需要 Docker 与 docker compose(`docker-compose` 亦可)。以下命令对照 [deploy/docker-compose.yml](deploy/docker-compose.yml) 与 [e2e/run.sh](e2e/run.sh)。

```bash
cp deploy/.env.example deploy/.env      # 全是开发用假密钥,不要用于真实环境
docker compose -f deploy/docker-compose.yml --env-file deploy/.env up --build -d --wait
```

将启动 PostgreSQL 16、Redis 7、NATS 2.10(JetStream)、im-server、pay-service;表结构由服务启动时自动迁移(pay-service 用 Flyway,`pay` schema;im-server 用 sqlx,`im` schema)。默认宿主机端口:

| 服务 | 端口 | 健康检查 |
|---|---|---|
| im-server | 8080(HTTP + `/ws`) | `GET /health` |
| pay-service | 8081 | `GET /actuator/health` |
| PostgreSQL / Redis / NATS | 5432 / 6379 / 4222(监控 8222) | |

端口可用环境变量覆盖(`IM_PORT`、`PAY_PORT`、`POSTGRES_PORT`、`REDIS_PORT`、`NATS_PORT`)。首次构建两个镜像在作者的环境中约 15 分钟([docs/e2e-report.md §3](docs/e2e-report.md)),镜像不依赖 BuildKit。停止并清理:

```bash
docker compose -f deploy/docker-compose.yml --env-file deploy/.env down -v
```

注意:后端目前没有注册/登录接口。服务只验证 JWT,开发环境使用 `deploy/.env` 里的 `JWT_DEV_HS256_SECRET` 自行签发 HS256 令牌(`aud` 需含 `payim-im` 与 `payim-pay`,`did` 与登录设备一致),签发脚本见 [docs/security-review.md §4.2](docs/security-review.md)。生产应改用 ES256/RS256 公钥文件。

### 一键端到端验证

```bash
e2e/run.sh            # 起全套 -> 跑 167 项 e2e -> down -v 清理(需要 Docker 和 Rust 工具链)
KEEP=1 e2e/run.sh     # 结束后保留环境
```

该脚本使用 `payim-e2e` 项目名和 2xxxx 端口,与上面的默认环境互不冲突。故障注入验证见 [e2e-chaos/README.md](e2e-chaos/README.md)(`e2e-chaos/run.sh`)。

### Web 演示客户端

```bash
cd web-demo
npm install
npm start        # 同时启动 mock-server(:8787)与 Vite(:5173)
```

打开 <http://127.0.0.1:5173>,用 `alice` / `123456` 登录;另开无痕窗口用 `bob` / `123456` 登录即可互聊。好友 Carol 是机器人。更多说明见 [web-demo/README.md](web-demo/README.md)。

| 登录 | 聊天 | 发红包 | 领取后 |
|---|---|---|---|
| ![登录](web-demo/screenshots/01-login.png) | ![聊天](web-demo/screenshots/02-chat.png) | ![发红包](web-demo/screenshots/03-send-redpacket.png) | ![领取后](web-demo/screenshots/04-redpacket-claimed.png) |

**演示客户端的后端大部分是 mock**(`web-demo/mock-server`,数据存内存,重启即清空):

| 能力 | 状态 |
|---|---|
| 注册 / 登录 / 好友列表 | mock |
| WebSocket 网关(同一份 protobuf 协议) | mock(协议同构) |
| 红包创建 / 领取 | mock |
| 余额、充值 | 默认 mock;设置 `PAY_SERVICE_URL` 后转发到真实 pay-service |
| 红包过期退回、群聊、已读、撤回 | 演示客户端未实现 |

切到真实 pay-service 后,余额来自真实账本,红包扣款与入账仍在 mock 里,二者不联动。真实服务的红包、转账、群聊等能力由 `e2e/` 覆盖,而不是由演示客户端覆盖。

## 核心设计亮点

### 消息与资金的一致性:Outbox + JetStream + 幂等消费

资金变动与"写 outbox 事件"在同一个 PostgreSQL 本地事务内提交;中继器用租约抢占、发布到 NATS JetStream(`Nats-Msg-Id = event_id` 去重),发布成功后标记 `PUBLISHED`。im-server 消费端在落库成功之后才 ack,并按业务键幂等落库。传输层是至少一次,端到端效果是恰好一次。详见 [docs/consistency.md](docs/consistency.md) 与 [docs/architecture.md §5](docs/architecture.md)。

### 红包防超发:Redis Lua 预扣 + 数据库兜底

领取先在 Redis 里用 Lua 原子完成"查重 + 弹出份额 + 记录领取者",挡掉绝大多数无效请求;再在数据库红包行锁内核对槽位,最后以幂等键入账。数据库是最终裁判,Redis 数据丢失时按数据库槽位重建库存。重复领取返回首次金额。详见 [docs/redpacket-design.md](docs/redpacket-design.md)。

### 复式记账与对账

金额一律 `bigint`(分);每笔变动是一张借贷平衡的凭证;凭证与分录由触发器禁止更新和删除,更正只能冲正;`account.balance` 是分录的缓存,由对账校验。对账覆盖余额、凭证平衡、托管户残留、红包金额等校验项,差错有分级处理流程。详见 [docs/ledger-design.md](docs/ledger-design.md)、[docs/reconciliation.md](docs/reconciliation.md)。

### Rust 连接层设计

单 task 同时处理一个连接的读、写和定时器;连接注册表按 uid 分 256 片、每片一把读写锁;每连接下发队列有界(默认 256),写满即判定为慢消费者并以 1013 断开,重连后靠 seq + `SyncReq` 补齐。群消息存储读扩散(每条只写一份),在线推送写扩散,大群降级为 `SeqNotify`。单机 10 万连接的内存占用只有源码注释里的估算(约 6~8 KiB/连接),未实测。详见 [docs/group-fanout.md](docs/group-fanout.md)、[docs/im-protocol.md](docs/im-protocol.md) 与 [im-server/src/gateway/registry.rs](im-server/src/gateway/registry.rs)。

## 验证结果

数字以对应报告为准;每一项只代表该报告描述的环境(单机、单实例、Colima)。

| 验证项 | 结果 | 来源 |
|---|---|---|
| im-server 单元/集成测试(`cargo test`) | 全部通过:49 + 17 + 19 + 5 + 8 + 9 + 11 个,另有 6 个需真实 nats-server 的 ignored | [docs/chaos-report.md §6](docs/chaos-report.md) |
| pay-service 测试(`mvn verify`,默认 H2) | 197 个,0 失败 0 错误 | [docs/e2e-report.md §5](docs/e2e-report.md) |
| pay-service 测试切到真实 PostgreSQL 16(`it-pg` profile) | 196 通过 / 0 失败 | [docs/real-env-verification.md](docs/real-env-verification.md) |
| 真实 Redis 7 + Lua:1000 人抢 100 个红包、Redis 数据丢失后重建 | 通过 | [docs/real-env-verification.md §2](docs/real-env-verification.md) |
| im-server 对真实 PostgreSQL(迁移、seq 并发、去重、离线拉取) | 通过(修复 1 个死锁) | [docs/real-env-verification.md §3](docs/real-env-verification.md) |
| 真实 NATS JetStream:pay-service 发布 5/5,im-server 消费 6/6 | 通过(2 个需重启服务端的用例在容器模式下未跑) | [docs/real-env-verification.md §4](docs/real-env-verification.md) |
| 端到端联调 e2e(真实 PG/Redis/NATS + 两个服务) | 167 项全部通过(基础 22 + 补充 145) | [docs/e2e-report.md](docs/e2e-report.md) |
| 故障与恢复(混沌),7 个场景 | 154 项全部通过 | [docs/chaos-report.md](docs/chaos-report.md) |

上述验证发现并修复过的真实缺陷,例如 Redis 客户端缺失、两服务共库时 Flyway 拒绝启动、撤回与转账过期退回未实现、NATS 不可用时 SIGTERM 退不出来、事务外调用托管户方法在 PostgreSQL 上失败,都记录在各报告的"发现的问题与修复"一节。

各报告自己列出的未验证项,摘要如下(完整内容见原文):

- 只验证了单机单实例;多实例 outbox 中继、多个 im-server 的行为未测。
- 未注入网络分区、慢网络、磁盘满、PG 主从切换;Redis 集群/Sentinel、PG 重启后容器 IP 变化未测。
- 对账差错只在真实 PG 上覆盖 4 类;`DUPLICATE_*`、`ORPHAN_ESCROW`、`ESCROW_MISSING` 仍只有单元测试。
- 离线推送(APNs 等)、大群降级在容器环境未验证;并发抢红包的 e2e 只测了 7 路(1000 人规模见真实 Redis 测试)。
- 撤回超时(2 分钟)只有单元测试;群主撤回他人消息未实现。
- 未做依赖漏洞扫描与模糊测试。

## 压测结果

以下"实测"来自 [docs/performance-report.md](docs/performance-report.md)(任务 3.2,2026-12-29)。**测试环境是笔记本上的 Colima 虚拟机(4 vCPU / 6 GB),压测客户端与全部服务共用这台虚拟机**,数字偏保守,不能直接与"设计目标"(参考硬件 8 vCPU / 16 GB)对比。"设计目标"列来自 [docs/architecture.md §9](docs/architecture.md) 的 NFR。

| 指标 | 设计目标 | 实测 | 来源 |
|---|---|---|---|
| 单机连接烟测(10000 连接,2000/s 爬升,macOS,release 构建,单一源 IP) | | 全部鉴权成功,0 失败、0 掉线;握手+鉴权 p50 0.4 ms、p99 5.6 ms | [scripts/loadtest-conn/README.md](scripts/loadtest-conn/README.md)(2026-12-25) |
| 单机长连接数 | ≥ 10 万 | 10 万空闲连接 100% 鉴权成功、保持 30 s 0 掉线,进程 RSS 1.63 GiB(约 17 KB/连接);15 万时虚拟机内存不足,im-server 被 OOM 杀掉 | [performance-report §2](docs/performance-report.md) |
| 单聊端到端延迟 | P50 < 30 ms,P99 < 150 ms | PG 存储、5000 对用户:4000 msg/s 时 P50 0.76 ms、P99 11.17 ms;8000 msg/s 时 P50 5.59 ms、P99 241 ms | [performance-report §3.2](docs/performance-report.md) |
| 消息持久化吞吐 | ≥ 2 万条/s | 可持续约 8000 条/s(PG 存储,每条一个事务);12000 条/s 时饱和。未达目标 | [performance-report §3.2](docs/performance-report.md) |
| 转账 TPS(单机单 PG) | ≥ 1000 TPS | 分散账户约 2350~2780 TPS(并发 8~128);同一转出账户(热点)约 890~980 TPS(并发 128 第 1 次只有 556 TPS 且有 4 个 HTTP 500,重跑 955 TPS、0 错误) | [performance-report §4.1](docs/performance-report.md) |
| 转账接口延迟 | P50 < 30 ms,P99 < 200 ms | 分散账户并发 32:P50 9.72 ms、P99 44.94 ms;并发 128:P50 49.95 ms、P99 172.86 ms | [performance-report §4.1](docs/performance-report.md) |
| 单红包抢占请求量 | ≥ 5000 次/s | 约 1490 次/s(含成功领取的突发,0 超发);已抢空后的拒绝路径约 3000 次/s。未达目标 | [performance-report §4.3](docs/performance-report.md) |
| 资金事件到聊天卡片延迟 | P99 < 1 s | 待测(e2e 单次观测约 290 ms,不构成分位数) | [docs/e2e-report.md §3](docs/e2e-report.md) |

补充说明:[docs/real-env-verification.md](docs/real-env-verification.md) 记录 1000 线程抢红包的测试耗时约 14 秒(含建数据,PG 连接池为默认 10),该测试验证的是正确性,不是吞吐。

## 目录结构

```text
.
├── docs/            架构、协议、账本、红包、一致性、对账、安全审查,以及 e2e / 混沌 / 真实环境验证报告
├── proto/           Protobuf 协议(单一事实来源)
├── im-server/       Rust 实时层(网关、消息核心、在线状态、NATS 消费)
├── pay-service/     Java 支付层(账本、转账、红包、outbox、对账)
├── deploy/          docker-compose 与环境变量模板
├── e2e/             端到端联调(run.sh 一键运行)
├── e2e-chaos/       故障与恢复验证
├── web-demo/        Web 演示客户端(含 mock-server 与截图)
├── scripts/         cross-verify(跨服务验证)、loadtest-conn(连接压测)
└── .github/         CI
```

## 安全说明

完整审查见 [docs/security-review.md](docs/security-review.md)(任务 3.3):高风险 5 项,其中 4 项已修或验证无需修、1 项部分修复(SEC-04,领取资格校验,后续已由 `MembershipClaimAuthorizer` 接入会话成员源,见 [docs/redpacket-design.md §8.4](docs/redpacket-design.md));中风险 12 项、低风险 7 项。审查文档的部分描述写于后续功能落地之前,以最新代码与各报告为准。

该审查明确列出、仍未修复的项:

- 令牌吊销(`jti`/uid 吊销集合)未实现(SEC-05、IM-12);靠 24 小时有效期上限缓解,建议生产令牌有效期不超过 2 小时。
- pay-service 无应用内限流、无请求体大小限制(SEC-11),需依赖网关或反向代理。
- 转账给不存在的用户会先进托管户,24 小时后退回,造成无效挂账(SEC-12)。
- 没有单 IP 连接数限制(IM-09),需在负载均衡或防火墙层处理。
- 支付事件载荷无签名(IM-11),消息队列必须配置 ACL,只允许 pay-service 的中继写入。
- `/metrics` 在未设置 `IM_METRICS_TOKEN` 时匿名可读(IM-05)。
- JWKS 拉取与密钥轮换未实现,两个服务只支持单把静态公钥;未验证任何 TLS 配置;未做依赖漏洞扫描、模糊测试,未审查 `deploy/` 与 CI 的密钥管理。
- 模拟支付通道只用于开发:`deploy/docker-compose.yml` 里 `PAYIM_CHANNEL_SIMULATED=true`,允许任何登录用户凭空充值;生产必须关闭并接入真实支付通道。

## 已知限制

- 没有账号服务(注册、登录、JWT 签发),也没有真实资金通道(充值、提现),仅有模拟通道。
- 尚无离线推送;群主/管理员撤回他人消息未实现;红包/转账事件消息的 `ref_msg_id` 为空,客户端只能用 `biz_id` 关联原卡片([docs/e2e-report.md §7.4](docs/e2e-report.md))。
- 不支持专属红包(创建被拒绝)。单聊不校验好友关系。
- 通道对账与悬挂单检查未实现;余额核对是全表聚合,规模增长后需改增量([docs/reconciliation.md §5](docs/reconciliation.md))。
- 单机、单实例形态;多实例、分库分表、PG 高可用未验证。
- Web 演示客户端不接真实 im-server 与红包接口(见上文 mock 列表)。
- 压测只在笔记本虚拟机上做过(客户端与服务共用 4 vCPU / 6 GB),资金事件到聊天卡片的延迟未压测,见 [docs/performance-report.md §7](docs/performance-report.md)。

## 路线图

- [x] 架构、IM 协议、账本设计文档
- [x] 工程脚手架(im-server / pay-service)
- [x] 账户与复式账本、转账、红包
- [x] IM 消息收发、群聊、已读、撤回
- [x] outbox + NATS JetStream 一致性方案
- [x] 日终对账
- [x] 安全审查、Web 演示客户端
- [x] 端到端联调与故障注入验证
- [ ] 压测(任务 3.2)
- [ ] 令牌吊销、pay-service 限流
- [ ] 账号服务与真实支付通道
- [ ] 离线推送、多实例验证

## 许可证

[Apache-2.0](LICENSE)
