package com.payim.pay.reconcile;

import java.time.Clock;
import java.time.ZoneId;
import java.util.List;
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
    // 红包持久化实现就绪前使用空实现(跳过红包核对)
    return new ReconciliationService(jdbc, tm, src.getIfAvailable(EmptyFacts::new), clock);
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

  private static final class EmptyFacts implements RedPacketFactSource {
    @Override
    public List<RedPacketFact> list() {
      return List.of();
    }

    @Override
    public boolean authoritative() {
      return false;
    }
  }
}
