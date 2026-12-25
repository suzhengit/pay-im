# PayIM WebSocket 通信协议 v1

IM 层(Rust)与客户端通过 WebSocket 二进制帧通信,载荷为 `proto/im.proto` 中的 `payim.v1.Frame`(Protobuf)。支付层(Java)通过内部 gRPC/HTTP 与 MQ 与 IM 层交互,不直接暴露给客户端。

## 1. 连接与鉴权

- 地址:`wss://im.example.com/ws`,仅 TLS。
- 建立 WebSocket 后 **5 秒内** 必须发送 `AuthReq`,否则服务端关闭连接(close code 4001)。鉴权前除 `AuthReq`/`Ping` 外的帧一律丢弃并断开。
- JWT:由 Java 账号服务签发,RS256/ES256,IM 层仅持公钥(JWKS)本地验签,不回源。
  - claims:`sub`(uid)、`exp`、`iat`、`jti`、`aud=payim-im`、`did`(device_id,必须与 `AuthReq.device_id` 一致)。
  - access token 有效期建议 ≤ 2h。`AuthResp.token_expire_at_ms` 给出到期时间,客户端应在到期前通过 HTTP 刷新 token,然后在同一连接发送新的 `AuthReq` 续期(服务端换 token 不重置会话)。到期未续期则下发 `ErrorResp{TOKEN_EXPIRED}` 并关闭。
  - 账号封禁/登出:账号服务向 IM 发 MQ 事件,IM 把 `jti`/uid 加入吊销集合(Redis,TTL=token 剩余寿命),并主动 `Kick`。
- 多端策略:同一 uid 允许 `平台` 各一个在线连接(移动一个、PC 一个、Web 一个);同平台新连接踢旧连接,旧连接收到 `Kick{KICKED}`。
- 鉴权成功后返回 `AuthResp`(含 `heartbeat_interval_s`、`server_time_ms` 用于时钟校准)。`AuthReq.last_seq` 可带各会话本地最大 seq,服务端据此决定是否主动推 `SeqNotify`。

## 2. 心跳与重连

- 客户端每 `heartbeat_interval_s`(默认 25s)发 `Ping`,服务端回 `Pong`。任意上行帧都刷新服务端的活跃时间。
- 服务端 `3 × interval`(默认 75s)未收到任何帧则关闭连接。客户端 `2 × interval` 未收到 Pong 则主动重连。
- 重连:指数退避 1s、2s、4s…上限 30s,加 ±20% 抖动。重连成功后先发 `AuthReq`,然后对每个会话走 `SyncReq`(第 5 节),并**重发**所有未收到 `SendMsgAck` 的消息(沿用原 `client_msg_id`)。
- 帧大小上限 64 KB(文本/元数据);图片等媒体先走 HTTP 上传,消息里只带 URL。
- 限流:单连接每秒上行消息 ≤ 20 条,超限返回 `RATE_LIMITED`。

## 3. 会话与消息格式

### 3.1 会话 ID(conv_id)
- 单聊:`s:{min(uidA,uidB)}:{max(uidA,uidB)}`
- 群聊:`g:{group_id}`

### 3.2 单聊 / 群聊
`SendMsgReq` 指定 `chat_type`,单聊填 `to_uid`,群聊填 `group_id`。服务端校验发送者身份来自 JWT,**忽略任何客户端自报的 sender**。群聊采用读扩散的存储(一份消息存群时间线)+ 写扩散的在线推送(对每个在线成员推 `PushMsg`);离线成员靠 seq 拉取。

### 3.3 消息类型
`MsgType` + `MsgContent` oneof:文本、图片/语音/视频/文件(`MediaContent`)、系统消息、红包、转账、红包事件、转账事件。`msg_type` 必须与 `content` 分支一致,否则 `INVALID_ARGUMENT`。

## 4. 消息 ID、时序与去重

三个标识各司其职:

| 字段 | 生成方 | 作用 |
|---|---|---|
| `client_msg_id` | 客户端(UUID v4/v7) | 发送端幂等键,重试去重 |
| `msg_id` | IM 服务端(64 位雪花变体) | 全局唯一消息标识,撤回/回复/红包引用都用它 |
| `seq` | IM 服务端,每会话一个计数器 | 会话内严格连续递增,**唯一的顺序依据**与离线游标 |

**msg_id**:`1bit 0 | 41bit 毫秒时间戳 | 10bit 节点号 | 12bit 序列`。节点号由 etcd/Redis 租约分配,时钟回拨时拒绝发号并等待。msg_id 只保证全局唯一和趋势递增,**不用于排序**(跨节点毫秒内可乱序)。

**seq**:
- 分配:Redis `INCR conv:{conv_id}:seq`(单会话串行,单线程原子),或每会话归属一个分片的内存计数器 + 定期落盘。重启后以持久化的 `max(seq)` 为下限续发,**宁可跳号不可回退**。跳号会让客户端误判缺口,因此要求:先写库成功再对外可见,seq 由 DB 唯一键 `(conv_id, seq)` 兜底;异常跳号时服务端在 `SyncResp` 里不返回该 seq,客户端以 `max_seq` 为准,连续性判断见下。
- 客户端维护每会话 `local_seq`;收到 `PushMsg.seq == local_seq+1` 直接落库;`> local_seq+1` 说明有缺口,发 `SyncReq` 补齐;`<= local_seq` 丢弃(重复)。
- 展示顺序:按 `seq` 升序;发送中的本地消息临时按本地时间显示,收到 Ack 后用 seq 归位。

**去重**:
1. 发送端到服务端:`(sender_uid, client_msg_id)` 唯一键。Redis `SET NX` 记录 `dedup:{uid}:{client_msg_id} -> msg_id|seq`,TTL 24h,并以 DB 唯一索引 `(sender_uid, client_msg_id)` 兜底。重复请求直接返回首次的 `SendMsgAck`,`duplicated=true`,不再次分配 seq、不再次推送。
2. 服务端到接收端:接收端以 `(conv_id, seq)` 去重(幂等落库)。

## 5. 离线消息拉取(seq 游标)

- 服务端为每个会话保存全部消息(按 `(conv_id, seq)` 索引)。每个用户的会话列表维护 `max_seq`。
- 客户端上线后:
  1. `SyncReq{cursors: []}`(空游标)→ 服务端返回有更新的会话,每个会话带 `max_seq` 与最近最多 `limit_per_conv` 条(新会话无本地游标);或直接携带本地 `cursors` 逐会话增量拉取。
  2. 对每个会话,`SyncReq{cursors:[{conv_id, local_seq}]}` → 返回 `seq > local_seq` 的消息(升序),`has_more=true` 时用最后一条 seq 继续,直到 `local_seq == max_seq`。
  3. 每次落库后发 `PushAck{conv_id, seq}`(累计确认)。
- `gap_reset`:本地游标落后超过服务端保留期(如 30 天热存储),服务端置 `gap_reset=true`,只返回最近 N 条,客户端清理该会话旧缓存重新开始;更早历史走 HTTP 历史接口。
- 已撤回消息:`Message.recalled=true`、内容清空,但保留 seq 占位,保证连续。
- 在线推送丢失的补偿:服务端对未收到 `PushAck` 的会话,在连接内重发(见第 9 节),并在每次 Pong 中不携带 seq;客户端发现缺口自己拉取。

## 6. 已读回执

- 客户端发 `ReadReceiptReq{conv_id, read_seq}`,累计语义(≤ read_seq 全部已读)。服务端只允许 read_seq 单调增大,更小的值忽略但仍返回 Ack。
- 服务端保存 `(uid, conv_id) -> read_seq`,并下发 `ReadReceiptPush`:
  - 给本人其他端:同步未读数清零。
  - 单聊对端:展示"已读"。
  - 群聊:默认**不**向全群广播(避免放大),只回给本人其他端;如需"N 人已读",由 HTTP 接口按需查询 `read_seq` 汇总。
- 客户端合并发送:同一会话 500ms 内多次已读合并为一次。
- 红包/转账消息的"已读"仅用于未读红点,不影响领取状态。

## 7. 消息撤回

- `RecallReq{conv_id, msg_id}`。规则:
  - 发送者可在发送后 **2 分钟内** 撤回自己的消息;群主/管理员可撤回任意成员消息(无时限)。
  - **红包、转账消息不可撤回**(返回 `RECALL_FORBIDDEN`),资金回退只能通过支付层的过期退回/拒收流程。
  - 系统消息不可撤回。
- 服务端处理:校验 → 更新消息 `recalled=true` 并清空内容(同一事务,seq 不变)→ 向会话所有成员下发 `RecallPush`(在线推送,离线成员经 sync 得到 `recalled=true` 的占位消息)→ 返回 `RecallAck`。
- 撤回幂等:重复撤回直接返回 OK。客户端收到 `RecallPush` 后将本地对应消息替换为"xxx 撤回了一条消息"。

## 8. 红包 / 转账特殊消息

**核心原则:资金动作只在 Java 支付层发生,IM 层只做消息搬运与事件展示;金额与状态以支付层为准。**

### 8.1 发红包流程
1. 客户端调用 Java 支付 HTTP 接口创建红包,支付层完成扣款/冻结,返回 `id`(即消息里的 `red_packet_id`,十进制字符串)和 `payOrderNo`(即消息里的 `pay_order_no`,格式 `RP<id>`;转账为 `TF<id>`)。红包创建成功即为 `OPEN`(已支付待发送)。
2. 客户端通过 WS 发送 `SendMsgReq{msg_type=RED_PACKET, content.red_packet}`。
3. IM 层收到后**同步调用支付层校验接口** `POST /internal/v1/orders/{pay_order_no}/bind`(契约见 `docs/internal-api.md` §2):该 `pay_order_no` 存在、属于该 sender、状态可用(红包 `OPEN`、转账 `PENDING_CONFIRM`,未过期)、未被绑定过别的消息、金额/个数/类型/会话与消息内容一致。通过后由支付层原子地写入绑定(`pay_order_no` 与 `msg_id` 唯一),IM 层才分配 seq 并投递。同一 `msg_id` 重复绑定幂等成功。校验失败返回 `PAY_ORDER_INVALID`(订单不存在/不属于你/状态不可用/已绑定别的消息)或 `PAY_ORDER_MISMATCH`(内容与订单不一致)。

**红包类型取值**(`RedPacketContent.kind`,与 pay-service 一致,完整映射表见 `docs/internal-api.md` §2.3):

| 含义 | proto `Kind` | pay-service `kind` |
|---|---|---|
| 普通红包(每份等额) | `FIXED` = 1(旧名 `NORMAL`) | `FIXED` |
| 拼手气红包 | `RANDOM` = 2(旧名 `LUCKY`) | `RANDOM` |
| 专属红包 | 未实现:编号 3 与名字 `EXCLUSIVE` 已 `reserved`,`exclusive_uid` 必须为 0 | 不支持 |
4. 发送失败/超时未发出:支付层定时任务对"已支付但未绑定消息"的订单超时(如 10 分钟)后自动退款。
5. 客户端 UI 上展示的金额以消息内容为准,但领取时一律走 Java 支付 HTTP 接口(不走 WS),避免在 IM 通道里做资金操作。

### 8.2 转账
流程同上,`TransferContent` 指定 `to_uid`(仅单聊允许)。收款/拒收在支付层 HTTP 完成。

### 8.3 状态事件消息
支付层状态变化(被领取、领完、过期、退回、拒收、转账被收)后发 MQ 事件(事务消息/outbox,见 9 节)给 IM 层,IM 层以 `sender_uid=0` 的系统身份在原会话写入 `RED_PACKET_EVENT`/`TRANSFER_EVENT` 消息,内容为 `PayEventContent`(含 `ref_msg_id` 指向原消息),随普通消息流获得 seq 并推送,因此离线也可靠送达。客户端据此更新红包卡片状态,并以"XX 领取了你的红包"展示。IM 层按 `(biz_id, event, actor_uid)` 去重。

### 8.4 安全
- 消息内容里的金额只用于展示,不作为资金依据。
- 红包/转账消息的 `client_msg_id` 去重与 `pay_order_no` 绑定唯一性双重保证不会重复发出同一红包。
- 群红包不允许被撤回、不允许编辑;转发不会复制领取权(转发后的卡片仅展示)。

## 9. 可靠性等级与实现

| 消息 | 等级 | 实现 |
|---|---|---|
| Ping/Pong | 尽力而为 | 不重传,超时即重连 |
| 文本/图片/语音等普通消息(上行) | 至少一次 + 服务端去重 = 效果上恰好一次 | 客户端本地持久化待发队列,`SendMsgAck` 前超时(5s)重发,沿用 `client_msg_id`;服务端 `(uid, client_msg_id)` 去重返回首次结果 |
| 普通消息(下行) | 至少一次 + 客户端去重 | 先持久化再推送;客户端 `PushAck`(累计 seq)确认;未确认则连接内按退避重推(2s/4s/8s,最多 3 次);最终保障由 seq 缺口检测 + `SyncReq` 兜底;客户端按 `(conv_id, seq)` 幂等落库 |
| 已读回执 | 至少一次(幂等) | 累计 seq 单调语义,重复/乱序无副作用;客户端失败重发最新值 |
| 撤回 | 至少一次(幂等) | 撤回状态落库;`RecallPush` 丢失由 sync 返回 `recalled=true` 补偿 |
| 红包/转账消息 | **恰好一次** | 见下 |
| 红包/转账事件消息 | **恰好一次** | 见下 |

**红包/转账"恰好一次"的实现**(传输层本身只有至少一次,通过幂等达成端到端恰好一次):
1. 发送:`client_msg_id` 去重 + `pay_order_no` 与 `msg_id` 在支付层的**唯一绑定**(数据库唯一索引)。同一支付单即使被多次提交也只会产生一条消息。
2. IM 层先校验并绑定,再入库,最后推送;DB 入库使用唯一键 `(conv_id, seq)`、`(sender_uid, client_msg_id)`。绑定成功但入库失败时,重试用同一 `client_msg_id` 命中支付层绑定记录返回相同结果,不会重新分配。
3. 事件消息:支付层使用 **outbox 表 + MQ**(至少一次),与领取/退款的资金事务在同一本地事务写入,避免"钱变了但事件丢了";IM 层消费时以 `(biz_id, event, actor_uid)` 唯一键去重,重复消费不会生成重复消息。MQ 消费者提交位点在消息入库成功之后。
4. 下行:同普通消息(PushAck + seq sync),客户端按 seq 幂等。
5. 对账:IM 层与支付层每日对账"已绑定消息的支付单 ↔ 会话中存在的消息",差异告警。

## 10. 错误处理

- 请求类帧失败返回对应 Ack 里的 `code`/`message`;协议级错误通过 `ErrorResp`。
- 致命错误(AUTH_FAILED、TOKEN_EXPIRED、KICKED)服务端发送后关闭连接,close code:4001 鉴权超时、4002 鉴权失败、4003 被踢、4004 token 过期、4008 限流断开。
- 未知 oneof 分支:服务端忽略并记日志,保证向前兼容。proto 字段只增不改,禁止复用字段号。

## 11. 版本

当前 `payim.v1`。不兼容变更发布新包 `payim.v2` 并通过 WS 子协议 `Sec-WebSocket-Protocol: payim.v2` 协商。
