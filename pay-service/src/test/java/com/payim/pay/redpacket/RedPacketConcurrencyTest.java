package com.payim.pay.redpacket;

import static org.assertj.core.api.Assertions.assertThat;

import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.Test;

/** 1000 人同时抢 100 个红包:总额守恒、无超发、每人每包最多领一次。 */
class RedPacketConcurrencyTest {
  static final int PACKETS = 100;
  static final int USERS = 1000;
  static final int SHARES = 10;
  static final long TOTAL = 5000; // 每包 50 元,10 份;共 5000 人次中奖(每包 10 人)

  /** 故意"撒谎"的库存:永远返回固定金额,不限份数,模拟 Redis 层出 bug / 脚本被绕过。 */
  static class OversellingStock implements ClaimStock {
    @Override
    public void loadIfAbsent(long id, java.util.Collection<Long> u, Map<Long, Long> c) {}

    @Override
    public Outcome tryClaim(long packetId, long userId) {
      return new Outcome(Status.OK, 500);
    }

    @Override
    public void rollback(long packetId, long userId, long amount) {}

    @Override
    public void remove(long packetId) {}
  }

  record Setup(
      InMemoryLedgerPort ledger,
      InMemoryRedPacketRepository repo,
      RedPacketService svc,
      List<Long> ids,
      long fundsBefore) {}

  Setup setup(ClaimStock stock, RedPacketKind kind) {
    InMemoryLedgerPort ledger = new InMemoryLedgerPort();
    InMemoryRedPacketRepository repo = new InMemoryRedPacketRepository();
    RedPacketService svc = new RedPacketService(repo, ledger, stock, new MutableClock());
    ledger.deposit(1, TOTAL * PACKETS);
    List<Long> ids = new ArrayList<>();
    for (int i = 0; i < PACKETS; i++) {
      ids.add(svc.create("k" + i, 1, kind, TOTAL, SHARES, Duration.ofHours(1)).id());
    }
    return new Setup(ledger, repo, svc, ids, ledger.totalFunds());
  }

  /** 每个用户一个任务:按随机顺序抢全部 100 个红包;全部线程用同一个门闩同时起跑。 */
  AtomicInteger stampede(Setup s, int threads) throws Exception {
    ExecutorService pool = Executors.newFixedThreadPool(threads);
    CountDownLatch start = new CountDownLatch(1);
    AtomicInteger success = new AtomicInteger();
    List<Future<?>> fs = new ArrayList<>();
    for (int u = 0; u < USERS; u++) {
      long userId = 1000L + u;
      fs.add(
          pool.submit(
              () -> {
                start.await();
                List<Long> order = new ArrayList<>(s.ids());
                java.util.Collections.shuffle(order);
                for (long id : order) {
                  try {
                    if (s.svc().claim(id, userId).firstTime()) {
                      success.incrementAndGet();
                    }
                  } catch (RedPacketException expected) {
                    // 已领完
                  }
                  // 同一用户立刻重复请求:必须幂等
                  try {
                    assertThat(s.svc().claim(id, userId).firstTime()).isFalse();
                  } catch (RedPacketException expected) {
                    // 没抢到的用户重复请求仍是 EMPTY
                  }
                }
                return null;
              }));
    }
    start.countDown();
    for (Future<?> f : fs) {
      f.get(120, TimeUnit.SECONDS);
    }
    pool.shutdown();
    assertThat(pool.awaitTermination(10, TimeUnit.SECONDS)).isTrue();
    return success;
  }

  void verify(Setup s, AtomicInteger success) {
    Map<Long, Long> perUser = new ConcurrentHashMap<>();
    for (long id : s.ids()) {
      Map<Long, Long> claims = s.repo().claimedAmounts(id);
      // 每个红包恰好发完,不多不少
      assertThat(claims).as("packet %d claimers", id).hasSize(SHARES);
      assertThat(claims.values().stream().mapToLong(Long::longValue).sum())
          .as("packet %d total", id)
          .isEqualTo(TOTAL);
      assertThat(s.repo().find(id).orElseThrow().status()).isEqualTo(RedPacketStatus.FINISHED);
      assertThat(s.repo().find(id).orElseThrow().remainingAmount()).isZero();
      assertThat(s.ledger().escrowBalance(id)).as("escrow %d", id).isZero();
      claims.forEach((u, a) -> perUser.merge(u, a, Long::sum)); // claims 以 userId 为键,天然每人每包 ≤ 1 次
    }
    assertThat(success.get()).isEqualTo(PACKETS * SHARES);
    // 用户账户收到的钱 == 红包记录的领取额(无重复入账)
    long received = 0;
    for (var e : perUser.entrySet()) {
      assertThat(s.ledger().balance(e.getKey())).isEqualTo(e.getValue());
      received += e.getValue();
    }
    assertThat(received).isEqualTo(TOTAL * PACKETS);
    assertThat(s.ledger().balance(1)).isZero();
    // 总额守恒
    assertThat(s.ledger().totalFunds()).isEqualTo(s.fundsBefore());
  }

  @Test
  void thousandUsersRandomPackets() throws Exception {
    Setup s = setup(new InMemoryClaimStock(), RedPacketKind.RANDOM);
    verify(s, stampede(s, 64));
  }

  @Test
  void thousandUsersFixedPackets() throws Exception {
    Setup s = setup(new InMemoryClaimStock(), RedPacketKind.FIXED);
    verify(s, stampede(s, 64));
  }

  /** Redis 层完全失效(无限发放)时,数据库兜底仍保证不超发、不重复。 */
  @Test
  void databaseBacksStopOversellWhenRedisLies() throws Exception {
    Setup s = setup(new OversellingStock(), RedPacketKind.RANDOM);
    verify(s, stampede(s, 64));
  }

  /** 抢红包与过期退回同时发生:无论谁先到,资金总额守恒、中间户清零。 */
  @Test
  void claimRacingWithExpiryKeepsFundsConserved() throws Exception {
    InMemoryLedgerPort ledger = new InMemoryLedgerPort();
    InMemoryRedPacketRepository repo = new InMemoryRedPacketRepository();
    MutableClock clock = new MutableClock();
    RedPacketService svc = new RedPacketService(repo, ledger, new InMemoryClaimStock(), clock);
    ledger.deposit(1, 100_000);
    List<Long> ids = new ArrayList<>();
    for (int i = 0; i < 100; i++) {
      ids.add(svc.create("k" + i, 1, RedPacketKind.RANDOM, 1000, 20, Duration.ofHours(1)).id());
    }
    long before = ledger.totalFunds();
    ExecutorService pool = Executors.newFixedThreadPool(32);
    CountDownLatch start = new CountDownLatch(1);
    List<Future<?>> fs = new ArrayList<>();
    for (int u = 0; u < 200; u++) {
      long userId = 500L + u;
      fs.add(
          pool.submit(
              () -> {
                start.await();
                for (long id : ids) {
                  try {
                    svc.claim(id, userId);
                  } catch (RedPacketException ignored) {
                    // 过期或领完
                  }
                }
                return null;
              }));
    }
    fs.add(
        pool.submit(
            () -> {
              start.await();
              clock.advance(Duration.ofHours(2));
              for (long id : ids) {
                svc.expire(id);
              }
              return null;
            }));
    start.countDown();
    for (Future<?> f : fs) {
      f.get(120, TimeUnit.SECONDS);
    }
    pool.shutdown();
    for (long id : ids) {
      svc.expire(id); // 收尾再扫一遍,幂等
      assertThat(ledger.escrowBalance(id)).isZero();
      var st = repo.find(id).orElseThrow().status();
      assertThat(st).isIn(RedPacketStatus.FINISHED, RedPacketStatus.EXPIRED);
    }
    assertThat(ledger.totalFunds()).isEqualTo(before);
  }
}
