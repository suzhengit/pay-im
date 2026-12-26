# 服务间内部接口

内部接口只在服务之间调用,不经网关对外暴露。所有请求必须带 `X-Internal-Key` 头;密钥缺失或不匹配返回 403,未配置密钥的服务拒绝全部内部请求。密钥比较必须是常量时间比较(与 pay-service 的 `/internal/**` 一致,见 `docs/security-review.md` SEC-02)。路径统一前缀 `/internal/v1`,JSON 字段用 snake_case(与 outbox 事件载荷一致)。

## 1. im-server:会话成员查询(pay-service 调用)

pay-service 用它判断谁有资格发红包、领红包、看红包(`docs/security-review.md` SEC-04 的修复)。**该接口由 im-server 实现,pay-service 端已实现客户端并以假实现测试**(`HttpMembershipSource`、`MembershipClaimAuthorizer`)。

### 请求

```
GET /internal/v1/conversations/{conversation_id}/members
X-Internal-Key: <im-server 的内部密钥>
Accept: application/json
```

- `conversation_id`:会话 id 字符串,群聊 `g:<群id>`,单聊 `s:<小uid>:<大uid>`,与 IM 协议里的会话 id、红包 `conversationId` 是同一个值。

### 响应

200:

```json
{
  "conv_id": "g:123",
  "type": "group",
  "members": [1001, 1002, 1003]
}
```

| 字段 | 类型 | 说明 |
|---|---|---|
| `conv_id` | string | 必须与请求路径里的会话 id 相同,否则 pay-service 视为响应异常 |
| `type` | string | `group` 或 `single`,其他值视为响应异常。单聊 `single` 恰好 2 个成员 |
| `members` | int64[] | 会话**当前**成员的用户 id,正整数,无重复。没有分页;pay-service 拒绝超过 100000 个的响应 |

404:会话不存在(`{"code":"NOT_FOUND"}`)。pay-service 把它当作"没有资格"。

其余状态(400、401、403、5xx)、超时、无法解析的响应:pay-service 一律按"成员数据源不可用"处理,**拒绝本次请求**(发红包/领取返回 HTTP 503 `UPSTREAM_UNAVAILABLE`),不会放行。pay-service 不跟随重定向。

### 实现方的要求

1. **读到的必须是已提交的最新成员关系。** 用户退群或被移出后,下一次查询就不能再包含他,不能带缓存。领取资格每次领取都会查询一次。
2. 只返回成员 id,不返回昵称、头像、角色等其他信息。
3. 只对内部网络开放;`/internal/**` 不得经网关或负载均衡对公网转发。
4. 不记录请求头里的密钥。

### pay-service 配置

| 配置项 | 环境变量 | 默认 | 含义 |
|---|---|---|---|
| `payim.im.base-url` | `PAYIM_IM_BASE_URL` | 无 | im-server 内部接口地址,如 `http://im-server:8080`。未设置且未显式 `payim.redpacket.unrestricted-claim=true` 时,红包模块启动失败 |
| `payim.im.internal-key` | `PAYIM_IM_INTERNAL_KEY` | 空 | 调用时放进 `X-Internal-Key`。为空则启动失败 |
| `payim.im.timeout-ms` | `PAYIM_IM_TIMEOUT_MS` | 2000 | 连接与请求超时 |

### 状态

- pay-service 侧:已实现,有契约测试(`HttpMembershipSourceTest`:请求头、路径、404、各类故障、超时、重定向、畸形响应)。
- im-server 侧:已实现(`GET /internal/v1/conversations/:id/members`)。字段名以本节为准(`conv_id`/`type`/`members`)。

## 2. pay-service:支付单校验与绑定(im-server 调用)

IM 层收到红包/转账消息后,在分配 seq 之前同步调用本接口(`docs/im-protocol.md` §8.1 第 3 步)。一次调用完成"校验 + 原子绑定"。**由 pay-service 实现(`OrderBindingController`),im-server 侧客户端是 `HttpPayVerifier`**;两侧的契约测试都以本节的示例 JSON 为准(测试会直接读取本文件)。

### 2.1 请求

```
POST /internal/v1/orders/{order_no}/bind
X-Internal-Key: <pay-service 的 PAY_INTERNAL_KEY>
Content-Type: application/json
```

支付单号 `order_no` 由业务 id 派生:红包 `RP<red_packet_id>`,转账 `TF<transfer_id>`(正整数,无前导零)。创建红包/转账的 HTTP 响应里的 `payOrderNo` 字段就是它。pay-service 不另存订单表。

<!-- example:bind-request-red-packet -->
```json
{
  "sender_uid": 1001,
  "msg_id": 7123456789012345678,
  "conv_id": "g:123",
  "msg_type": "RED_PACKET",
  "biz_id": "42",
  "kind": "RANDOM",
  "total_count": 5,
  "total_amount_cent": 1000,
  "currency": "CNY",
  "to_uid": 0,
  "expire_at_ms": 1900000000000
}
```

<!-- example:bind-request-transfer -->
```json
{
  "sender_uid": 1001,
  "msg_id": 7123456789012345679,
  "conv_id": "s:1001:1002",
  "msg_type": "TRANSFER",
  "biz_id": "7",
  "total_count": 1,
  "total_amount_cent": 500,
  "currency": "CNY",
  "to_uid": 1002,
  "expire_at_ms": 1900000000000
}
```

| 字段 | 类型 | 说明 |
|---|---|---|
| `sender_uid` | int64 | **经 im-server 鉴权后的**发送人,不是客户端自报。必须等于支付单创建人 |
| `msg_id` | int64 | IM 层分配的消息 id(正数)。支付单与它唯一绑定 |
| `conv_id` | string | 消息所在会话。红包必须等于红包的 `conversationId`;转账必须是收付双方的单聊 `s:<小uid>:<大uid>` |
| `msg_type` | string | `RED_PACKET` 或 `TRANSFER`,必须与 `order_no` 前缀对应的类型一致 |
| `biz_id` | string | 红包 id / 转账 id(十进制),必须等于 `order_no` 里的 id |
| `kind` | string | 仅红包,`FIXED` 或 `RANDOM`(见 §2.3 映射表),转账不得带 |
| `total_count` | int | 红包个数,必须等于红包 `totalCount`;转账固定 1 |
| `total_amount_cent` | int64 | 总金额(分),必须等于支付单金额(转账为不含手续费的 `amount`) |
| `currency` | string | 空或 `CNY`;其他值视为不一致 |
| `to_uid` | int64 | 转账收款人,必须等于转账的 `toUser`;红包必须为 0 |
| `expire_at_ms` | int64 | 仅用于展示,**不校验**,以 pay-service 的过期时间为准 |

### 2.2 响应

200:

<!-- example:bind-response-red-packet -->
```json
{
  "order_no": "RP42",
  "msg_type": "RED_PACKET",
  "biz_id": "42",
  "msg_id": 7123456789012345678,
  "status": "BOUND"
}
```

- `status`:`BOUND` 本次新绑定;`ALREADY_BOUND` 此前已用**同一** `msg_id` 绑定过(幂等重试,此时不再检查订单状态,因为订单可能已被领完或过期)。im-server 只接受这两个值,且要求响应里的 `msg_id` 与请求一致,否则当作内部错误。

错误响应统一为 `{"code": "...", "message": "..."}`:

<!-- example:bind-error-mismatch -->
```json
{
  "code": "PAY_ORDER_MISMATCH",
  "message": "total_amount_cent does not match the pay order"
}
```

| HTTP | `code` | 触发条件 | im-server 的处理 |
|---|---|---|---|
| 404 | `PAY_ORDER_INVALID` | 订单号格式错误、订单不存在、**或不属于该 sender**(两种情况刻意不可区分,消息同为 `pay order not found`) | `PayOrderInvalid`(4001) |
| 409 | `PAY_ORDER_INVALID` | 订单状态不可用(红包非 `OPEN`、转账非 `PENDING_CONFIRM`、已过期),或订单已绑定**另一个** `msg_id`,或该 `msg_id` 已绑定别的订单 | `PayOrderInvalid`(4001) |
| 422 | `PAY_ORDER_MISMATCH` | 订单存在且属于 sender,但类型、`biz_id`、`kind`、个数、金额、币种、`to_uid`、`conv_id` 与订单不一致 | `PayOrderMismatch`(4002) |
| 400 | `BAD_REQUEST` | 请求体缺字段或类型错误 | 内部错误(不应出现) |
| 403 | `FORBIDDEN` | `X-Internal-Key` 缺失或不匹配;pay-service 未配置密钥 | 内部错误(配置问题) |
| 5xx / 超时 / 连接失败 / 无法解析的 2xx | | pay-service 不可用 | 内部错误;消息未发出,客户端可用同一 `client_msg_id` 安全重试 |

校验顺序(决定同时有多个问题时返回哪一个):订单存在且属于 sender -> 内容与订单一致 -> 已有绑定记录(同 `msg_id` 幂等成功,不同 `msg_id` 409) -> 订单状态可用 -> 写入绑定。

绑定记录在表 `pay_order_binding`(迁移 `V21__pay_order_binding.sql`):`order_no` 主键、`msg_id` 唯一,数据库唯一约束是并发下的最终裁判。

### 2.3 红包类型映射表

以 pay-service 的语义为准。proto 只改了枚举值的**名字**,数值不变,线上二进制兼容。

| 含义 | pay-service(`RedPacketKind`、建包请求 `kind`、表 `red_packet.kind`) | proto `RedPacketContent.Kind`(数值) | 绑定请求 `kind` |
|---|---|---|---|
| 普通红包,每份等额 | `FIXED` | `FIXED` = 1(旧名 `NORMAL`) | `"FIXED"` |
| 拼手气红包 | `RANDOM` | `RANDOM` = 2(旧名 `LUCKY`) | `"RANDOM"` |
| 专属红包 | 不支持 | 3 已 `reserved`(旧名 `EXCLUSIVE`),`exclusive_uid` 字段已弃用 | 拒绝(422);`to_uid` 非 0 也拒绝 |
| 未指定 | - | `KIND_UNSPECIFIED` = 0 | 拒绝(422) |

### 2.4 pay-service 创建接口新增字段

`POST /api/pay/v1/red-packets`、`POST /api/pay/v1/transfers` 及对应的 GET 响应新增 `payOrderNo`(红包 `RP<id>`,转账 `TF<id>`),客户端把它连同 `id`(即消息里的 `red_packet_id` / `transfer_id`)放进 WS 消息。

## 3. pay-service:其他内部接口(运维调用)

| 接口 | 说明 |
|---|---|
| `POST /internal/reconcile/run?bizDate=YYYY-MM-DD` | 触发日终对账,见 `docs/reconciliation.md` |
| `GET /internal/reconcile/batches/{id}`、`.../report.csv` | 对账报表 |

| `POST /internal/v1/expire/run?limit=100` | 手动触发过期退回:退回已到期的 `OPEN` 红包(剩余金额退发送者)和 `PENDING_CONFIRM` 转账(退发送者,原因 `EXPIRED`)。与定时任务做同样的事,幂等,可重复调用。`limit` 为每类最多处理条数(1..1000,默认 100)。响应 `{"redPacketsExpired": n, "transfersRefunded": m}`。红包模块未启用时 `redPacketsExpired` 为 0。无密钥或密钥错误返回 403 |

内部密钥为 pay-service 的 `payim.internal.api-key`(`PAY_INTERNAL_KEY`,至少 16 字符)。

过期退回的定时任务:红包 `payim.redpacket.expiry-interval-ms`(默认 30000);转账 `payim.transfer.expiry.interval-ms`(默认 30000),`payim.transfer.expiry.enabled=false` 可关闭。红包可用 `ttlSeconds`(60..604800)创建短有效期;转账有效期是 `payim.transfer.expire-hours`(小时)。联调里用 psql 把 `expire_at` 改到过去,再调用上面的触发接口,不需要等待。

## 4. 事件(pay-service -> im-server,经 outbox + 队列)

不是 HTTP 接口,契约见 `docs/consistency.md` §2。红包事件(`redpacket.claimed`、`redpacket.finished`、`redpacket.expired`)的载荷现在带 `conv_id`(红包所在会话 id,int64),im-server 的 `PaymentEventConsumer` 据此直接定位会话,无需再反查支付单。
