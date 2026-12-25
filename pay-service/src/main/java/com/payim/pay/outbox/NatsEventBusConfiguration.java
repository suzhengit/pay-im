package com.payim.pay.outbox;

import java.time.Duration;
import org.springframework.beans.factory.annotation.Value;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;

/** {@code payim.eventbus=nats} 时装配 NATS JetStream 实现;默认 memory 见 {@link OutboxConfiguration}。 */
@Configuration(proxyBeanMethods = false)
@ConditionalOnProperty(name = "payim.eventbus", havingValue = "nats")
public class NatsEventBusConfiguration {

  @Bean(destroyMethod = "close")
  NatsEventBus natsEventBus(
      @Value("${payim.nats.url:nats://localhost:4222}") String url,
      @Value("${payim.nats.user:}") String user,
      @Value("${payim.nats.password:}") String password,
      @Value("${payim.nats.token:}") String token,
      @Value("${payim.nats.publish-timeout-ms:5000}") long publishTimeoutMs,
      @Value("${payim.nats.duplicate-window-seconds:120}") long duplicateWindowSec,
      @Value("${payim.nats.max-age-days:7}") long maxAgeDays,
      @Value("${payim.nats.replicas:1}") int replicas) {
    return new NatsEventBus(
        new NatsEventBus.Settings(
            url,
            user,
            password,
            token,
            Duration.ofMillis(publishTimeoutMs),
            Duration.ofSeconds(duplicateWindowSec),
            Duration.ofDays(maxAgeDays),
            replicas));
  }
}
