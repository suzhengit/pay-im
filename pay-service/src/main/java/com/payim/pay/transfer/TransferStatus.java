package com.payim.pay.transfer;

/** 转账状态机: INIT -> PENDING_CONFIRM -> COMPLETED | REFUNDED。 */
public enum TransferStatus {
  INIT,
  PENDING_CONFIRM,
  COMPLETED,
  REFUNDED
}
