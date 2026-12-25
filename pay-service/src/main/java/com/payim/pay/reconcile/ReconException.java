package com.payim.pay.reconcile;

/** 对账批次冲突(已有人工处理过的批次、同日正在运行等)。 */
public class ReconException extends RuntimeException {
  public ReconException(String message) {
    super(message);
  }
}
