package com.payim.pay.transfer;

/** 退回原因:REJECTED 收款方拒收,CANCELLED 发送方撤销,EXPIRED 超时(定时任务)。 */
public enum RefundReason {
  REJECTED,
  CANCELLED,
  EXPIRED
}
