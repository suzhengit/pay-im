package com.payim.pay.redpacket;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import java.time.Duration;
import java.util.Random;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;

class RedPacketServiceTest {
  MutableClock clock = new MutableClock();
  InMemoryLedgerPort ledger = new InMemoryLedgerPort();
  InMemoryRedPacketRepository repo = new InMemoryRedPacketRepository();
  InMemoryClaimStock stock = new InMemoryClaimStock();
  RedPacketService svc = new RedPacketService(repo, ledger, stock, clock, new Random(1));

  @BeforeEach
  void setUp() {
    ledger.deposit(1, 10_000);
  }

  RedPacketView create(String key, RedPacketKind kind, long total, int n) {
    return svc.create(key, 1, kind, total, n, Duration.ofHours(24));
  }

  @Test
  void createFreezesFundsIntoEscrow() {
    RedPacketView p = create("k1", RedPacketKind.RANDOM, 3000, 5);
    assertThat(p.status()).isEqualTo(RedPacketStatus.OPEN);
    assertThat(ledger.balance(1)).isEqualTo(7000);
    assertThat(ledger.escrowBalance(p.id())).isEqualTo(3000);
  }

  @Test
  void createIsIdempotent() {
    RedPacketView a = create("k1", RedPacketKind.RANDOM, 3000, 5);
    RedPacketView b = create("k1", RedPacketKind.RANDOM, 3000, 5);
    assertThat(b.id()).isEqualTo(a.id());
    assertThat(ledger.balance(1)).isEqualTo(7000);
  }

  @Test
  void insufficientFundsLeavesNoTrace() {
    assertThatThrownBy(() -> create("k1", RedPacketKind.RANDOM, 20_000, 5))
        .isInstanceOfSatisfying(
            RedPacketException.class,
            e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.INSUFFICIENT_FUNDS));
    assertThat(ledger.balance(1)).isEqualTo(10_000);
    // 幂等键未被占用,充值后可用同键重试
    ledger.deposit(1, 20_000);
    assertThat(create("k1", RedPacketKind.RANDOM, 20_000, 5).status())
        .isEqualTo(RedPacketStatus.OPEN);
  }

  @Test
  void fixedPacketPaysEqualShares() {
    RedPacketView p = create("k", RedPacketKind.FIXED, 1000, 4);
    for (long u = 10; u < 14; u++) {
      assertThat(svc.claim(p.id(), u).amount()).isEqualTo(250);
    }
    assertThat(repo.find(p.id()).orElseThrow().status()).isEqualTo(RedPacketStatus.FINISHED);
    assertThat(ledger.escrowBalance(p.id())).isZero();
  }

  @Test
  void claimTwiceReturnsSameAmountAndPaysOnce() {
    RedPacketView p = create("k", RedPacketKind.RANDOM, 1000, 3);
    var first = svc.claim(p.id(), 10);
    var again = svc.claim(p.id(), 10);
    assertThat(first.firstTime()).isTrue();
    assertThat(again.firstTime()).isFalse();
    assertThat(again.amount()).isEqualTo(first.amount());
    assertThat(ledger.balance(10)).isEqualTo(first.amount());
  }

  @Test
  void emptyPacketRejects() {
    RedPacketView p = create("k", RedPacketKind.FIXED, 200, 2);
    svc.claim(p.id(), 10);
    svc.claim(p.id(), 11);
    assertThatThrownBy(() -> svc.claim(p.id(), 12))
        .isInstanceOfSatisfying(
            RedPacketException.class,
            e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.EMPTY));
    // 已领过的用户仍可幂等查询
    assertThat(svc.claim(p.id(), 10).firstTime()).isFalse();
  }

  @Test
  void claimAfterExpiryRejectedAndRolledBack() {
    RedPacketView p = create("k", RedPacketKind.FIXED, 200, 2);
    clock.advance(Duration.ofHours(25));
    assertThatThrownBy(() -> svc.claim(p.id(), 10))
        .isInstanceOfSatisfying(
            RedPacketException.class,
            e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.NOT_CLAIMABLE));
    assertThat(ledger.balance(10)).isZero();
  }

  @Test
  void expireRefundsRemainingOnceAndIsIdempotent() {
    RedPacketView p = create("k", RedPacketKind.RANDOM, 1000, 4);
    long got = svc.claim(p.id(), 10).amount();
    assertThat(svc.expire(p.id())).isZero(); // 未到期
    clock.advance(Duration.ofHours(25));
    assertThat(svc.expire(p.id())).isEqualTo(1000 - got);
    assertThat(svc.expire(p.id())).isZero(); // 重复执行
    assertThat(repo.find(p.id()).orElseThrow().status()).isEqualTo(RedPacketStatus.EXPIRED);
    assertThat(ledger.balance(1)).isEqualTo(9000 + 1000 - got);
    assertThat(ledger.escrowBalance(p.id())).isZero();
    assertThat(ledger.totalFunds()).isEqualTo(10_000);
  }

  @Test
  void expireDueScansOnlyDueOpenPackets() {
    RedPacketView a = svc.create("a", 1, RedPacketKind.FIXED, 100, 2, Duration.ofHours(1));
    RedPacketView b = svc.create("b", 1, RedPacketKind.FIXED, 100, 2, Duration.ofHours(10));
    RedPacketView c = svc.create("c", 1, RedPacketKind.FIXED, 100, 1, Duration.ofHours(1));
    svc.claim(c.id(), 5); // 已领完 -> FINISHED,不再处理
    clock.advance(Duration.ofHours(2));
    assertThat(svc.expireDue(10)).isEqualTo(1);
    assertThat(repo.find(a.id()).orElseThrow().status()).isEqualTo(RedPacketStatus.EXPIRED);
    assertThat(repo.find(b.id()).orElseThrow().status()).isEqualTo(RedPacketStatus.OPEN);
    assertThat(repo.find(c.id()).orElseThrow().status()).isEqualTo(RedPacketStatus.FINISHED);
    assertThat(ledger.totalFunds()).isEqualTo(10_000);
  }

  @Test
  void expiredAllClaimedRefundsNothing() {
    RedPacketView p = svc.create("a", 1, RedPacketKind.FIXED, 100, 1, Duration.ofHours(1));
    svc.claim(p.id(), 5);
    clock.advance(Duration.ofHours(2));
    assertThat(svc.expire(p.id())).isZero();
  }

  @Test
  void redisLossIsRebuiltFromDatabase() {
    RedPacketView p = create("k", RedPacketKind.FIXED, 300, 3);
    long first = svc.claim(p.id(), 10).amount();
    stock.remove(p.id()); // 模拟 Redis 丢数据
    assertThat(svc.claim(p.id(), 10).amount()).isEqualTo(first); // 已领者仍幂等
    svc.claim(p.id(), 11);
    svc.claim(p.id(), 12);
    assertThatThrownBy(() -> svc.claim(p.id(), 13)).isInstanceOf(RedPacketException.class);
    assertThat(ledger.escrowBalance(p.id())).isZero();
  }

  @Test
  void ledgerFailureRevertsClaim() {
    LedgerPort flaky =
        new LedgerPort() {
          @Override
          public void freezeToEscrow(long packetId, long senderId, long amount) {
            ledger.freezeToEscrow(packetId, senderId, amount);
          }

          @Override
          public void payFromEscrow(long packetId, long claimerId, long amount) {
            if (claimerId == 99) {
              throw new IllegalStateException("ledger down");
            }
            ledger.payFromEscrow(packetId, claimerId, amount);
          }

          @Override
          public void refundFromEscrow(long packetId, long senderId, long amount) {
            ledger.refundFromEscrow(packetId, senderId, amount);
          }
        };
    RedPacketService s = new RedPacketService(repo, flaky, stock, clock, new Random(1));
    RedPacketView p = s.create("k", 1, RedPacketKind.FIXED, 200, 2, Duration.ofHours(1));
    assertThatThrownBy(() -> s.claim(p.id(), 99)).isInstanceOf(IllegalStateException.class);
    assertThat(repo.find(p.id()).orElseThrow().remainingCount()).isEqualTo(2);
    // 份额放回后,其他两人仍能领完
    s.claim(p.id(), 1000);
    s.claim(p.id(), 1001);
    assertThat(ledger.escrowBalance(p.id())).isZero();
  }
}
