# PayIM Web 演示客户端

单页 Web 客户端(Vite + React + TypeScript),用于面试演示和 README 截图。覆盖链路:登录 → 好友列表 → 聊天 → 发红包 → 抢红包 → 余额变化。

WebSocket 帧用 `protobufjs` 直接加载仓库根目录的 `proto/im.proto` 编解码(二进制 `payim.v1.Frame`),与 `docs/im-protocol.md` 一致。

## 快速开始

```bash
cd web-demo
npm install
npm start        # 同时启动 mock-server(:8787)与 Vite(:5173)
```

打开 <http://127.0.0.1:5173>,用 `alice` / `123456` 登录。再开一个无痕窗口用 `bob` / `123456` 登录即可两人互聊。好友 Carol 是机器人:文本会回声;发含“红包”的消息会回你一个红包;你发给她的红包她会自动领取。

其他命令:`npm run build`(含类型检查)、`npm run lint`、`npm test`(mock-server 端到端测试)、`npm run screenshots`(用本机 Chrome 重新生成 `screenshots/`)。

## 真实 / mock 对照

| 能力 | 状态 | 说明 |
|---|---|---|
| 注册 / 登录 / 好友列表 | **mock** | 后端暂无账号服务。mock-server 内存存储,签发 HS256 演示 JWT(claims:`sub`、`exp`、`iat`、`jti`、`aud=payim-im`、`did`) |
| WebSocket 网关(鉴权、心跳、发消息、同步) | **mock(协议同构)** | mock-server 的 `/ws` 讲同一份 protobuf 协议:AuthReq/Ping/SendMsgReq/SyncReq/PushMsg。因为真实 im-server 目前使用 NoopDispatcher,不会存储和转发消息 |
| 红包创建 / 领取 | **mock** | pay-service 尚无红包 HTTP 接口。mock 模拟扣款、`pay_order_no` 绑定校验(协议 8.1)、领取后写入 `RED_PACKET_EVENT` 事件消息(协议 8.3) |
| 余额 `GET /api/pay/v1/balance`、充值 `POST /api/pay/v1/recharges` | **默认 mock,可切真实** | 设置 `PAY_SERVICE_URL` 后由 mock-server 转发到真实 pay-service,带 `Authorization: Bearer` 头(同时附带 `X-User-Id` 兼容旧版) |
| 红包过期退回、群聊、已读、撤回 | 未实现 | |

注意:切到真实 pay-service 后,余额来自真实账本,而红包扣款/入账仍在 mock 里,二者不会联动。

## 对接真实服务

```bash
# 真实 pay-service(需 JWT 密钥与 mock 一致,或服务端使用相同的验签配置)
PAY_SERVICE_URL=http://127.0.0.1:8081 npm start

# 真实 im-server 只做鉴权/心跳验证:使用相同的开发密钥
IM_JWT_DEV_HS256_SECRET='payim-demo-secret-change-me-32bytes!!' IM_HTTP_ADDR=127.0.0.1:8080 cargo run   # 在 im-server/
VITE_WS_URL=ws://127.0.0.1:8080/ws npm run dev
```

环境变量:`MOCK_PORT`(默认 8787)、`MOCK_URL`(Vite 代理目标)、`MOCK_JWT_SECRET`、`PAY_SERVICE_URL`、`VITE_WS_URL`。

## 目录

- `src/` 客户端:`im.ts`(WS 客户端:鉴权、心跳、Ack、seq 去重、指数退避重连)、`proto.ts`、`api.ts`、`App.tsx`、`components/`
- `mock-server/server.mjs` mock 后端;`server.test.mjs` 测试
- `scripts/` 启动与截图脚本;`screenshots/` 截图

## 截图

| 登录 | 聊天 | 发红包 | 领取后 |
|---|---|---|---|
| ![](screenshots/01-login.png) | ![](screenshots/02-chat.png) | ![](screenshots/03-send-redpacket.png) | ![](screenshots/04-redpacket-claimed.png) |

## 已知限制

演示数据存内存,重启即清空;JWT 使用 HS256 共享密钥,仅限演示,生产应为 RS256/ES256 + JWKS;客户端未做本地消息持久化与未 Ack 消息重发。
