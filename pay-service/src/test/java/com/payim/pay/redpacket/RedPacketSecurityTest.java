package com.payim.pay.redpacket;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import java.time.Duration;
import java.util.List;
import java.util.Random;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.Test;

/** SEC-04(领取资格 / 非群成员)、SEC-06(金额溢出)、SEC-08(同一用户并发重复领取)。 */
class RedPacketSecurityTest {
  MutableClock clock = new MutableClock();
  InMemoryLedgerPort ledger = new InMemoryLedgerPort();
  InMemoryRedPacketRepository repo = new InMemoryRedPacketRepository();
  InMemoryClaimStock stock = new InMemoryClaimStock();
  RedPacketService svc = new RedPacketService(repo, ledger, stock, clock, new Random(7));

  RedPacketView packet(long total, int n) {
    ledger.deposit(1, total);
    return svc.create(
        "k" + System.nanoTime(), 1, RedPacketKind.RANDOM, total, n, Duration.ofHours(1));
  }

  @Test
  void nonMemberCannotClaimAndDoesNotConsumeShares() {
    // 红包所在群的成员:10、11、12
    Set<Long> members = Set.of(10L, 11L, 12L);
    svc.withClaimAuthorizer((packetId, userId) -> members.contains(userId));
    RedPacketView p = packet(3000, 3);

    for (long outsider : new long[] {99, 98, 1_000_000}) {
      assertThatThrownBy(() -> svc.claim(p.id(), outsider))
          .isInstanceOfSatisfying(
              RedPacketException.class,
              e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.FORBIDDEN));
      assertThat(ledger.balance(outsider)).isZero();
    }
    // 外人反复尝试不会吃掉份额:三个成员仍能把红包领完,总额守恒。
    long sum = 0;
    for (long m : members) {
      sum += svc.claim(p.id(), m).amount();
    }
    assertThat(sum).isEqualTo(3000);
    assertThat(ledger.escrowBalance(p.id())).isZero();
  }

  @Test
  void authorizerIsCheckedBeforeStockIsTouched() {
    svc.withClaimAuthorizer((packetId, userId) -> false);
    RedPacketView p = packet(1000, 2);
    assertThatThrownBy(() -> svc.claim(p.id(), 5)).isInstanceOf(RedPacketException.class);
    // 未授权时也不应因红包不存在而泄露存在性差异之外的状态:库存原样可领。
    svc.withClaimAuthorizer(ClaimAuthorizer.ALLOW_ALL);
    assertThat(svc.claim(p.id(), 5).firstTime()).isTrue();
    assertThat(svc.claim(p.id(), 6).firstTime()).isTrue();
  }

  @Test
  void sameUserHammeringClaimIsPaidOnce() throws Exception {
    RedPacketView p = packet(10_000, 10);
    int threads = 50;
    ExecutorService pool = Executors.newFixedThreadPool(threads);
    CountDownLatch go = new CountDownLatch(1);
    AtomicInteger first = new AtomicInteger();
    Set<Long> amounts = ConcurrentHashMap.newKeySet();
    List<Future<?>> fs = new java.util.ArrayList<>();
    for (int i = 0; i < threads; i++) {
      fs.add(
          pool.submit(
              () -> {
                go.await();
                var r = svc.claim(p.id(), 42);
                if (r.firstTime()) {
                  first.incrementAndGet();
                }
                amounts.add(r.amount());
                return null;
              }));
    }
    go.countDown();
    for (Future<?> f : fs) {
      f.get(30, TimeUnit.SECONDS);
    }
    pool.shutdown();
    assertThat(first.get()).isEqualTo(1);
    assertThat(amounts).hasSize(1);
    assertThat(ledger.balance(42)).isEqualTo(amounts.iterator().next());
    assertThat(ledger.totalFunds()).isEqualTo(10_000);
  }

  @Test
  void expireTwiceRefundsOnce() {
    RedPacketView p = packet(1000, 2);
    svc.claim(p.id(), 5);
    clock.advance(Duration.ofHours(2));
    long first = svc.expire(p.id());
    long second = svc.expire(p.id());
    assertThat(first).isPositive();
    assertThat(second).isZero();
    assertThat(ledger.totalFunds()).isEqualTo(1000);
  }

  @Test
  void hugeTotalsAreRejectedInsteadOfOverflowing() {
    // 2 * remaining 会溢出 long 的总额:修复前拆出负数份额。
    for (long total :
        new long[] {Long.MAX_VALUE, Long.MAX_VALUE / 2 + 1, AmountSplitter.MAX_TOTAL + 1}) {
      assertThatThrownBy(() -> AmountSplitter.splitRandom(total, 3, new Random(1)))
          .isInstanceOfSatisfying(
              RedPacketException.class,
              e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.INVALID_ARGUMENT));
    }
    for (long total :
        new long[] {Long.MAX_VALUE - Long.MAX_VALUE % 3, AmountSplitter.MAX_TOTAL + 2}) {
      assertThat(total % 3).isZero();
      assertThatThrownBy(() -> AmountSplitter.splitFixed(total, 3))
          .isInstanceOf(RedPacketException.class);
    }
    // 上限本身可拆,且每份为正、总和精确。
    long[] parts = AmountSplitter.splitRandom(AmountSplitter.MAX_TOTAL, 200, new Random(3));
    assertThat(java.util.Arrays.stream(parts).sum()).isEqualTo(AmountSplitter.MAX_TOTAL);
    assertThat(java.util.Arrays.stream(parts).allMatch(x -> x > 0)).isTrue();
  }

  @Test
  void invalidShapesRejected() {
    ledger.deposit(1, 1_000_000);
    for (int count : new int[] {0, -1, AmountSplitter.MAX_COUNT + 1, Integer.MIN_VALUE}) {
      assertThatThrownBy(
              () ->
                  svc.create(
                      "c" + count, 1, RedPacketKind.RANDOM, 1000, count, Duration.ofHours(1)))
          .isInstanceOf(RedPacketException.class);
    }
    for (long total : new long[] {0, -1, Long.MIN_VALUE}) {
      assertThatThrownBy(
              () -> svc.create("t" + total, 1, RedPacketKind.RANDOM, total, 3, Duration.ofHours(1)))
          .isInstanceOf(RedPacketException.class);
    }
    assertThat(ledger.balance(1)).isEqualTo(1_000_000);
  }
}
