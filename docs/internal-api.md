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

- `conversation_id`:正整数,与 IM 协议里的会话 id、红包 `conversation_id` 是同一个值。

### 响应

200:

```json
{
  "conversation_id": 123,
  "type": "GROUP",
  "member_uids": [1001, 1002, 1003]
}
```

| 字段 | 类型 | 说明 |
|---|---|---|
| `conversation_id` | int64 | 必须与请求路径里的 id 相同,否则 pay-service 视为响应异常 |
| `type` | string | `GROUP` 或 `DIRECT`,其他值视为响应异常。单聊 `DIRECT` 恰好 2 个成员 |
| `member_uids` | int64[] | 会话**当前**成员的用户 id,正整数,无重复。没有分页;pay-service 拒绝超过 100000 个的响应 |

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
- im-server 侧:**尚未实现**(本文档定义契约,由另一个 agent 实现)。联调前没有跨服务测试。

## 2. pay-service:内部接口(im-server 或运维调用)

| 接口 | 说明 |
|---|---|
| `POST /internal/reconcile/run?bizDate=YYYY-MM-DD` | 触发日终对账,见 `docs/reconciliation.md` |
| `GET /internal/reconcile/batches/{id}`、`.../report.csv` | 对账报表 |

内部密钥为 pay-service 的 `payim.internal.api-key`(`PAY_INTERNAL_KEY`,至少 16 字符)。

## 3. 事件(pay-service -> im-server,经 outbox + 队列)

不是 HTTP 接口,契约见 `docs/consistency.md` §2。红包事件(`redpacket.claimed`、`redpacket.finished`、`redpacket.expired`)的载荷现在带 `conv_id`(红包所在会话 id,int64),im-server 的 `PaymentEventConsumer` 据此直接定位会话,无需再反查支付单。
