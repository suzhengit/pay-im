# PayIM 支付层复式账本设计

配套 DDL: `/Users/suzheng/Documents/pay-im/docs/ledger-schema.sql`(PostgreSQL 14+)。

> 验证状态:本机没有 PostgreSQL / Docker,DDL 未实际执行。已用 pglast(PostgreSQL 官方解析器)通过全部 46 条语句的语法检查,PL/pgSQL 函数体除 4 个触发器函数外也通过解析(这 4 个是 pglast 对触发器函数的 JSON 输出问题,不是语法错误)。上线前请在 PG 上跑一遍并补并发测试(见第 9 节)。

## 1. 设计原则

1. **金额**:`bigint`,单位为分。库内不出现浮点和 `numeric`。
2. **复式**:每笔资金变动是一张凭证(`journal`),含至少两条分录(`journal_entry`),借方合计 = 贷方合计。
3. **只增不改**:凭证和分录由触发器禁止 UPDATE/DELETE。更正靠冲正凭证(`ledger_reverse`)。
4. **余额是分录的缓存**:`account.balance` 与分录累计值必须一致,日终对账校验。
5. **所有资金动作只通过 `ledger_post()`**,业务代码不直接改 `account.balance`。

## 2. 账户体系

| owner_type | 数量 | normal_side | 含义 | 允许为负 |
|---|---|---|---|---|
| `USER` | 每用户 1 个 | C | 用户可用余额(平台对用户的负债) | 否 |
| `RP_ESCROW` | **每个红包 1 个** | C | 红包中间户,发红包时入金,领取/退回时出金 | 否 |
| `TRF_ESCROW` | **每笔转账 1 个** | C | 转账中间户,待确认期间暂存资金 | 否 |
| `FEE` | 全局 1 个(id=2) | C | 手续费收入 | 否 |
| `EXTERNAL_CLEARING` | 每通道 1 个(id=1 起) | D | 银行/第三方支付清算户(资产) | 是 |

余额规则:分录方向与 `normal_side` 相同则余额增加,相反则减少。负债类账户(C)贷记增加、借记减少;清算户(D)借记增加。

**为什么每个红包/转账一个中间户**:
- 中间户余额天然等于该单的剩余待分配金额,对账时一条 SQL 即可定位到具体红包。
- `balance >= 0` 的 CHECK 约束成为"超发"的最后一道物理防线:即使应用层和槽位逻辑全部出错,一个红包也无法领出比存入更多的钱。
- 不同红包的领取操作落在不同账户行,避免所有红包争抢同一个"红包总中间户"的行锁。代价是账户行数增长,可对终态且余额为 0 的中间户做归档。

## 3. 记账分录规则

D = 借,C = 贷。括号内为该账户余额变化。

| 业务 | biz_type | 借 | 贷 | 幂等键 |
|---|---|---|---|---|
| 充值 | RECHARGE | 清算户(+) | 用户(+) | `recharge:{channel}:{channel_txn}` |
| 提现 | WITHDRAW | 用户(-) | 清算户(-) | `withdraw:{order_id}` |
| 发红包 | RP_CREATE | 发送者(-) | 红包中间户(+) | `rp:create:{packet_id}` |
| 领红包 | RP_CLAIM | 红包中间户(-) | 领取者(+) | `rp:claim:{packet_id}:{user_id}` |
| 红包过期退回 | RP_REFUND | 红包中间户(-) | 发送者(+) | `rp:refund:{packet_id}` |
| 发起转账 | TRF_CREATE | 发送者(-)`amount+fee` | 转账中间户(+)`amount`;手续费户(+)`fee` | `trf:create:{transfer_id}` |
| 收款确认 | TRF_CONFIRM | 转账中间户(-) | 接收者(+) | `trf:confirm:{transfer_id}` |
| 转账退回 | TRF_REFUND | 转账中间户(-) | 发送者(+) | `trf:refund:{transfer_id}` |
| 冲正 | ADJUST | 原凭证贷方账户 | 原凭证借方账户 | `reverse:{原 journal_id}` |

说明:
- 手续费在发起转账时收取,退回时默认不退还手续费。要退还的话在 `transfer_refund` 增加一条"手续费户借、发送者贷"的分录即可。
- 红包本身不收手续费。
- 恒等式:任一时刻,所有账户中 D 类余额合计 = C 类余额合计(清算户余额 = 用户 + 中间户 + 手续费户余额之和,即平台对外实际持有的资金)。

## 4. 幂等键设计

分三层,任何一层重放都不会重复动账。

1. **请求层**:客户端为每次"发红包 / 发转账"生成 UUID,存入 `red_packet.idem_key`、`transfer.idem_key`(UNIQUE)。重试、双击、网关超时重发都会命中同一行。函数先查后插,并用 `INSERT ... ON CONFLICT DO NOTHING` 处理并发插入:输的一方读取赢的一方的 id 返回。
2. **领取层**:唯一索引 `red_packet_slot(red_packet_id, claimer_id) WHERE claimer_id IS NOT NULL`,同一用户对同一红包只能领一次。重复请求直接返回首次金额。
3. **账本层**:`journal.idem_key UNIQUE`。键由业务单号派生(见上表),不是随机值。`ledger_post` 先 `INSERT ... ON CONFLICT DO NOTHING`:
   - 插入成功 → 首次执行,继续动账;
   - 冲突 → 返回已有 `journal.id`,不再动账;
   - 冲突但 `payload_hash` 不同 → 抛错(同键不同内容,说明调用方有 bug,不能静默吞掉)。

外部通道回调:`channel_order` 上 `(channel, channel_txn)` 唯一索引,通道重复通知只会命中同一订单。

幂等键与业务写在**同一个数据库事务**里。journal 插入和余额更新要么一起提交要么一起回滚,不会出现"幂等键占住了但钱没动"的状态。

## 5. 订单状态机

### 5.1 红包

```mermaid
stateDiagram-v2
    [*] --> CREATED: 创建订单(未入账)
    CREATED --> OPEN: 扣发送者余额入红包中间户成功(待领取)
    OPEN --> OPEN: 有人领取, remaining_count-1
    OPEN --> FINISHED: 最后一份被领走(领完)
    OPEN --> EXPIRED: 到期, 剩余金额退回发送者(过期退回)
    EXPIRED --> REFUNDED_FAILED: 退回记账失败, 人工处理
    FINISHED --> [*]
    EXPIRED --> [*]
```

`red_packet_create` 在一个事务内完成建单、建中间户、预分配槽位、扣款并置为 `OPEN`。余额不足时 CHECK 抛错,整个事务回滚,不会留下 `CREATED` 的脏单。`CREATED` 只在事务内瞬时存在,保留它是为了将来拆成多事务(例如接入外部支付先收款)时状态机不用改。`REFUNDED_FAILED` 仅供应用层在重试退回多次失败时人工标记。

触发器 `trg_rp_transition` 拒绝任何不在图中的迁移,例如 `FINISHED -> OPEN`、`EXPIRED -> OPEN`。

### 5.2 转账

```mermaid
stateDiagram-v2
    [*] --> INIT: 发起(未入账)
    INIT --> PENDING_CONFIRM: 扣发送者 amount+fee, 入转账中间户(待确认)
    PENDING_CONFIRM --> COMPLETED: 收款人确认, 中间户入收款人(到账)
    PENDING_CONFIRM --> REFUNDED: 拒收/超时/撤销, 中间户退回发送者
    COMPLETED --> [*]
    REFUNDED --> [*]
```

`COMPLETED` 与 `REFUNDED` 互斥:`transfer_confirm` 和 `transfer_refund` 都先对 `transfer` 行 `FOR UPDATE`,后进入的一方看到的已是终态,确认方抛错、退回方抛错(同一动作的重复调用则直接返回)。因此"到期瞬间收款人点确认、定时任务同时退回"只会成功一个。

## 6. 如何防超发

超发 = 一个红包被领出的总额大于存入的总额,或份数超过设定值。设计上五层叠加:

1. **创建时锁定资金**:发红包的同一事务里,总额已从发送者转入该红包专属中间户。红包存在即资金已在账。不存在"先发出去、后扣钱"的窗口。
2. **预分配槽位**:创建时把每一份的金额算好写入 `red_packet_slot`,且校验 `sum(slots) = total_amount`、每份 ≥ 1 分。领取只是认领一个已存在的槽位,不在领取时现算金额,所以并发下不会"两个人都算到最后一份剩余额"。
3. **串行化同一红包的领取**:`red_packet_claim` 开头 `SELECT ... FROM red_packet WHERE id = ? FOR UPDATE`。同一红包的领取排队,不同红包互不影响。持锁期间依次完成:查重 → 取下一个空槽 → 记账 → 更新剩余。队列等待时间只有一个事务的长度。
4. **约束兜底**(应用层有 bug 也拦得住):
   - `red_packet.CHECK (remaining_amount >= 0 AND remaining_count >= 0 AND remaining_amount <= total_amount ...)`;
   - `account.CHECK (allow_negative OR balance >= 0)`:中间户余额不可能被领成负数;
   - 槽位主键 `(red_packet_id, seq)` 和 `(red_packet_id, claimer_id)` 唯一索引。
5. **对账发现**:`v_recon_red_packet` 校验中间户余额 = 剩余金额、终态时余额为 0、`total = remaining + 已领`。

热点红包(万人大群)的吞吐受第 3 点限制,约为 1 / 单事务耗时(每秒数百次量级)。如果不够,可把槽位拆到 Redis 做预占(`LPOP` 一个槽位),成功后再落库记账;落库失败则 `RPUSH` 回槽位,并以账本为准。此方案没有在本 DDL 中实现。

## 7. 如何防重复扣款

| 重复来源 | 防线 |
|---|---|
| 客户端重试/双击发红包、发转账 | 请求幂等键 UNIQUE,命中则返回原订单,不再扣款 |
| 网关超时后重发 | 同上;幂等键和扣款在同一事务,不会"键存在但没扣"或"扣了但键不存在" |
| 同一用户重复抢同一红包 | 槽位唯一索引 + `rp:claim:{id}:{user}` 凭证幂等键,返回首次金额 |
| 消息队列/定时任务重复投递(过期退回、确认转账) | 状态 CAS(`FOR UPDATE` 后判断状态)+ 凭证幂等键 `*:refund:*`、`*:confirm:*`,终态下调用直接空操作 |
| 通道回调重复通知 | `(channel, channel_txn)` 唯一索引 |
| 并发扣同一账户 | `ledger_post` 对涉及账户按 `account_id` 升序 `FOR UPDATE`(同时避免死锁),余额 CHECK 防透支 |
| 同键不同金额(调用方 bug) | `payload_hash` 不一致时抛错 |
| 错误冲正 | `journal.reverses_id` 唯一索引,一笔凭证只能被冲正一次 |

**调用约定**:应用层遇到网络超时/未知结果时,用同一个幂等键重试,不要换键。业务单号由数据库生成(IDENTITY),重试时靠请求幂等键找回。

## 8. 对账方案

### 8.1 日终对账(T+1 凌晨,biz_date = 昨日,`recon_batch` 记录批次,同日同类型唯一)

内部对账(`LEDGER_INTERNAL` / `BIZ_VS_LEDGER`),SQL 视图见 DDL,全部应返回 0 行:

| 检查 | 视图 | 含义 |
|---|---|---|
| 余额 = 分录累计 | `v_recon_balance_mismatch` | 缓存余额与分录重算一致 |
| 凭证借贷平衡 | `v_recon_unbalanced_journal` | 逐张凭证 D = C |
| 红包中间户 | `v_recon_red_packet` | 余额 = 剩余金额;终态为 0;`total = 剩余 + 已领` |
| 转账中间户 | `v_recon_transfer` | 待确认 = amount,终态为 0 |
| 悬挂单 | `v_recon_stuck_order` | 过期 1 小时仍 OPEN / PENDING_CONFIRM,INIT 超 10 分钟 |

通道对账(`CHANNEL`):导入通道账单到 `channel_statement`,与 `channel_order` 做全外连接(`v_recon_channel`),分四类差异:

| diff_type | 含义 | 处理 |
|---|---|---|
| `CHANNEL_MISSING_LOCAL` | 通道成功,本地无/未成功(长款) | 用通道流水补单入账(`recharge:{channel}:{txn}` 幂等,可安全重放);提现类则查询通道后补记 |
| `LOCAL_MISSING_CHANNEL` | 本地成功,通道无(短款) | 先向通道查单;确认失败则冲正本地凭证并通知用户 |
| `AMOUNT_MISMATCH` | 金额不一致 | 以通道为准,冲正后按通道金额重记,并升级人工 |
| `STATUS_MISMATCH` | 状态不一致 | 查单后按终态修正本地订单,必要时补/冲凭证 |

另外校验:`EXTERNAL_CLEARING` 户余额变动合计 = 通道账单充值净额 - 提现净额。

### 8.2 差错处理

1. 日终任务把每条差异写入 `recon_diff`(状态 `OPEN`),`(batch, diff_type, ref_type, ref_id)` 唯一,重跑不重复。
2. 分级:金额 ≤ 阈值且类型明确的(通道长款补单)自动处理;内部不平衡(`BALANCE_MISMATCH`、`UNBALANCED_JOURNAL`)一律告警并暂停相关账户动账,人工介入。
3. 处理动作只有两种:**补记**(新凭证,幂等键由业务单号派生)和**冲正**(`ledger_reverse(journal_id, memo)`,借贷对调的新凭证,`reverses_id` 指向原凭证)。禁止直接改余额或改分录。
4. 处理后 `recon_diff.status` 置 `RESOLVED`,记录 `handler`、`resolution`、`fix_journal`;确认无需处理的置 `WRITTEN_OFF`。
5. `recon_batch.status` 在所有 diff 解决后才置 `CLEAN`;存在 OPEN 差异时次日对账前发出提醒。
6. 实时辅助:定时任务扫描过期红包/转账,调用 `red_packet_expire` / `transfer_refund('EXPIRED')`,幂等,可重复执行。

## 9. 并发与测试清单(上线前必做)

在真实 PostgreSQL 上用多连接压测:

1. 同一红包 N 个用户并发领取:已领总额 = 总额,份数不超,中间户余额为 0,`v_recon_*` 全空。
2. 同一用户并发领同一红包 100 次:只记一笔分录,金额一致。
3. 同一幂等键并发发红包/转账 100 次:仅一个订单、一次扣款。
4. 到期时刻并发"确认转账"与"过期退回":恰好一个成功。
5. 并发互转(A→B、B→A)压测:无死锁(按 id 升序加锁)。
6. 同键异内容调用 `ledger_post`:抛 22023。
7. 对 `journal`/`journal_entry` 执行 UPDATE/DELETE:被触发器拒绝。
8. 事务内故意写不平衡分录:提交时被约束触发器拒绝。

## 10. 已知限制

- `ledger_post` 的分录用 jsonb 传参,便于演示;吞吐敏感时可换成数组类型参数或应用层批量 INSERT(需保持加锁顺序)。
- 单币种(CNY)账户唯一键已含 `currency`,多币种需再加汇兑户与凭证按币种平衡校验。
- 红包金额随机算法(二倍均值法)在应用层实现,数据库只校验结果合法性。
- 账户终态中间户的归档、`journal_entry` 按月分区未包含在 DDL 中。
- 未实现用户账户冻结时对"在途"的细粒度处理;`status <> 'ACTIVE'` 的账户目前整体拒绝记账。
