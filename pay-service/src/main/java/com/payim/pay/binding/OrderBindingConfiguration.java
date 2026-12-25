package com.payim.pay.binding;

import com.payim.pay.redpacket.RedPacketRepository;
import com.payim.pay.transfer.TransferService;
import java.time.Clock;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.jdbc.core.JdbcTemplate;

/** 支付单绑定装配。红包模块未启用时,红包支付单一律按"不存在"处理,转账照常。 */
@Configuration(proxyBeanMethods = false)
public class OrderBindingConfiguration {

  @Bean
  OrderBindingService orderBindingService(
      JdbcTemplate jdbc,
      TransferService transfers,
      ObjectProvider<RedPacketRepository> redPackets,
      Clock clock) {
    return new OrderBindingService(jdbc, transfers, redPackets.getIfAvailable(), clock);
  }

  @Bean
  OrderBindingController orderBindingController(OrderBindingService service) {
    return new OrderBindingController(service);
  }
}
