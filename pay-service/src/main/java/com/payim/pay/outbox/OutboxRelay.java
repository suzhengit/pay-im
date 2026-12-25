package com.payim.pay.outbox;

import java.time.Clock;
import java.time.Duration;
import java.time.Instant;
import java.util.List;
import java.util.Optional;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/**
 * 中继器:轮询到期的 outbox 行并投递到 {@link EventBus}。
 *
 * <ol>
 *   <li>抢租约(CAS 写 locked_until),多实例互不重复;持有者宕机后租约过期,他人接管。
 *   <li>投递成功后标记 PUBLISHED。若在"投递成功"与"标记"之间宕机,行会再次被投递(至少一次),靠 eventId 去重。
 *   <li>投递失败:attempts+1,指数退避({@code base * 2^(attempts-1)},封顶 {@code maxBackoff});达到 {@code
 *       maxAttempts} 转 DEAD,等待人工处理/对账告警。
 * </ol>
 */
public class OutboxRelay {
  private static final Logger LOG = LoggerFactory.getLogger(OutboxRelay.class);

  private final OutboxRepository repo;
  private final EventBus bus;
  private final Clock clock;
  private final int batchSize;
  private final Duration lease;
  private final Duration baseBackoff;
  private final Duration maxBackoff;
  private final int maxAttempts;

  public OutboxRelay(
      OutboxRepository repo,
      EventBus bus,
      Clock clock,
      int batchSize,
      Duration lease,
      Duration baseBackoff,
      Duration maxBackoff,
      int maxAttempts) {
    this.repo = repo;
    this.bus = bus;
    this.clock = clock;
    this.batchSize = batchSize;
    this.lease = lease;
    this.baseBackoff = baseBackoff;
    this.maxBackoff = maxBackoff;
    this.maxAttempts = maxAttempts;
  }

  public int runOnce() {
    return runOnce(clock.instant());
  }

  /** 处理一批到期事件,返回成功投递并确认的条数。{@code now} 可注入以便测试时间推进。 */
  public int runOnce(Instant now) {
    List<Long> due = repo.findDue(now, batchSize);
    int ok = 0;
    for (long id : due) {
      Optional<OutboxRecord> rec = repo.claim(id, now, now.plus(lease));
      if (rec.isEmpty()) {
        continue; // 被其他中继器抢走
      }
      OutboxRecord r = rec.get();
      try {
        bus.publish(r.subject(), r.eventId(), r.payload());
      } catch (RuntimeException e) {
        fail(r, now, e);
        continue;
      }
      try {
        repo.markPublished(r.id(), now);
        ok++;
      } catch (RuntimeException e) {
        // 已投递但确认失败:租约到期后会重投,消费端按 eventId 去重
        LOG.warn("outbox {} delivered but ack failed; will redeliver after lease", r.eventId(), e);
      }
    }
    return ok;
  }

  private void fail(OutboxRecord r, Instant now, RuntimeException e) {
    int attempts = r.attempts() + 1;
    boolean dead = attempts >= maxAttempts;
    Instant next = now.plus(backoff(attempts));
    LOG.warn(
        "outbox {} publish failed (attempt {}){}",
        r.eventId(),
        attempts,
        dead ? " -> DEAD" : "",
        e);
    repo.markFailed(r.id(), attempts, next, dead, e.toString());
  }

  Duration backoff(int attempts) {
    long shift = Math.min(attempts - 1, 20);
    Duration d = baseBackoff.multipliedBy(1L << shift);
    return d.compareTo(maxBackoff) > 0 ? maxBackoff : d;
  }
}
