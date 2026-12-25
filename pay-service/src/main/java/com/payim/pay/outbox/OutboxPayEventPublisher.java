package com.payim.pay.outbox;

import java.time.Clock;
import org.springframework.stereotype.Component;
import org.springframework.transaction.annotation.Propagation;
import org.springframework.transaction.annotation.Transactional;

/** 把事件写入 outbox 表。{@code MANDATORY}:必须处于调用方的资金事务中,否则直接报错,杜绝"事务外写 outbox"导致的状态与事件脱节。 */
@Component
public class OutboxPayEventPublisher implements PayEventPublisher {
  private final OutboxRepository repo;
  private final Clock clock;

  public OutboxPayEventPublisher(OutboxRepository repo, Clock clock) {
    this.repo = repo;
    this.clock = clock;
  }

  @Override
  @Transactional(propagation = Propagation.MANDATORY)
  public void publish(PayEvent event) {
    repo.insert(event, clock.instant());
  }
}
