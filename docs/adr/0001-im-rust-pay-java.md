# ADR 0001:IM 实时层用 Rust,支付层用 Java

- 状态:已采纳(对应 `docs/architecture.md` §12 的 D1、D2)
- 日期:2026-12

## 背景

系统由两类性质不同的负载组成:

- IM 实时层:大量长连接、心跳、消息扇出,关注连接内存占用与尾延迟。目标见 `docs/architecture.md` §9:单机 ≥ 10 万长连接、P99 < 150ms。
- 支付层:账本、转账、红包,关注正确性、事务、幂等与可审计,吞吐要求次之。

另有一个非技术约束:项目要能向他人讲清楚,并以开源形式交付,两层都要能 `docker-compose up` 跑起来。

## 考虑的选项

**A. 全部 Rust**
- 优点:单语言、单一构建链、无跨语言契约。
- 缺点:支付侧需要的事务管理、ORM/迁移(Flyway)、Spring 生态的安全与调度组件,在 Rust 里要自己拼装;资金代码的"成熟度背书"弱于 Java 金融生态。

**B. 全部 Java**
- 优点:单语言;Spring Boot 与 JDBC 事务成熟;虚拟线程(Java 21)能缓解连接数问题。
- 缺点:10 万级长连接的每连接内存与 GC 尾延迟需要大量调优;没有为"IM 网关"这个场景做过取舍的验证。

**C. 全部 Go / Node**
- 优点:长连接生态成熟。
- 缺点:资金正确性方面没有比 Java 更强的理由;对项目想展示的"Rust 做实时层"目标无贡献。

**D. IM 用 Rust(tokio + axum),支付用 Java 21(Spring Boot 3),两层只通过 HTTP 与事件通信(采纳)**
- 优点:各自使用最合适的运行时。IM 层无 GC,每连接内存可预测;支付层直接用 JDBC 事务、Flyway、Spring 安全与调度。IM 层不碰钱、支付层不管连接,边界清晰(`docs/architecture.md` §1 原则 5)。
- 缺点:双语言双构建链;契约(Protobuf、内部 HTTP、事件 JSON)必须严格管理,两边各写一份实现。

## 决策

采用 D。Java 侧首版是一个模块化单体(account / transfer / redpacket / outbox / reconcile 按包隔离),不拆微服务,以便"扣款 + 记账 + 写 outbox"在同一个本地 PG 事务内完成(D2)。

## 后果

正面:
- 资金写操作全部在 Java 一侧的本地 ACID 事务内,见 `pay-service/src/main/java/com/payim/pay/account/LedgerServiceImpl.java`。
- IM 侧核心逻辑 `im-server/src/core/`(`service.rs`、`store.rs`、`pg.rs`)与传输无关,可对内存与 PostgreSQL 两种存储跑同一批用例(`im-server/tests/core_delivery.rs`)。

负面与已知风险:
- **契约漂移真实发生过。** 红包类型在 im-server 是 NORMAL/LUCKY/EXCLUSIVE,在 pay-service 是 FIXED/RANDOM,后来靠 bind 接口统一(`docs/e2e-report.md` §3 步骤 7、§7.1 场景 2);事件载荷里 `conv_id` 早期一端写整数、一端读字符串,im-server 判为非法载荷(`docs/consistency.md` §8.1)。
- 架构文档 §3 计划 im-core 与支付层之间用 gRPC,实际落地为内部 HTTP(`im-server/src/core/pay_http.rs`、`pay-service/.../redpacket/HttpMembershipSource`,契约见 `docs/internal-api.md`)。gRPC 没有实现。
- 两套测试与 CI 配置要同时维护;需要 Docker 才能做完整联调。
- 跨语言行为差异要靠联调发现:例如 sqlx 与 Flyway 共用一个库时,Flyway 因 `public` 非空拒绝迁移,最终让 pay-service 独占 `pay` schema(`docs/e2e-report.md` §4 第 2 条)。

## 证据

- `docs/e2e-report.md` §3:真实 im-server + pay-service + PG/Redis/NATS 的 22 步链路全部通过;§7:补充场景 145 项,合计 167 项通过。
- `docs/chaos-report.md` §2:154 项故障注入检查通过;im-server 重启到就绪 0.6 秒,pay-service 3 秒。
- `docs/real-env-verification.md`:im-server 对 PostgreSQL 8 线程 × 4 会话 × 800 条并发写,每会话 seq 连续无空洞;pay-service 全部测试切到真实 PG 后 196 通过。
- **没有证据的部分**:"单机 10 万长连接、P99 < 150ms"是设计目标,压测(任务 3.2)未做,没有任何实测数字。选择 Rust 的内存与尾延迟优势目前是设计推断,不是本项目的测量结果。

## 若重做会怎么改

- 在第一周就定义契约文件(Protobuf 或 JSON Schema)并生成两端代码,把红包类型、`conv_id` 类型这类漂移挡在编译期。
- 压测任务前移,先用 Rust 网关做连接数与内存的小规模实测,再决定语言选择是否真的有收益;若实测差距不大,可考虑 Java 虚拟线程方案以降低双栈成本。
- 内部同步调用一开始就选定 HTTP,不在架构文档里写未实现的 gRPC。
