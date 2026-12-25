package com.payim.pay.outbox;

import java.time.Clock;
import java.time.Duration;
import org.springframework.beans.factory.annotation.Value;
import org.springframework.boot.autoconfigure.condition.ConditionalOnMissingBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.scheduling.annotation.EnableScheduling;
import org.springframework.scheduling.annotation.Scheduled;

/**
 * outbox 装配。中继器默认关闭({@code payim.outbox.relay.enabled=true} 开启)。EventBus 由 {@code
 * payim.eventbus=memory|nats} 选择(默认 memory), nats 见 {@link NatsEventBusConfiguration}。
 */
@Configuration(proxyBeanMethods = false)
public class OutboxConfiguration {

  @Bean
  @ConditionalOnMissingBean(EventBus.class)
  @ConditionalOnProperty(name = "payim.eventbus", havingValue = "memory", matchIfMissing = true)
  EventBus eventBus() {
    return new InMemoryEventBus();
  }

  @Bean
  OutboxRelay outboxRelay(
      OutboxRepository repo,
      EventBus bus,
      Clock clock,
      @Value("${payim.outbox.relay.batch-size:100}") int batch,
      @Value("${payim.outbox.relay.lease-seconds:30}") long leaseSec,
      @Value("${payim.outbox.relay.base-backoff-ms:1000}") long baseMs,
      @Value("${payim.outbox.relay.max-backoff-ms:300000}") long maxMs,
      @Value("${payim.outbox.relay.max-attempts:20}") int maxAttempts) {
    return new OutboxRelay(
        repo,
        bus,
        clock,
        batch,
        Duration.ofSeconds(leaseSec),
        Duration.ofMillis(baseMs),
        Duration.ofMillis(maxMs),
        maxAttempts);
  }

  @Configuration(proxyBeanMethods = false)
  @ConditionalOnProperty(name = "payim.outbox.relay.enabled", havingValue = "true")
  @EnableScheduling
  static class RelayJobConfiguration {
    @Bean
    RelayJob outboxRelayJob(OutboxRelay relay) {
      return new RelayJob(relay);
    }
  }

  /** 定时轮询入口。 */
  static class RelayJob {
    private final OutboxRelay relay;

    RelayJob(OutboxRelay relay) {
      this.relay = relay;
    }

    @Scheduled(fixedDelayString = "${payim.outbox.relay.poll-ms:500}")
    void poll() {
      relay.runOnce();
    }
  }
}
