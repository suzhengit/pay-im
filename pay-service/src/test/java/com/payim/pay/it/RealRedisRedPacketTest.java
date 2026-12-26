package com.payim.pay.it;

import static com.payim.pay.account.TestSupport.assertLedgerConsistent;
import static com.payim.pay.account.TestSupport.newUser;
import static org.assertj.core.api.Assertions.assertThat;

import com.payim.pay.account.FundingService;
import com.payim.pay.account.LedgerService;
import com.payim.pay.redpacket.ClaimStock;
import com.payim.pay.redpacket.FakeMembershipSource;
import com.payim.pay.redpacket.RedPacketException;
import com.payim.pay.redpacket.RedPacketKind;
import com.payim.pay.redpacket.RedPacketService;
import com.payim.pay.redpacket.RedPacketStatus;
import com.payim.pay.redpacket.RedisClaimStock;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.condition.EnabledIfSystemProperty;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.data.redis.core.StringRedisTemplate;
import org.springframework.jdbc.core.JdbcTemplate;

/**
 * 真实 Redis 上的红包库存(Lua 脚本)与整条领取链路。{@code -Dpayim.it.redis=true} 开启;地址 {@code
 * -Dpayim.it.redis-host/-port}(默认 localhost:16379)。StringRedisTemplate 由 Spring Boot 的 Lettuce
 * 自动装配提供。
 */
@SpringBootTest(
    properties = {
      "payim.redpacket.stock=redis",
      "spring.data.redis.host=${payim.it.redis-host:localhost}",
      "spring.data.redis.port=${payim.it.redis-port:16379}",
      "spring.data.redis.timeout=5s"
    })
@EnabledIfSystemProperty(named = "payim.it.redis", matches = "true")
class RealRedisRedPacketTest {
  @Autowired StringRedisTemplate redis;
  @Autowired RedPacketService svc;
  @Autowired ClaimStock stock;
  @Autowired FakeMembershipSource membership;
  @Autowired FundingService funding;
  @Autowired LedgerService ledger;
  @Autowired JdbcTemplate jdbc;

  static final int USERS = 1000;
  static final int PACKETS = 100;
  static final int SHARES = 10;
  static final long TOTAL = 5000;

  static long packetSeq = 900_000_000L + (System.nanoTime() % 1_000_000);

  @Test
  void stockBeanIsRedisBackedByLettuce() {
    assertThat(stock).isInstanceOf(RedisClaimStock.class);
    assertThat(redis.getConnectionFactory().getClass().getName()).contains("Lettuce");
    assertThat(redis.getConnectionFactory().getConnection().ping()).isEqualToIgnoringCase("PONG");
  }

  /** 直接测三个 Lua 脚本:1000 人抢 100 份,恰好 100 人成功;金额之和不变。 */
  @Test
  void luaClaimIsAtomicUnderThousandThreads() throws Exception {
    long id = packetSeq++;
    List<Long> amounts = new ArrayList<>();
    for (int i = 0; i < 100; i++) {
      amounts.add(10L + i);
    }
    long sum = amounts.stream().mapToLong(Long::longValue).sum();
    stock.loadIfAbsent(id, amounts, Map.of());
    // 已存在时再次加载不覆盖(SETNX 语义)
    stock.loadIfAbsent(id, List.of(999_999L), Map.of());
    assertThat(redis.opsForList().size("rp:{" + id + "}:q")).isEqualTo(100);
    assertThat(redis.getExpire("rp:{" + id + "}:q")).isBetween(1L, 172_800L);

    ExecutorService pool = Executors.newFixedThreadPool(100);
    CountDownLatch go = new CountDownLatch(1);
    List<Future<ClaimStock.Outcome>> fs = new ArrayList<>();
    for (int u = 0; u < USERS; u++) {
      long user = 1 + u;
      fs.add(
          pool.submit(
              () -> {
                go.await();
                return stock.tryClaim(id, user);
              }));
    }
    go.countDown();
    long ok = 0;
    long empty = 0;
    long got = 0;
    for (Future<ClaimStock.Outcome> f : fs) {
      ClaimStock.Outcome o = f.get(60, TimeUnit.SECONDS);
      if (o.status() == ClaimStock.Status.OK) {
        ok++;
        got += o.amount();
      } else if (o.status() == ClaimStock.Status.EMPTY) {
        empty++;
      }
    }
    pool.shutdown();
    assertThat(ok).isEqualTo(100);
    assertThat(empty).isEqualTo(900);
    assertThat(got).isEqualTo(sum);
    // 重复领取返回首次金额
    Long winner =
        redis.<String, String>opsForHash().keys("rp:{" + id + "}:c").stream()
            .map(Long::valueOf)
            .findFirst()
            .orElseThrow();
    ClaimStock.Outcome again = stock.tryClaim(id, winner);
    assertThat(again.status()).isEqualTo(ClaimStock.Status.ALREADY);
    assertThat(again.amount())
        .isEqualTo(
            Long.valueOf(
                redis
                    .<String, String>opsForHash()
                    .get("rp:{" + id + "}:c", String.valueOf(winner))));
    // 回滚:份额放回队列,领取记录删除;金额不一致的回滚无效
    stock.rollback(id, winner, again.amount() + 1);
    assertThat(redis.opsForList().size("rp:{" + id + "}:q")).isZero();
    stock.rollback(id, winner, again.amount());
    assertThat(redis.opsForList().size("rp:{" + id + "}:q")).isEqualTo(1);
    assertThat(stock.tryClaim(id, 424242).status()).isEqualTo(ClaimStock.Status.OK);
    // 删除后 MISSING
    stock.remove(id);
    assertThat(stock.tryClaim(id, 1).status()).isEqualTo(ClaimStock.Status.MISSING);
  }

  @Test
  void luaLoadWithClaimedMapRestoresState() {
    long id = packetSeq++;
    stock.loadIfAbsent(id, List.of(30L, 40L), Map.of(7L, 20L, 8L, 10L));
    assertThat(stock.tryClaim(id, 7).status()).isEqualTo(ClaimStock.Status.ALREADY);
    assertThat(stock.tryClaim(id, 7).amount()).isEqualTo(20);
    assertThat(stock.tryClaim(id, 9).status()).isEqualTo(ClaimStock.Status.OK);
    assertThat(stock.tryClaim(id, 10).status()).isEqualTo(ClaimStock.Status.OK);
    assertThat(stock.tryClaim(id, 11).status()).isEqualTo(ClaimStock.Status.EMPTY);
    // 份额全部领完、队列键消失后,已领取 hash 仍在,不被误判为 MISSING
    assertThat(stock.tryClaim(id, 7).status()).isEqualTo(ClaimStock.Status.ALREADY);
    stock.remove(id);
  }

  record Fixture(long sender, String conv, List<Long> users) {}

  /**
   * 每个测试用新 schema,红包 id 从 1 重新开始,会与上一次运行遗留在 Redis 里的 rp:{id}:* 撞键(库存 TTL 两天)。 测试用的 Redis
   * 是专用的,开始前清掉。(生产里重置数据库而不清 Redis 同样会撞键,见文档。)
   */
  @org.junit.jupiter.api.BeforeEach
  void cleanRedisKeys() {
    var keys = redis.keys("rp:*");
    if (keys != null && !keys.isEmpty()) {
      redis.delete(keys);
    }
  }

  Fixture fixture(long senderFunds) {
    long sender = newUser();
    funding.recharge(sender, UUID.randomUUID().toString(), "SIM", senderFunds);
    List<Long> users = new ArrayList<>();
    for (int i = 0; i < USERS; i++) {
      users.add(newUser());
    }
    List<Long> members = new ArrayList<>(users);
    members.add(sender);
    return new Fixture(sender, membership.group(members.toArray(new Long[0])), users);
  }

  /** 1000 人抢 100 个红包:Redis 预扣 + 数据库占槽 + 账本;总额守恒、无超发、每人每包至多一次。 */
  @Test
  void thousandUsersGrabHundredPacketsEndToEnd() throws Exception {
    Fixture f = fixture(TOTAL * PACKETS);
    List<Long> ids = new ArrayList<>();
    for (int i = 0; i < PACKETS; i++) {
      ids.add(
          svc.create(
                  "it-" + UUID.randomUUID(),
                  f.sender(),
                  f.conv(),
                  i % 2 == 0 ? RedPacketKind.RANDOM : RedPacketKind.FIXED,
                  TOTAL,
                  SHARES,
                  Duration.ofHours(1))
              .id());
    }
    stampede(f, ids);
    verify(f, ids, 0);
  }

  /** 抢的过程中 Redis 库存被清空(模拟 Redis 重启丢数据):从数据库重建后继续,仍然守恒、无重复。 */
  @Test
  void redisDataLossMidwayRebuildsFromDatabase() throws Exception {
    Fixture f = fixture(TOTAL * 20);
    List<Long> ids = new ArrayList<>();
    for (int i = 0; i < 20; i++) {
      ids.add(
          svc.create(
                  "it-" + UUID.randomUUID(),
                  f.sender(),
                  f.conv(),
                  RedPacketKind.RANDOM,
                  TOTAL,
                  SHARES,
                  Duration.ofHours(1))
              .id());
    }
    // 先让前 300 个用户抢一轮,再丢掉全部库存键,然后所有用户一起抢
    List<Long> first = f.users().subList(0, 300);
    runUsers(first, ids, 32);
    for (long id : ids) {
      redis.delete(List.of("rp:{" + id + "}:q", "rp:{" + id + "}:c"));
    }
    for (long id : ids) {
      assertThat(redis.hasKey("rp:{" + id + "}:q")).isFalse();
      assertThat(redis.hasKey("rp:{" + id + "}:c")).isFalse();
    }
    // 数据库里已有领取记录:重建必须把已领取者一并恢复,否则这些人会再领一次
    assertThat(
            jdbc.queryForObject(
                "SELECT COUNT(*) FROM red_packet_slot WHERE claimer_id IS NOT NULL", Integer.class))
        .isPositive();
    // 丢数据线程:抢的过程中再删一次
    ExecutorService killer = Executors.newSingleThreadExecutor();
    Future<?> k =
        killer.submit(
            () -> {
              for (int i = 0; i < 20; i++) {
                for (long id : ids) {
                  redis.delete(List.of("rp:{" + id + "}:q", "rp:{" + id + "}:c"));
                }
                try {
                  Thread.sleep(20);
                } catch (InterruptedException e) {
                  return;
                }
              }
            });
    runUsers(f.users(), ids, 32);
    k.get(30, TimeUnit.SECONDS);
    killer.shutdown();
    verify(f, ids, 0);
  }

  private void stampede(Fixture f, List<Long> ids) throws Exception {
    runUsers(f.users(), ids, 64);
  }

  private final AtomicInteger firstTimeCount = new AtomicInteger();

  private void runUsers(List<Long> users, List<Long> ids, int threads) throws Exception {
    ExecutorService pool = Executors.newFixedThreadPool(threads);
    CountDownLatch start = new CountDownLatch(1);
    List<Future<?>> fs = new ArrayList<>();
    for (long user : users) {
      fs.add(
          pool.submit(
              () -> {
                start.await();
                List<Long> order = new ArrayList<>(ids);
                Collections.shuffle(order);
                for (long id : order) {
                  try {
                    if (svc.claim(id, user).firstTime()) {
                      firstTimeCount.incrementAndGet();
                    }
                    assertThat(svc.claim(id, user).firstTime()).isFalse();
                  } catch (RedPacketException expected) {
                    // 已领完 / 重建期间库存暂不可用
                  }
                }
                return null;
              }));
    }
    start.countDown();
    for (Future<?> fu : fs) {
      fu.get(300, TimeUnit.SECONDS);
    }
    pool.shutdown();
  }

  /** 收尾:对每个红包补抢到领完(重建期间可能有人遇到 stock unavailable),再核对库与账。 */
  private void verify(Fixture f, List<Long> ids, long ignored) {
    for (long id : ids) {
      for (long u : f.users()) {
        if (svc.find(id).orElseThrow().remainingCount() == 0) {
          break;
        }
        try {
          svc.claim(id, u);
        } catch (RedPacketException e) {
          // 已领完或已领过
        }
      }
    }
    Map<Long, Long> perUser = new HashMap<>();
    long total = 0;
    for (long id : ids) {
      var claims = svc.claims(id);
      assertThat(claims).as("packet %d", id).hasSize(SHARES);
      assertThat(claims.stream().map(c -> c.userId()).distinct().count()).isEqualTo(SHARES);
      long sum = claims.stream().mapToLong(c -> c.amount()).sum();
      assertThat(sum).as("packet %d sum", id).isEqualTo(TOTAL);
      var p = svc.find(id).orElseThrow();
      assertThat(p.status()).isEqualTo(RedPacketStatus.FINISHED);
      assertThat(p.remainingAmount()).isZero();
      assertThat(
              ledger
                  .balanceOf(ledger.ensureAccount(com.payim.pay.account.AccountType.RP_ESCROW, id))
                  .orElseThrow())
          .isZero();
      claims.forEach(c -> perUser.merge(c.userId(), c.amount(), Long::sum));
      total += sum;
    }
    assertThat(total).isEqualTo(TOTAL * ids.size());
    perUser.forEach((u, a) -> assertThat(ledger.userBalance(u)).isEqualTo(a));
    assertThat(ledger.userBalance(f.sender())).isZero();
    assertLedgerConsistent(jdbc);
  }
}
