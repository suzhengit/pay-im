package com.payim.pay.account;

/** 外部支付通道抽象。真实通道对接后替换实现即可,账务逻辑不变。 */
public interface PaymentChannel {

  enum Kind {
    RECHARGE,
    WITHDRAW
  }

  /** 通道调用结果。success=false 表示通道明确失败(不动账)。 */
  record Result(boolean success, String channelTxn) {}

  Result execute(String channel, Kind kind, long orderId, long amount);
}
