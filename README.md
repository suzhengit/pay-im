# PayIM

带支付能力(转账、红包)的开源 IM 系统。IM 实时层用 Rust,支付层用 Java 21 / Spring Boot 3。

> 状态:早期阶段,目前只有设计文档与协议定义,尚无可运行的服务。

## 架构

架构图见 [docs/architecture.md](docs/architecture.md)(此处待补充简化版图)。

要点:IM 层不碰资金;账本使用 PostgreSQL 复式记账;资金事件通过 Transactional Outbox 发布到 NATS JetStream。

## 快速启动

> 待补充。目前仅可启动基础设施:
>
> ```bash
> cp deploy/.env.example deploy/.env
> docker compose -f deploy/docker-compose.yml --env-file deploy/.env up -d
> ```
>
> 将启动 PostgreSQL(首次自动导入账本 DDL)、Redis、NATS JetStream。

## 目录结构

```text
.
├── docs/            架构、IM 协议、账本设计、账本 DDL
├── proto/           Protobuf 协议(单一事实来源)
├── im-server/       Rust 实时层(Cargo 工程,待创建)
├── pay-service/     Java 支付层(Maven 工程,待创建)
├── deploy/          docker-compose 与环境变量模板
└── .github/         CI
```

## 路线图

- [x] 架构、IM 协议、账本设计文档
- [ ] 工程脚手架(im-server / pay-service)
- [ ] 账户与复式账本
- [ ] 转账
- [ ] 红包
- [ ] IM 消息收发与在线状态
- [ ] 对账

## 许可证

[Apache-2.0](LICENSE)
