package com.payim.pay.account;

import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.stereotype.Component;

/**
 * 模拟通道:立即成功,流水号 SIM-{kind}-{orderId};通道名为 FAIL 时模拟失败。
 *
 * <p><b>它会凭空给任何登录用户充值</b>,所以只在 {@code payim.channel.simulated=true} 时装配(默认配置为开发便利打开,prod profile
 * 关闭)。生产必须提供真实 {@link PaymentChannel},否则应用因缺少 Bean 而启动失败,而不是悄悄允许无限印钱。
 */
@Component
@ConditionalOnProperty(name = "payim.channel.simulated", havingValue = "true")
public class SimulatedPaymentChannel implements PaymentChannel {

  @Override
  public Result execute(String channel, Kind kind, long orderId, long amount) {
    if ("FAIL".equalsIgnoreCase(channel)) {
      return new Result(false, null);
    }
    return new Result(true, "SIM-" + kind.name().charAt(0) + "-" + orderId);
  }
}
