# 日终对账(任务 2.6)

代码:`/Users/suzheng/Documents/pay-im/pay-service/src/main/java/com/payim/pay/reconcile/`。设计依据:`docs/ledger-design.md` §8。

**原则:对账只读、只报告。** 它不会修改账户余额、分录、红包或转账,所有差异写入 `recon_diff`,由人工按下文流程处理。

## 1. 校验项

所有检查在一个 `REPEATABLE_READ` 只读事务内完成,各项看到同一份快照。校验范围是全账本当前状态,`biz_date` 是批次标签(默认昨日),不是数据过滤条件。

| 差错类型 `diff_type` | 检查内容 | `ref_type` / `ref_id` | expected / actual |
|---|---|---|---|
| `BALANCE_MISMATCH` | 账户余额 = 分录累计(同向加、反向减) | `account` / 账户 id | 分录累计 / 账户余额 |
| `UNBALANCED_JOURNAL` | 每张凭证借方合计 = 贷方合计 | `journal` / 凭证 id | 借方合计 / 贷方合计 |
| `EMPTY_JOURNAL` | 凭证至少有一条分录 | `journal` / 凭证 id | 空 / 0 |
| `DUPLICATE_ENTRY` | 同一凭证内无相同(账户、方向、金额)的重复分录 | `journal_entry` / `凭证id:账户id` | 1 / 重复条数 |
| `DUPLICATE_JOURNAL` | 同一业务单对 `RP_CREATE/RP_REFUND/TRF_CREATE/TRF_CONFIRM/TRF_REFUND` 只有一张凭证 | `journal_biz` / `业务类型:业务单号` | 1 / 凭证数 |
| `GLOBAL_IMBALANCE` | 全账本 D 类余额合计 = C 类余额合计(试算平衡) | `ledger` / `ALL` | C 合计 / D 合计 |
| `ESCROW_MISMATCH` | 转账 `PENDING_CONFIRM` 中间户 = amount;红包 `OPEN` 中间户 = 剩余金额 | `transfer` 或 `red_packet` / 单号 | 应有余额 / 实际余额 |
| `ESCROW_RESIDUAL` | 终态单据中间户应为 0(转账 COMPLETED/REFUNDED/INIT;红包 FINISHED/EXPIRED/REFUNDED_FAILED) | 同上 | 0 / 实际余额 |
| `ESCROW_MISSING` | 应有中间户的单据找不到中间户 | 同上 | 应有余额 / 空 |
| `ORPHAN_ESCROW` | 有余额的中间户没有对应单据 | `account` / 账户 id | 0 / 余额 |
| `PACKET_AMOUNT_MISMATCH` | 红包 总额 = 剩余 + 已领 | `red_packet` / 红包 id | 总额 / 剩余+已领 |

`diff_amount = actual - expected`,任一为空时为空。`detail` 里带账户归属(如 `USER:1000014`)、业务类型和单号,便于定位。

红包状态为 `CREATED`(尚未冻结资金)的不核对。红包 `EXPIRED` 后 `remaining_amount` 保留为退回金额,中间户应为 0;退回失败(`REFUNDED_FAILED`)或过期未退回时会报 `ESCROW_RESIDUAL`。

### 红包数据来源

红包持久化目前只有内存实现,库里没有 `red_packet` 表。对账模块通过接口 `RedPacketFactSource` 读取红包事实(id、状态、总额、剩余、已领)。PostgreSQL 版红包仓库就绪后,提供一个读 `red_packet` / `red_packet_slot` 的实现并注册为 Spring Bean 即可,无需改对账代码。未提供时使用空实现,红包核对被跳过(`ORPHAN_ESCROW` 红包部分也跳过)。

## 2. 数据表(迁移 `V20_1__reconciliation.sql`)

- `recon_batch`:`(biz_date, recon_type)` 唯一;`status` 为 `RUNNING / CLEAN / HAS_DIFF`;`trigger_type` 为 `SCHEDULED / MANUAL`。
- `recon_diff`:`(batch_id, diff_type, ref_type, ref_id)` 唯一;`status` 为 `OPEN / INVESTIGATING / RESOLVED / WRITTEN_OFF`,另有 `handler`、`resolution`、`fix_journal` 供人工处理时填写。

同日重跑:旧批次的差错全部仍是 `OPEN` 时,删除旧批次并重跑;只要有一条被处理过(非 `OPEN`),拒绝重跑(HTTP 409)。同日批次正在运行(1 小时内 `RUNNING`)时同样拒绝。

## 3. 触发方式

| 配置 | 默认 | 含义 |
|---|---|---|
| `payim.reconcile.enabled` | `false` | 总开关。关闭时不创建对账服务、定时任务和接口 |
| `payim.reconcile.schedule-enabled` | `true`(模块开启后) | 是否启用定时任务 |
| `payim.reconcile.cron` | `0 30 2 * * *` | 每天 02:30 对昨日对账 |
| `payim.reconcile.zone` | `Asia/Shanghai` | cron 与"昨日"的时区 |

手动触发与报表接口(内部接口,项目暂无鉴权,网关不得对外暴露 `/internal/**`):

- `POST /internal/reconcile/run?bizDate=2026-12-24`:`bizDate` 缺省为昨日;返回 JSON 报表。
- `GET /internal/reconcile/batches/{id}`(或 `/report.json`):JSON 报表。
- `GET /internal/reconcile/batches/{id}/report.csv`:CSV,列为 `batch_id,biz_date,diff_type,ref_type,ref_id,expected,actual,diff_amount,status,detail`。以 `= + - @` 开头的文本会加前缀单引号以防公式注入。

多实例部署时多个实例会同时触发定时任务;`recon_batch` 唯一约束保证只有一个实例成功建批次,其余记录错误日志后返回。

## 4. 差错处理流程(人工)

1. 收到告警或查看报表:`recon_batch.status = HAS_DIFF`,从 `recon_diff` 找 `OPEN` 项。
2. 先分级:
   - 内部不平衡(`BALANCE_MISMATCH`、`UNBALANCED_JOURNAL`、`EMPTY_JOURNAL`、`DUPLICATE_ENTRY`、`GLOBAL_IMBALANCE`)是账本被绕过正常路径修改的信号。暂停相关账户动账,先查数据库审计日志与最近发布,再处理。
   - 业务口径差错(`ESCROW_*`、`ORPHAN_ESCROW`、`PACKET_AMOUNT_MISMATCH`、`DUPLICATE_JOURNAL`)先对照业务单据与凭证(`journal` 的 `biz_type/biz_id`)判断是单据错还是账错。
3. 把差错置 `INVESTIGATING` 并填 `handler`。
4. 修复只允许两种动作:**补记**(新凭证,幂等键由业务单号派生)或**冲正**(`LedgerService.reverse`,借贷对调的新凭证)。禁止直接改余额或改、删分录。
5. 处理后置 `RESOLVED`,填 `resolution` 与 `fix_journal`;确认无需处理的置 `WRITTEN_OFF` 并写明原因。
6. 全部差错处理完后,按需重跑当日对账确认零差错(重跑前需先把旧批次保留或按业务要求处理,见第 2 节规则)。

## 5. 限制与未覆盖

- 通道对账(`channel_statement` 与 `channel_order`)和悬挂单检查不在本任务范围,仍按 `docs/ledger-design.md` §8.1 设计待实现。
- 校验的是对账运行时刻的全账本状态,不是 `biz_date` 当天的历史快照。
- 在 PostgreSQL 上,触发器会阻止修改/删除分录和负余额,篡改类差错在真实库里更难出现,但对账仍作为兜底检查。测试在 H2(无触发器)上人为篡改数据验证。
- 大账本上余额核对是全表聚合,账户和分录规模增长后需改为按增量或按分区校验。
