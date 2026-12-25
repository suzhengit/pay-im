package com.payim.pay.redpacket;

import static com.payim.pay.account.TestSupport.assertLedgerConsistent;
import static com.payim.pay.account.TestSupport.newUser;
import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import com.payim.pay.account.FundingService;
import com.payim.pay.account.InsertIgnore;
import com.payim.pay.account.LedgerService;
import com.payim.pay.outbox.OutboxPayEventPublisher;
import com.payim.pay.outbox.OutboxRepository;
import com.payim.pay.outbox.PayEvent;
import com.payim.pay.outbox.PayEventPublisher;
import java.time.Duration;
import java.util.Random;
import java.util.UUID;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.transaction.PlatformTransactionManager;
import org.springframework.transaction.support.TransactionTemplate;

/**
 * 事务边界(任务 6):红包创建/领取/退回的"数据库状态 + 账本 + outbox 事件"在同一事务内,任一环节失败整体回滚。 用真实 JDBC 仓储、真实
 * LedgerServiceImpl、真实 OutboxPayEventPublisher(MANDATORY 事务)。
 */
@SpringBootTest
class JdbcRedPacketTransactionTest {
  @Autowired JdbcTemplate jdbc;
  @Autowired PlatformTransactionManager tm;
  @Autowired InsertIgnore insertIgnore;
  @Autowired LedgerService ledger;
  @Autowired FundingService funding;
  @Autowired OutboxPayEventPublisher outbox;

  MutableClock clock = new MutableClock();

  JdbcRedPacketRepository repo() {
    return new JdbcRedPacketRepository(jdbc, tm, insertIgnore);
  }

  RedPacketService svc(LedgerPort port, PayEventPublisher events) {
    TransactionTemplate tt = new TransactionTemplate(tm);
    return new RedPacketService(repo(), port, new InMemoryClaimStock(), clock, new Random(3))
        .withEventPublisher(events)
        .withTransactions(
            new RedPacketService.TxRunner() {
              @Override
              public <T> T run(java.util.function.Supplier<T> work) {
                return tt.execute(st -> work.get());
              }
            });
  }

  long funded(long amount) {
    long u = newUser();
    funding.recharge(u, UUID.randomUUID().toString(), "SIM", amount);
    return u;
  }

  int outboxRows(String dedupKey) {
    return jdbc.queryForObject(
        "SELECT COUNT(*) FROM outbox WHERE event_id = ?",
        Integer.class,
        OutboxRepository.eventIdOf(dedupKey));
  }

  String outboxPayload(String dedupKey) {
    return jdbc.queryForObject(
        "SELECT payload FROM outbox WHERE event_id = ?",
        String.class,
        OutboxRepository.eventIdOf(dedupKey));
  }

  int journals(String idemKey) {
    return jdbc.queryForObject(
        "SELECT COUNT(*) FROM journal WHERE idem_key = ?", Integer.class, idemKey);
  }

  int claimedSlots(long id) {
    return jdbc.queryForObject(
        "SELECT COUNT(*) FROM red_packet_slot WHERE red_packet_id = ? AND claimer_id IS NOT NULL",
        Integer.class,
        id);
  }

  /** 记账端口包装:可注入失败。 */
  static class FlakyLedger implements LedgerPort {
    final LedgerPort real;
    volatile boolean failPay;

    FlakyLedger(LedgerPort real) {
      this.real = real;
    }

    public void freezeToEscrow(long id, long sender, long amt) {
      real.freezeToEscrow(id, sender, amt);
    }

    public void payFromEscrow(long id, long claimer, long amt) {
      if (failPay) {
        throw new IllegalStateException("ledger down");
      }
      real.payFromEscrow(id, claimer, amt);
    }

    public void refundFromEscrow(long id, long sender, long amt) {
      real.refundFromEscrow(id, sender, amt);
    }
  }

  @Test
  void claimWritesOutboxEventsInTheSameTransactionWithConversation() {
    long a = funded(1_000);
    long b = newUser();
    RedPacketService s = svc(new LedgerServiceAdapter(ledger), outbox);
    RedPacketView p =
        s.create(
            "k" + UUID.randomUUID(), a, "g:4242", RedPacketKind.FIXED, 100, 1, Duration.ofHours(1));
    assertThat(s.claim(p.id(), b).amount()).isEqualTo(100);

    String claimed = "redpacket.claimed:" + p.id() + ":" + b;
    assertThat(outboxRows(claimed)).isEqualTo(1);
    assertThat(outboxPayload(claimed))
        .contains("\"conv_id\":\"g:4242\"")
        .contains("\"event\":\"CLAIMED\"");
    assertThat(outboxRows("redpacket.finished:" + p.id())).isEqualTo(1);
    assertThat(outboxPayload("redpacket.finished:" + p.id())).contains("\"conv_id\":\"g:4242\"");

    // 重复领取:不重复入账,事件按业务键去重(仍只有一行)
    assertThat(s.claim(p.id(), b).firstTime()).isFalse();
    assertThat(outboxRows(claimed)).isEqualTo(1);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void ledgerFailureRollsBackSlotAndWritesNoEvent() {
    long a = funded(1_000);
    long b = newUser();
    FlakyLedger flaky = new FlakyLedger(new LedgerServiceAdapter(ledger));
    RedPacketService s = svc(flaky, outbox);
    RedPacketView p =
        s.create(
            "k" + UUID.randomUUID(), a, "g:1", RedPacketKind.FIXED, 200, 2, Duration.ofHours(1));

    flaky.failPay = true;
    assertThatThrownBy(() -> s.claim(p.id(), b)).isInstanceOf(IllegalStateException.class);
    assertThat(claimedSlots(p.id())).isZero();
    RedPacketView after = repo().find(p.id()).orElseThrow();
    assertThat(after.remainingCount()).isEqualTo(2);
    assertThat(after.remainingAmount()).isEqualTo(200);
    assertThat(after.status()).isEqualTo(RedPacketStatus.OPEN);
    assertThat(outboxRows("redpacket.claimed:" + p.id() + ":" + b)).isZero();

    flaky.failPay = false; // 恢复后份额还在,可以正常领
    assertThat(s.claim(p.id(), b).amount()).isEqualTo(100);
    assertThat(claimedSlots(p.id())).isEqualTo(1);
  }

  @Test
  void outboxFailureRollsBackTheMoneyAndTheSlotTogether() {
    long a = funded(1_000);
    long b = newUser();
    PayEventPublisher[] pub = {outbox};
    RedPacketService s = svc(new LedgerServiceAdapter(ledger), e -> pub[0].publish(e));
    RedPacketView p =
        s.create(
            "k" + UUID.randomUUID(), a, "g:1", RedPacketKind.FIXED, 100, 1, Duration.ofHours(1));

    pub[0] =
        (PayEvent e) -> {
          outbox.publish(e); // 事件已写入,随后"崩溃"
          throw new IllegalStateException("crash after writing outbox");
        };
    assertThatThrownBy(() -> s.claim(p.id(), b)).isInstanceOf(IllegalStateException.class);

    // 事件、入账、槽位一起消失
    assertThat(outboxRows("redpacket.claimed:" + p.id() + ":" + b)).isZero();
    assertThat(journals("rp:claim:" + p.id() + ":" + b)).isZero();
    assertThat(claimedSlots(p.id())).isZero();
    assertThat(ledger.userBalance(b)).isZero();
    assertThat(repo().find(p.id()).orElseThrow().status()).isEqualTo(RedPacketStatus.OPEN);

    pub[0] = outbox; // 重试成功
    assertThat(s.claim(p.id(), b).amount()).isEqualTo(100);
    assertThat(outboxRows("redpacket.claimed:" + p.id() + ":" + b)).isEqualTo(1);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void publisherOutsideTransactionIsRefused() {
    // MANDATORY:不在事务内写 outbox 直接报错,不会悄悄产生"资金已动、事件丢失"
    PayEvent e = com.payim.pay.outbox.PayEvents.redPacketFinished(1, clock.instant());
    assertThatThrownBy(() -> outbox.publish(e))
        .isInstanceOf(org.springframework.transaction.IllegalTransactionStateException.class);
  }

  @Test
  void expiryRefundAndEventAreAtomic() {
    long a = funded(1_000);
    long b = newUser();
    RedPacketService s = svc(new LedgerServiceAdapter(ledger), outbox);
    RedPacketView p =
        s.create(
            "k" + UUID.randomUUID(), a, "g:77", RedPacketKind.FIXED, 300, 3, Duration.ofHours(1));
    s.claim(p.id(), b);
    assertThat(ledger.userBalance(a)).isEqualTo(700);

    clock.advance(Duration.ofHours(2));
    assertThat(s.expire(p.id())).isEqualTo(200);
    assertThat(ledger.userBalance(a)).isEqualTo(900);
    assertThat(repo().find(p.id()).orElseThrow().status()).isEqualTo(RedPacketStatus.EXPIRED);
    assertThat(outboxRows("redpacket.expired:" + p.id())).isEqualTo(1);
    assertThat(outboxPayload("redpacket.expired:" + p.id())).contains("\"conv_id\":\"g:77\"");
    assertThat(s.expire(p.id())).isZero(); // 幂等
    assertLedgerConsistent(jdbc);
  }

  @Test
  void expiryEventFailureRollsBackRefundAndMarksRefundFailed() {
    long a = funded(1_000);
    RedPacketService s =
        svc(
            new LedgerServiceAdapter(ledger),
            e -> {
              throw new IllegalStateException("outbox down");
            });
    RedPacketView p =
        s.create(
            "k" + UUID.randomUUID(), a, "g:77", RedPacketKind.FIXED, 300, 3, Duration.ofHours(1));
    clock.advance(Duration.ofHours(2));
    assertThatThrownBy(() -> s.expire(p.id())).isInstanceOf(IllegalStateException.class);
    // 退回记账随事务回滚:钱仍在中间户,状态转 REFUNDED_FAILED 等待人工(对账会报 ESCROW_RESIDUAL)
    assertThat(journals("rp:refund:" + p.id())).isZero();
    assertThat(ledger.userBalance(a)).isEqualTo(700);
    assertThat(repo().find(p.id()).orElseThrow().status())
        .isEqualTo(RedPacketStatus.REFUNDED_FAILED);
    assertLedgerConsistent(jdbc);
  }
}
