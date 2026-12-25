package com.payim.pay.account;

import org.springframework.stereotype.Component;

/** 模拟通道:立即成功,流水号 SIM-{kind}-{orderId};通道名为 FAIL 时模拟失败。 */
@Component
public class SimulatedPaymentChannel implements PaymentChannel {

  @Override
  public Result execute(String channel, Kind kind, long orderId, long amount) {
    if ("FAIL".equalsIgnoreCase(channel)) {
      return new Result(false, null);
    }
    return new Result(true, "SIM-" + kind.name().charAt(0) + "-" + orderId);
  }
}
