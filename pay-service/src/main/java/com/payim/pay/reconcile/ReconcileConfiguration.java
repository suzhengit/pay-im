package com.payim.pay.reconcile;

import java.time.Clock;
import java.time.ZoneId;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.beans.factory.annotation.Value;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.scheduling.annotation.EnableScheduling;
import org.springframework.transaction.PlatformTransactionManager;

/**
 * 对账模块装配,默认关闭({@code payim.reconcile.enabled=true} 开启服务与手动触发接口)。 定时任务另由 {@code
 * payim.reconcile.schedule-enabled}(开启模块后默认 true)控制。
 */
@Configuration(proxyBeanMethods = false)
@ConditionalOnProperty(name = "payim.reconcile.enabled", havingValue = "true")
@EnableScheduling
public class ReconcileConfiguration {

  @Bean
  ReconciliationService reconciliationService(
      JdbcTemplate jdbc,
      PlatformTransactionManager tm,
      ObjectProvider<RedPacketFactSource> src,
      Clock clock) {
    // 默认读 red_packet 表真正核对;应用提供自己的 RedPacketFactSource Bean 时以它为准
    return new ReconciliationService(
        jdbc, tm, src.getIfUnique(() -> new JdbcRedPacketFactSource(jdbc)), clock);
  }

  @Bean
  @ConditionalOnProperty(
      name = "payim.reconcile.schedule-enabled",
      havingValue = "true",
      matchIfMissing = true)
  ReconcileJob reconcileJob(
      ReconciliationService service,
      Clock clock,
      @Value("${payim.reconcile.zone:Asia/Shanghai}") String zone) {
    return new ReconcileJob(service, clock, ZoneId.of(zone));
  }
}
