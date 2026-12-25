package com.payim.pay.reconcile;

/** 差错类型。 */
public enum DiffType {
  /** 账户余额 != 分录累计。 */
  BALANCE_MISMATCH,
  /** 凭证借方合计 != 贷方合计。 */
  UNBALANCED_JOURNAL,
  /** 凭证没有任何分录。 */
  EMPTY_JOURNAL,
  /** 同一凭证内出现相同账户/方向/金额的重复分录。 */
  DUPLICATE_ENTRY,
  /** 同一业务单对同一业务类型出现多张凭证。 */
  DUPLICATE_JOURNAL,
  /** 全账本 D 类余额合计 != C 类余额合计。 */
  GLOBAL_IMBALANCE,
  /** 中间户余额 != 应有余额(红包为剩余金额,转账为待确认金额)。 */
  ESCROW_MISMATCH,
  /** 终态单据的中间户余额不为 0。 */
  ESCROW_RESIDUAL,
  /** 应有中间户的单据找不到中间户账户。 */
  ESCROW_MISSING,
  /** 中间户有余额但找不到对应单据。 */
  ORPHAN_ESCROW,
  /** 红包 总额 != 剩余 + 已领。 */
  PACKET_AMOUNT_MISMATCH
}
