package com.payim.pay.redpacket;

import com.payim.pay.outbox.PayEventPublisher;
import java.time.Clock;
import java.time.Duration;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.boot.autoconfigure.condition.ConditionalOnBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.data.redis.core.StringRedisTemplate;
import org.springframework.scheduling.annotation.EnableScheduling;

/**
 * 红包模块装配,默认关闭({@code payim.redpacket.enabled=true} 开启)。需要应用提供 {@link
 * RedPacketRepository}(PostgreSQL 实现)、{@link LedgerPort}(LedgerService 适配器)、{@link
 * StringRedisTemplate}。
 */
@Configuration(proxyBeanMethods = false)
@ConditionalOnProperty(name = "payim.redpacket.enabled", havingValue = "true")
@EnableScheduling
public class RedPacketConfiguration {
  @Bean
  @ConditionalOnBean(StringRedisTemplate.class)
  ClaimStock claimStock(StringRedisTemplate redis) {
    return new RedisClaimStock(redis, Duration.ofDays(2));
  }

  @Bean
  @ConditionalOnBean({RedPacketRepository.class, LedgerPort.class, ClaimStock.class})
  RedPacketService redPacketService(
      RedPacketRepository repo,
      LedgerPort ledger,
      ClaimStock stock,
      ObjectProvider<PayEventPublisher> events) {
    return new RedPacketService(repo, ledger, stock, Clock.systemUTC())
        .withEventPublisher(events.getIfAvailable(() -> PayEventPublisher.NOOP));
  }

  @Bean
  @ConditionalOnBean(RedPacketService.class)
  RedPacketExpiryJob redPacketExpiryJob(RedPacketService service) {
    return new RedPacketExpiryJob(service, 100);
  }
}
