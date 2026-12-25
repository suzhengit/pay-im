package com.payim.pay.outbox;

import static com.payim.pay.account.TestSupport.assertLedgerConsistent;
import static com.payim.pay.account.TestSupport.newUser;
import static com.payim.pay.account.TestSupport.runConcurrently;
import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.payim.pay.account.FundingService;
import com.payim.pay.account.LedgerService;
import com.payim.pay.transfer.RefundReason;
import com.payim.pay.transfer.Transfer;
import com.payim.pay.transfer.TransferService;
import com.payim.pay.transfer.TransferStatus;
import java.time.Clock;
import java.time.Duration;
import java.time.Instant;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.transaction.IllegalTransactionStateException;
import org.springframework.transaction.support.TransactionTemplate;

/**
 * 故障注入:在"写 outbox 后 / 投递前 / 投递后确认前 / 中继器持租约时宕机"各点验证最终恰好处理一次、资金与事件不脱节。
 *
 * <p>"恰好一次" = 至少一次投递 + 消费端按 event_id 幂等({@link Consumer})。
 */
@SpringBootTest
class OutboxFaultInjectionTest {
  static final Duration LEASE = Duration.ofSeconds(30);
  static final Duration BASE = Duration.ofSeconds(1);
  static final ObjectMapper JSON = new ObjectMapper();

  @Autowired TransferService transfers;
  @Autowired FundingService funding;
  @Autowired LedgerService ledger;
  @Autowired OutboxRepository repo;
  @Autowired JdbcTemplate jdbc;
  @Autowired TransactionTemplate tx;
  @Autowired OutboxPayEventPublisher publisher;
  @Autowired com.payim.pay.account.InsertIgnore insertIgnore;

  /** 幂等消费端:按 event_id 去重,记录"生效"次数。 */
  static class Consumer {
    final Map<String, Integer> effects = new HashMap<>();
    final AtomicInteger received = new AtomicInteger();

    synchronized void accept(InMemoryEventBus.Delivery d) {
      received.incrementAndGet();
      effects.merge(d.eventId(), 1, (a, b) -> a);
    }

    synchronized int effectCount() {
      return effects.size();
    }
  }

  @BeforeEach
  void clean() {
    jdbc.update("DELETE FROM outbox");
  }

  private OutboxRelay relay(OutboxRepository r, EventBus bus, int maxAttempts) {
    return new OutboxRelay(
        r, bus, Clock.systemUTC(), 50, LEASE, BASE, Duration.ofMinutes(5), maxAttempts);
  }

  /** 第一次 markPublished 抛异常(模拟"投递成功但确认前宕机"),之后恢复正常。 */
  private OutboxRepository ackFailsOnce() {
    AtomicInteger n = new AtomicInteger();
    return new OutboxRepository(jdbc, insertIgnore) {
      @Override
      public void markPublished(long id, Instant now) {
        if (n.getAndIncrement() == 0) {
          throw new IllegalStateException("crash before ack");
        }
        super.markPublished(id, now);
      }
    };
  }

  private long funded(long amount) {
    long u = newUser();
    funding.recharge(u, UUID.randomUUID().toString(), "SIM", amount);
    return u;
  }

  private Transfer pending(long from, long to, long amount) {
    return transfers.create(from, to, UUID.randomUUID().toString(), amount);
  }

  private long count(String status) {
    return repo.countByStatus(status);
  }

  @Test
  void crashAfterWritingOutboxRollsBackMoneyAndEventTogether() {
    long from = funded(5000);
    long to = newUser();
    Transfer t = pending(from, to, 1000);
    jdbc.update("DELETE FROM outbox");

    assertThatThrownBy(
            () ->
                tx.executeWithoutResult(
                    s -> {
                      transfers.confirm(t.id(), to); // 落账 + 写 outbox 都在这个事务里
                      assertThat(count("PENDING")).isEqualTo(1);
                      throw new IllegalStateException("crash before commit");
                    }))
        .hasMessageContaining("crash before commit");

    assertThat(transfers.get(t.id()).status()).isEqualTo(TransferStatus.PENDING_CONFIRM);
    assertThat(ledger.userBalance(to)).isZero();
    assertThat(count("PENDING")).isZero(); // 钱没动,事件也不存在
    assertLedgerConsistent(jdbc);
  }

  @Test
  void committedThenRelayDeliversExactlyOnce() {
    long from = funded(5000);
    long to = newUser();
    Transfer t = pending(from, to, 1000);
    transfers.confirm(t.id(), to);
    assertThat(count("PENDING")).isEqualTo(1); // 事务提交后事件必定存在(中继器尚未运行 = 中继器宕机)

    InMemoryEventBus bus = new InMemoryEventBus();
    Consumer c = new Consumer();
    bus.subscribe(c::accept);
    OutboxRelay relay = relay(repo, bus, 10);
    assertThat(relay.runOnce(Instant.now())).isEqualTo(1);
    assertThat(relay.runOnce(Instant.now())).isZero();

    assertThat(count("PUBLISHED")).isEqualTo(1);
    assertThat(c.received.get()).isEqualTo(1);
    JsonNode p = payloadOf(bus.deliveries().get(0));
    assertThat(p.get("event").asText()).isEqualTo("CLAIMED");
    assertThat(p.get("biz_id").asText()).isEqualTo(String.valueOf(t.id()));
    assertThat(p.get("actor_uid").asLong()).isEqualTo(to);
    assertThat(p.get("amount_cent").asLong()).isEqualTo(1000);
  }

  @Test
  void failureBeforeDeliveryRetriesWithBackoffThenSucceeds() {
    long from = funded(5000);
    long to = newUser();
    Transfer t = pending(from, to, 500);
    transfers.confirm(t.id(), to);

    InMemoryEventBus inner = new InMemoryEventBus();
    Consumer c = new Consumer();
    inner.subscribe(c::accept);
    AtomicInteger failures = new AtomicInteger(2);
    EventBus flaky =
        (s, id, p) -> {
          if (failures.getAndDecrement() > 0) {
            throw new IllegalStateException("broker down");
          }
          inner.publish(s, id, p);
        };
    OutboxRelay relay = relay(repo, flaky, 10);
    Instant t0 = Instant.now();

    assertThat(relay.runOnce(t0)).isZero(); // 第 1 次失败,退避 1s
    assertThat(relay.runOnce(t0.plusMillis(500))).isZero(); // 未到期,不重试
    assertThat(failures.get()).isEqualTo(1);
    assertThat(relay.runOnce(t0.plusSeconds(1))).isZero(); // 第 2 次失败,退避 2s
    assertThat(relay.runOnce(t0.plusSeconds(2))).isZero(); // 1+2=3s 才到期
    assertThat(relay.runOnce(t0.plusSeconds(3))).isEqualTo(1);

    assertThat(c.received.get()).isEqualTo(1);
    assertThat(count("PUBLISHED")).isEqualTo(1);
    Integer attempts = jdbc.queryForObject("SELECT attempts FROM outbox", Integer.class);
    assertThat(attempts).isEqualTo(2);
  }

  @Test
  void crashAfterDeliveryBeforeAckRedeliversButConsumerAppliesOnce() {
    long from = funded(5000);
    long to = newUser();
    Transfer t = pending(from, to, 500);
    transfers.confirm(t.id(), to);

    OutboxRepository spy = ackFailsOnce();
    InMemoryEventBus bus = new InMemoryEventBus(); // 不开队列去重:验证最坏情况
    Consumer c = new Consumer();
    bus.subscribe(c::accept);
    OutboxRelay relay = relay(spy, bus, 10);
    Instant t0 = Instant.now();

    assertThat(relay.runOnce(t0)).isZero();
    assertThat(bus.deliveries()).hasSize(1);
    assertThat(count("PENDING")).isEqualTo(1);
    assertThat(relay.runOnce(t0.plusSeconds(5))).isZero(); // 租约内,不重复投递
    assertThat(relay.runOnce(t0.plus(LEASE).plusSeconds(1))).isEqualTo(1); // 租约过期后重投

    assertThat(bus.deliveries()).hasSize(2); // 队列层至少一次:收到两次
    assertThat(c.received.get()).isEqualTo(2);
    assertThat(c.effectCount()).isEqualTo(1); // 消费端幂等:只生效一次
    assertThat(count("PUBLISHED")).isEqualTo(1);
  }

  @Test
  void queueSideDedupByEventIdAlsoCollapsesRedelivery() {
    long from = funded(5000);
    long to = newUser();
    transfers.confirm(pending(from, to, 500).id(), to);
    OutboxRepository spy = ackFailsOnce();
    InMemoryEventBus bus = new InMemoryEventBus(true);
    OutboxRelay relay = relay(spy, bus, 10);
    Instant t0 = Instant.now();
    relay.runOnce(t0);
    relay.runOnce(t0.plus(LEASE).plusSeconds(1));
    assertThat(bus.deliveries()).hasSize(1);
    assertThat(count("PUBLISHED")).isEqualTo(1);
  }

  @Test
  void relayCrashHoldingLeaseIsRecoveredAfterLeaseExpires() {
    long from = funded(5000);
    long to = newUser();
    transfers.confirm(pending(from, to, 500).id(), to);
    Instant t0 = Instant.now();
    long id = repo.findDue(t0, 10).get(0);
    assertThat(repo.claim(id, t0, t0.plus(LEASE))).isPresent(); // 中继器 A 抢到租约后宕机

    InMemoryEventBus bus = new InMemoryEventBus();
    OutboxRelay relayB = relay(repo, bus, 10);
    assertThat(relayB.runOnce(t0.plusSeconds(10))).isZero();
    assertThat(relayB.runOnce(t0.plus(LEASE).plusSeconds(1))).isEqualTo(1);
    assertThat(bus.deliveries()).hasSize(1);
  }

  @Test
  void exhaustedRetriesGoDeadAndStopRetrying() {
    long from = funded(5000);
    long to = newUser();
    transfers.confirm(pending(from, to, 500).id(), to);
    AtomicInteger calls = new AtomicInteger();
    EventBus down =
        (s, id, p) -> {
          calls.incrementAndGet();
          throw new IllegalStateException("down");
        };
    OutboxRelay relay = relay(repo, down, 3);
    Instant t = Instant.now();
    for (int i = 0; i < 6; i++) {
      relay.runOnce(t);
      t = t.plus(Duration.ofMinutes(10));
    }
    assertThat(calls.get()).isEqualTo(3);
    assertThat(count("DEAD")).isEqualTo(1);
    assertThat(count("PENDING")).isZero();
  }

  @Test
  void businessRetriesDoNotDuplicateEvents() {
    long from = funded(5000);
    long to = newUser();
    Transfer t = pending(from, to, 500);
    transfers.confirm(t.id(), to);
    transfers.confirm(t.id(), to);
    assertThat(jdbc.queryForObject("SELECT COUNT(*) FROM outbox", Integer.class)).isEqualTo(1);

    Transfer r = pending(from, newUser(), 300);
    transfers.refund(r.id(), r.toUser(), RefundReason.REJECTED);
    transfers.refund(r.id(), r.toUser(), RefundReason.REJECTED);
    List<String> types =
        jdbc.queryForList("SELECT event_type FROM outbox ORDER BY id", String.class);
    assertThat(types).containsExactly("transfer.completed", "transfer.refunded");
    assertThat(
            jdbc.queryForObject(
                "SELECT payload FROM outbox WHERE event_type = 'transfer.refunded'", String.class))
        .contains("\"event\":\"REJECTED\"");
  }

  @Test
  void concurrentRelaysDeliverEachEventOnce() throws Exception {
    long from = funded(100_000);
    for (int i = 0; i < 20; i++) {
      long to = newUser();
      transfers.confirm(pending(from, to, 100).id(), to);
    }
    InMemoryEventBus bus = new InMemoryEventBus();
    Consumer c = new Consumer();
    bus.subscribe(c::accept);
    OutboxRelay a = relay(repo, bus, 10);
    OutboxRelay b = relay(repo, bus, 10);
    runConcurrently(
        4,
        () -> {
          a.runOnce(Instant.now());
          return b.runOnce(Instant.now());
        });
    assertThat(bus.deliveries()).hasSize(20);
    assertThat(c.effectCount()).isEqualTo(20);
    assertThat(count("PUBLISHED")).isEqualTo(20);
  }

  @Test
  void publishingOutsideATransactionIsRejected() {
    PayEvent e = PayEvents.redPacketFinished(1, Instant.now());
    assertThatThrownBy(() -> publisher.publish(e))
        .isInstanceOf(IllegalTransactionStateException.class);
    assertThat(jdbc.queryForObject("SELECT COUNT(*) FROM outbox", Integer.class)).isZero();
  }

  private static JsonNode payloadOf(InMemoryEventBus.Delivery d) {
    try {
      return JSON.readTree(d.payload());
    } catch (Exception e) {
      throw new IllegalStateException(e);
    }
  }
}
