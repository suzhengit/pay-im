# 安全审查(任务 3.3)

范围:`im-server/`(Rust)、`pay-service/`(Java)及 `docs/` 中的协议与设计。审查方式是读全部源码,对每个攻击面写能跑的测试复现或证明防护有效,高/中风险实际修复并补回归测试。

测试环境:pay-service 用 H2(PostgreSQL 模式),im-server 用内存存储。**未在真实 PostgreSQL / Redis 上验证**,见文末"未验证项"。

## 1. 结论

| 等级 | 发现数 | 已修或已验证无需再修 | 部分修复 | 未修 |
|---|---|---|---|---|
| 高 | 5 | 4 | 1 | 0 |
| 中 | 12 | 8 | 1 | 3 |
| 低 | 7 | 4 | 0 | 3 |

最严重的三项:

1. `pay-service` 用客户端自报的 `X-User-Id` 当身份,任何人都能查余额、转走别人的钱(SEC-01)。
2. `/internal/reconcile/**` 完全无鉴权(SEC-02)。
3. 模拟支付通道让任何登录用户凭空充值(SEC-06,默认配置下 prod 也会生效)。

## 2. 发现清单

等级含义:高 = 可直接造成资金损失或越权访问;中 = 需要前置条件或造成信息泄露/资源耗尽;低 = 影响有限或已有防护。
复现一列给出能跑的测试(`mvn test -Dtest=类名#方法名` / `cargo test 测试名`)。修复前这些测试会失败,修复后通过。

### 2.1 pay-service

| 编号 | 风险 | 等级 | 复现 | 修复 | 状态 |
|---|---|---|---|---|---|
| SEC-01 | 鉴权绕过:`X-User-Id` 是客户端自报的占位身份,没有任何验签。`curl -H 'X-User-Id: 42' /api/pay/v1/balance` 即可冒充 42 号用户,转账、提现、收款同理 | 高 | `ApiAuthSecurityTest#spoofedXUserIdHeaderIsNotAnIdentity`、`noCredentialsIs401OnEveryApiRoute`、`invalidTokensAre401` | 新增 `auth/JwtVerifier` + `auth/AuthFilter`:RS256/ES256 公钥验签(与 im-server 同一方案,公钥同一把),开发可用 HS256 共享密钥(≥32 字节,prod profile 下拒绝启动)。拒绝 `alg=none` 与算法混淆(算法由配置的密钥决定,不由令牌头决定),校验 `exp`(必填)、`nbf`、`aud`、`sub`(正整数)、最长有效期。过滤器默认拒绝:除 `/actuator/health` 外所有路径都要 JWT。没有配置任何密钥时应用启动失败。uid 从令牌写入请求属性,控制器不再读任何身份头 | 已修 |
| SEC-02 | `/internal/reconcile/**` 无鉴权,注释写"靠网络层限制"。任何能连到 8081 的人可触发对账、下载全部差错报表 | 高 | `ApiAuthSecurityTest#internalEndpointsRequireInternalKey`、`internalPathTricksDoNotBypass`、`doubleSlashInternalPathIsStillInternalOverRealHttp`、`internalKeyDoesNotAuthenticateUserRoutes` | `/internal/**` 只认 `X-Internal-Key`(`PAY_INTERNAL_KEY`,≥16 字符,常量时间比较);未配置则全部 403;用户 JWT 进不了内部接口,内部密钥也不能当用户身份。路径用与 Spring MVC 相同的 `UrlPathHelper` 解析,并拒绝 `..`、`.`、反斜杠,防止 `//internal`、`;x=1`、`/api/../internal` 绕过 | 已修 |
| SEC-03 | 越权:看别人的转账单、替别人收款/拒收/撤销、查别人余额。SEC-01 修复前全部可行;修复后还剩转账单 id 探测(非当事人 GET 返回 403,与不存在的 404 可区分) | 高 | `ApiAuthSecurityTest#strangersCannotReadOrActOnSomeoneElsesTransfer`、`sameIdempotencyKeyFromDifferentUsersDoesNotCollide` | 身份来自令牌(SEC-01)。`GET /transfers/{id}` 对非当事人返回 404。幂等键本来就按用户隔离(`u{uid}:{key}`),测试固化。`EXPIRED` 退回只对系统开放 | 已修 |
| SEC-04 | 领非群成员红包:`RedPacketService.claim(packetId, userId)` 只认红包 id,不校验领取资格。知道红包 id 的任何人都能领 | 高 | `RedPacketSecurityTest#nonMemberCannotClaimAndDoesNotConsumeShares`、`authorizerIsCheckedBeforeStockIsTouched` | 新增 `ClaimAuthorizer` 接口,`claim` 在碰库存之前先校验,拒绝返回 `FORBIDDEN`,外人反复尝试不会吃掉份额。`RedPacketConfiguration` 在没有 `ClaimAuthorizer` Bean 时拒绝装配(除非显式 `payim.redpacket.unrestricted-claim=true`)。**群成员数据源(IM 层 `group_member`)尚未接到 pay-service,红包 HTTP 接口也还不存在**:接入时必须用令牌 uid 调 `claim`,并提供基于群成员的 `ClaimAuthorizer` 实现 | 部分修复 |
| SEC-05 | 重放:被截获的令牌在有效期内可重复使用;令牌无最长寿命限制;`jti` 不记录。资金写接口的重放由 `Idempotency-Key` 兜底(同键同体返回同一结果,同键异体返回 409) | 中 | `JwtVerifierTest#expiryTtlAndNotBefore`、`ApiAuthSecurityTest#invalidTokensAre401`、`ConcurrencySecurityTest#sameIdempotencyKeyReplayedInParallelDebitsOnce` | 令牌必须带 `exp`,有效期超过 24h(`payim.auth.max-ttl-seconds`)的令牌拒绝,有 5 秒时钟容差。**`jti` 吊销集合未实现**(协议文档要求 Redis 吊销集合,im-server 里 `RevocationChecker` 只有占位实现),登出后令牌在 `exp` 之前仍然有效,靠短有效期缓解 | 部分修复(吊销未做) |
| SEC-06 | 模拟支付通道 `SimulatedPaymentChannel` 是 `@Component`,永远成功。`POST /recharges` 对任何登录用户都是印钞机,prod profile 也不例外 | 高 | `AuthConfigurationTest#simulatedChannelOnlyWhenExplicitlyEnabled`;`ApiAuthSecurityTest#fund` 在测试配置下可充值 | 仅在 `payim.channel.simulated=true` 时装配。`application.yml`(本机开发)默认开启,`application-prod.yml` 关闭:prod 下没有真实 `PaymentChannel` 时应用因缺 Bean 启动失败,而不是悄悄允许无限充值 | 已修 |
| SEC-07 | 金额篡改:负数、0、溢出、超大金额、客户端指定手续费、字符串金额 | 中 | `ApiAuthSecurityTest#clientCannotChooseFeeAndAmountsAreBounded`、`RedPacketSecurityTest#hugeTotalsAreRejectedInsteadOfOverflowing`、`invalidShapesRejected`、`AuthConfigurationTest` | 原有防护已足够:金额 `@Positive`、`Math.multiplyExact/addExact`、账本 `balance` 溢出检查、手续费只由服务端 `fee-bps` 计算(请求体里的 `fee` 被忽略)。新增:单笔上限 `MAX_AMOUNT_CENT`=1 亿分;`toUserId` 必须为正;`channel` 限 `[A-Za-z0-9_-]{1,32}`;`fee-bps` 必须在 [0,10000],否则启动失败;Jackson 关闭标量强转(`"100"` 不再被当成 100);红包总额上限 `MAX_TOTAL`=1e12 分。红包 `splitRandom` 里 `2 * remaining` 在总额 > Long.MAX/2 时溢出成负数,会拆出负份额,现在总额越界直接 `INVALID_ARGUMENT` | 已修 |
| SEC-08 | 并发竞态:双花、重复收款、重复退回、重复领取、同键并发重放 | 低 | `ConcurrencySecurityTest`(5 个用例)、`RedPacketSecurityTest#sameUserHammeringClaimIsPaidOnce`、`expireTwiceRefundsOnce`,以及原有的 `TransferServiceTest`/`RedPacketConcurrencyTest` | 原设计已有防护:账户版本号乐观锁 + `CHECK(balance>=0)`、转账状态 `UPDATE ... WHERE status=...` CAS、凭证 `idem_key` 唯一约束、红包槽位唯一索引。本次补了更强的回归测试:30 路并发混合转账/提现争同一笔余额只成功 1 次;20 路并发确认只入账一次;40 路并发拒收+撤销只退一次;每个用例结束后跑账本不变式(借贷平衡、余额=分录累计、D/C 两侧合计相等)。只在 H2 上跑过 | 已验证(仅 H2) |
| SEC-09 | 注入:SQL、日志、JSON/CSV | 低 | `ApiAuthSecurityTest#sqlAndJsonInjectionInUserControlledStringsIsInert`;`ReconciliationTest`(CSV 公式注入防护原有) | 全部 JDBC 调用用参数绑定;`InsertIgnore` 拼接的只有代码里的常量。outbox 载荷与对账 JSON 用 Jackson 序列化,不拼字符串;CSV 导出对 `= + - @` 开头的单元格加前缀。pay-service 没有把用户输入写进日志。畸形 JSON 返回统一的 `BAD_REQUEST`,不带堆栈 | 无需修复 |
| SEC-10 | 转账单 id 为自增整数;`confirm`/`refund` 对非当事人返回 403、对不存在返回 404,可探测哪些 id 存在 | 低 | `strangersCannotReadOrActOnSomeoneElsesTransfer`(固化当前行为) | 只修了 GET(见 SEC-03)。`confirm`/`refund` 的 403/404 差异保留:这些 id 本身不含敏感信息,探测到存在也无法操作 | 未修(接受) |
| SEC-11 | pay-service 无限流、无请求体大小限制,单用户可高频调用充值/转账或发超大 JSON | 中 | 无(需要压测) | 未修。依赖网关/反向代理限流和 `client_max_body_size`;应用内至少应加每用户令牌桶 | 未修 |
| SEC-12 | 转账给不存在的用户:资金进托管户,24 小时后退回发送者。不会丢钱,但会造成无效挂账 | 低 | 无 | 未修。需要用户服务校验收款人存在 | 未修 |

### 2.2 im-server

| 编号 | 风险 | 等级 | 复现 | 修复 | 状态 |
|---|---|---|---|---|---|
| IM-01 | 伪造 sender:客户端让服务端把消息记在别人名下 | 低 | `security::sender_is_always_the_authenticated_uid`、`client_msg_id_dedup_is_scoped_per_sender` | 原有防护已足够:`SendMsgReq` 没有 sender 字段,`sender_uid` 只取自已验签连接的 `Session`;单聊 `conv_id` 由(调用者,对端)推出,无法写入别人之间的会话;去重键是 `(sender_uid, client_msg_id)`,不同用户撞同一个 `client_msg_id` 互不影响。补了回归测试 | 已验证 |
| IM-02 | 越权读/写会话:同步、已读、PushAck、发送。另有非规范 `conv_id`(`s:01:2`、`s:+1:2`、`g:07`)能被解析成合法会话,每个变体都能在 `user_conv` 里创建新行(存储放大) | 中 | `security::outsider_cannot_read_ack_or_mark_read_others_conversations`、`removed_group_member_loses_access`、`non_canonical_conv_ids_are_rejected`(修复前后者失败) | 成员校验原本就有。`parse_conv_id` 现在要求规范形式(与 `single_conv_id`/`group_conv_id` 输出逐字相同) | 已修 |
| IM-03 | 客户端冒充系统消息/支付事件(`System`、`RedPacketEvent`、`TransferEvent`) | 低 | `security::client_cannot_forge_system_or_event_messages` | 原有防护:保留类型一律 `INVALID_ARGUMENT`,系统消息只能经 `post_system`(sender_uid=0)。补了测试 | 已验证 |
| IM-04 | JWT:令牌有效期无上限(签发方出错就得到永不过期令牌);`nbf` 不检查;开发用 HS256 密钥在生产环境可被误开,且无长度要求 | 中 | `auth::tests::rejects_overlong_ttl_and_future_nbf`、`alg_none_and_missing_exp_rejected`、`gateway::tests::overlong_lifetime_token_is_rejected_at_gateway`、`token_for_other_audience_or_stolen_device_is_rejected` | 有效期上限 24h(`JwtVerifier::with_max_ttl_s` 可调),校验 `nbf`。`IM_ENV=production` 时设置 `IM_JWT_DEV_HS256_SECRET` 直接 panic 拒绝启动,短于 32 字节告警。算法混淆、`alg=none`、`aud`、`did` 绑定设备原本就有测试 | 已修 |
| IM-05 | `/metrics` 与 `/ws` 同端口,匿名可读在线人数、帧量等运营数据 | 中 | `gateway::tests::metrics_token_protects_metrics_endpoint` | 新增 `Gateway::with_metrics_token` 与环境变量 `IM_METRICS_TOKEN`:设置后需要 `Authorization: Bearer`(常量时间比较)。**未设置时仍匿名可读**,生产必须设置,或在网络层只对 Prometheus 开放 | 已修(需配置) |
| IM-06 | Ping 不计入限流:已鉴权连接可无限发 Ping,每个都触发一次 Pong 写入 | 中 | `gateway::tests::ping_flood_is_rate_limited_and_disconnected` | Ping 与业务帧共用令牌桶,超限静默丢弃,累计超过 `rate_violation_limit` 以 4008 断开 | 已修 |
| IM-07 | `SyncReq` 游标数量无上限:一个 64 KB 帧可带数千个游标,每个触发一次成员校验和存储查询(请求放大) | 中 | `security::sync_rejects_cursor_amplification`、`sync_limit_is_clamped` | 单次最多 200 个游标(`MAX_SYNC_CURSORS`),超出返回 `INVALID_ARGUMENT`。`limit_per_conv` 原本就被钳制到 500。**空游标同步最多返回 100 个会话 × 500 条,仍可放大**,未处理 | 已修(空游标放大未修,低) |
| IM-08 | 媒体 `url`/`thumb_url` 不校验协议:`javascript:`、`data:`、`file:` 会原样存储并推给所有客户端,客户端渲染成链接/资源即成存储型 XSS 或本地文件读取 | 中 | `security::media_urls_must_be_http_or_https` | 只允许 `http(s)://`,长度 ≤ 2048,不含空白和控制字符 | 已修 |
| IM-09 | 资源耗尽:超大帧、连接数、慢消费者、鉴权前占连接 | 低 | 原有 `oversized_frame_closes_connection`、`connection_limit_returns_503`、`auth_timeout_closes_4001`、`rate_limit_returns_error_and_eventually_disconnects` | 原有防护:帧 64 KB 上限(超限断开)、单机连接 12 万、5 秒鉴权超时、每连接有界下发队列、慢消费者断开、令牌桶限流。**没有单 IP 连接数限制**:在负载均衡器后所有连接来自同一 IP,按 IP 限制会误伤,应在 LB/防火墙层做 | 未修(部署层) |
| IM-10 | 伪造红包/转账消息(盗用别人的 `pay_order_no`,或不付款发空红包) | 中 | `security::pay_verifier_sees_authenticated_sender_and_rejection_blocks_delivery`、`transfer_in_group_is_rejected_and_never_reaches_verifier`;原有 `validation_rejects_bad_requests` | 设计上安全:没有配置 `PayOrderVerifier` 时红包/转账消息一律拒绝;配置后校验器收到的 `sender_uid` 是已鉴权身份,校验失败不落库、不占 seq。**生产实现不存在**(只有 trait):实现时必须校验订单属于该 sender、状态已支付、未绑定过、金额与消息一致,并原子绑定 | 已验证(实现待做) |
| IM-11 | 支付事件消费端完全信任 MQ 载荷(会话、`actor_uid`、金额),无签名;`biz_id` 无长度限制 | 中 | 无 | 未修。MQ 必须有 ACL,只允许 pay-service 的 outbox 中继写入对应主题;长期可对载荷加 HMAC。幂等键里的 `biz_id` 应限长 | 未修 |
| IM-12 | 吊销:`jti`/uid 吊销集合未接 Redis,封禁/登出后令牌在 `exp` 前仍可建立新连接 | 中 | 无 | 未修,与 SEC-05 同一项。有效期上限 24h 缓解,生产应把令牌有效期设为 ≤ 2h(协议文档建议) | 未修 |

## 3. 修改清单

### 3.1 新增/修改的文件

pay-service(`/Users/suzheng/Documents/pay-im/pay-service/`):

- 新增 `auth/JwtVerifier.java`、`auth/AuthFilter.java`、`auth/AuthConfiguration.java`、`auth/AuthException.java`,删除 `auth/package-info.java` 占位。
- 修改 `api/PayController.java`(身份来自 `AuthFilter.UID_ATTR`)、`api/ApiHeaders.java`(删除 `USER_ID`)、`api/Dtos.java`(金额上限、`toUserId` 为正、`channel` 格式)。
- 修改 `account/SimulatedPaymentChannel.java`(条件装配)、`transfer/TransferService.java`(`fee-bps` 范围校验)。
- 新增 `redpacket/ClaimAuthorizer.java`,修改 `RedPacketService`、`RedPacketConfiguration`、`RedPacketException`(新增 `FORBIDDEN`)、`AmountSplitter`(`MAX_TOTAL`)。
- 修改 `resources/application.yml`、`application-prod.yml`。
- 新增测试:`auth/JwtVerifierTest`、`auth/AuthConfigurationTest`、`auth/ApiAuthSecurityTest`、`auth/TestTokens`、`transfer/ConcurrencySecurityTest`、`redpacket/RedPacketSecurityTest`、`src/test/resources/application.properties`。

im-server(`/Users/suzheng/Documents/pay-im/im-server/`):

- 修改 `src/gateway/auth.rs`(TTL 上限、`nbf`)、`src/gateway/server.rs`(Ping 限流、`/metrics` 令牌)、`src/main.rs`(生产禁用 HS256、`IM_METRICS_TOKEN`)、`src/core/service.rs`(游标上限、媒体 URL 校验)、`src/core/types.rs`(规范 `conv_id`)。
- 新增测试:`tests/security.rs`(11 个),`src/gateway/tests.rs` 追加 4 个,`src/gateway/auth.rs` 追加 2 个。

### 3.2 对现有测试的修改(均为适配新鉴权,没有删除或放宽断言)

| 文件 | 修改 | 原因 |
|---|---|---|
| `pay-service/src/test/java/com/payim/pay/api/PayApiTest.java` | 请求头 `X-User-Id` 换成 `Authorization: Bearer <HS256 测试令牌>` | 旧头不再被识别 |
| `pay-service/src/test/java/com/payim/pay/reconcile/ReconciliationTest.java` | 对 `/internal/reconcile/**` 的 `MockMvc` 请求加 `X-Internal-Key` 头,新增常量 `INTERNAL_KEY` | 内部接口现在需要密钥 |
| `im-server/src/core/types.rs` 的 `conv_id_roundtrip` | 非法 conv_id 列表追加 `s:01:2`、`s:+1:2`、`g:07`、`g:+7` | 只增加断言 |

`src/test/resources/application.properties` 为测试配置了 HS256 开发密钥和内部密钥,所有 `@SpringBootTest` 都用它启动。

## 4. 客户端对接(给前端 / web-demo)

### 4.1 pay-service 现在需要 `Authorization: Bearer <JWT>`

所有 `/api/pay/v1/**` 请求必须带:

```
Authorization: Bearer <access token>
Idempotency-Key: <UUID>        # 所有 POST 仍然必填
```

- **不再识别 `X-User-Id`**,带了也会被忽略;没有合法令牌返回 `401`,响应体 `{"code":"UNAUTHORIZED","message":"authentication required"}`,并带 `WWW-Authenticate: Bearer`。失败原因不区分(过期、签名错、audience 错都是同一个 401)。
- 令牌与 IM WebSocket 登录用的是同一把密钥、同一种令牌。pay-service 要求 `aud` 包含 `payim-pay`;`aud` 可以是字符串或数组,想让一个令牌同时用于 IM 和支付,签发 `"aud": ["payim-im", "payim-pay"]`。IM 另外要求 `did` 与 `AuthReq.device_id` 一致,pay-service 不检查 `did`。
- 必须有 `sub`(用户 id,**字符串**形式的正整数,如 `"1001"`)、`exp`(必填,有效期不得超过 24 小时,建议 ≤ 2 小时)。`nbf` 若存在会被检查。
- 余额、转账等接口里的用户身份一律取自 `sub`。接口没有 `userId` 参数,也不能通过任何参数查别人。

### 4.2 本地开发怎么拿令牌

开发环境用 HS256 共享密钥(只能用于非 prod):

```
# pay-service
PAY_JWT_DEV_HS256_SECRET=dev-secret-dev-secret-dev-secret-1234   # ≥ 32 字节
PAY_INTERNAL_KEY=dev-internal-key-1234                            # 仅内部接口用,前端不要用
# im-server(同一个值即可共用令牌)
IM_JWT_DEV_HS256_SECRET=dev-secret-dev-secret-dev-secret-1234
```

没有设置任何验签密钥时 pay-service 启动失败,这是有意的。

生成开发令牌(Python 标准库):

```python
import base64, hashlib, hmac, json, time
def b64(b): return base64.urlsafe_b64encode(b).rstrip(b"=").decode()
def token(uid, secret, ttl=3600):
    h = b64(json.dumps({"alg": "HS256", "typ": "JWT"}).encode())
    p = b64(json.dumps({"sub": str(uid), "exp": int(time.time()) + ttl,
                        "aud": ["payim-im", "payim-pay"], "did": "web-demo"}).encode())
    sig = hmac.new(secret.encode(), f"{h}.{p}".encode(), hashlib.sha256).digest()
    return f"{h}.{p}.{b64(sig)}"
print(token(1001, "dev-secret-dev-secret-dev-secret-1234"))
```

生产:公钥放文件,`PAY_JWT_PUBLIC_KEY_FILE`(PEM,X.509 SubjectPublicKeyInfo),`PAY_JWT_ALG`=`ES256`(默认)或 `RS256`,可选 `PAY_JWT_KID`、`PAY_JWT_AUDIENCE`。与 im-server 的 `IM_JWT_PUBLIC_KEY_FILE` 指向同一把公钥。`PAY_JWT_DEV_HS256_SECRET` 在 `prod` profile 下会让应用启动失败。

### 4.3 接口行为变化

| 项 | 变化 |
|---|---|
| 金额 | 单笔上限 `100000000` 分(100 万元),超过返回 `400 BAD_REQUEST`。字符串金额(`"100"`)返回 400,必须是 JSON 数字 |
| `toUserId` | 必须是正整数,否则 400 |
| `channel` | 只允许 `[A-Za-z0-9_-]`,最长 32 字符,否则 400 |
| `GET /transfers/{id}` | 非当事人返回 `404`(之前是 `403`) |
| 手续费 | 请求体里的 `fee` 等多余字段被忽略,手续费只由服务端配置决定,见响应里的 `fee` |
| 模拟通道 | `/recharges`、`/withdrawals` 在默认开发配置下可用(`payim.channel.simulated=true`);prod 下没有真实支付通道时应用起不来 |
| `/internal/**` | 前端不能调用。需要 `X-Internal-Key`,只给服务端定时任务/运维用 |
| `/actuator/health` | 仍然公开。其他 actuator 路径需要令牌 |
| 未知路径 | 未带令牌时返回 401 而不是 404 |

### 4.4 IM WebSocket 的变化

- `AuthReq.token` 的有效期不得超过 24 小时,否则 `AUTH_FAILED`(close 4002)。续期仍然是在同一连接上发新的 `AuthReq`。
- `Ping` 与业务帧共用每秒 20 条的限流桶:正常心跳(25 秒一次)不受影响,洪泛会被限流并最终以 4008 断开。
- 媒体消息(`Image`/`Voice`/`Video`/`File`)的 `url`、`thumb_url` 只接受 `http://`、`https://`,长度 ≤ 2048,不能含空白。其他协议返回 `INVALID_ARGUMENT`。
- `SyncReq.cursors` 最多 200 个,超出返回 `INVALID_ARGUMENT`;需要更多会话时分批发送。
- 如果运维设置了 `IM_METRICS_TOKEN`,`/metrics` 需要 `Authorization: Bearer`。

## 5. 验证结果

| 命令 | 结果 |
|---|---|
| `cd pay-service && mvn -B -o verify`(Maven 3.9.9,JDK 21,H2,含 spotless 检查) | BUILD SUCCESS,119 个测试 0 失败(新增 40 个) |
| `cd im-server && cargo test` | 42 + 16 + 8 + 11 = 77 个测试 0 失败(新增 17 个) |
| `cd im-server && cargo clippy --all-targets -- -D warnings` | 通过 |
| `cd im-server && cargo fmt --check` | 通过 |

## 6. 未验证项与残留风险

- **PostgreSQL 与 Redis 未验证**:所有并发测试(SEC-08)在 H2 + 内存实现上跑,账本乐观锁、`CHECK` 约束、红包 Lua 脚本在真实库上的行为需要集成环境确认。
- **生产密钥路径**:`ES256`/`RS256` 验签有单元测试(`JwtVerifierTest`,运行时生成密钥对),没有用 im-server 实际签发的令牌做跨服务联调。JWKS 拉取与密钥轮换未实现(两个服务都只支持单把静态公钥)。
- **TLS**:协议要求 `wss://`,本次没有验证任何 TLS 配置;令牌在明文链路上等于裸奔。
- **红包 HTTP 接口不存在**:SEC-04 的修复停在 `ClaimAuthorizer` 接口。接口落地时需要重新审查(令牌 uid、资格校验、限流)。
- **im-server 的 `main.rs` 没有装配 `ImCore`/`CoreDispatcher`**(`Gateway` 用的是 `NoopDispatcher`),所以 IM 的消息收发路径只在测试里被覆盖,没有端到端运行过。
- **未修**:SEC-11(pay-service 限流与请求体大小)、SEC-12(转账给不存在的用户)、IM-09(单 IP 连接限制,属于部署层)、IM-11(MQ 载荷无签名)、IM-12/SEC-05(令牌吊销)。
- 未做依赖漏洞扫描(`cargo audit`、OWASP dependency-check)、未做模糊测试、未审查 `deploy/` 与 CI 配置的密钥管理。
