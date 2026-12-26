package com.payim.pay.account;

import static org.assertj.core.api.Assertions.assertThat;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.Callable;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;
import org.springframework.jdbc.core.JdbcTemplate;

/** 测试公共工具:唯一用户 id、并发执行器、全库账本不变式检查。 */
public final class TestSupport {
  private static final AtomicLong USER_SEQ = new AtomicLong(1_000_000);

  private TestSupport() {}

  public static long newUser() {
    return USER_SEQ.incrementAndGet();
  }

  /** 绕过 PostgreSQL 触发器直接改库(篡改数据以验证对账能发现)。H2 没有这些触发器,直接执行。 触发器本身就是防线:不关掉的话篡改会被数据库拒绝。 */
  public static void tamper(JdbcTemplate jdbc, String sql, Object... args) {
    boolean pg = isPostgres(jdbc);
    String[] tables = {"journal", "journal_entry", "red_packet"};
    if (pg) {
      for (String t : tables) {
        jdbc.execute("ALTER TABLE " + t + " DISABLE TRIGGER USER");
      }
    }
    try {
      jdbc.update(sql, args);
    } finally {
      if (pg) {
        for (String t : tables) {
          jdbc.execute("ALTER TABLE " + t + " ENABLE TRIGGER USER");
        }
      }
    }
  }

  public static boolean isPostgres(JdbcTemplate jdbc) {
    return Boolean.TRUE.equals(
        jdbc.execute(
            (java.sql.Connection c) ->
                c.getMetaData().getDatabaseProductName().toLowerCase().contains("postgres")));
  }

  /** 全部任务同时起跑,返回各自结果(异常以 Throwable 形式返回)。 */
  public static List<Object> runConcurrently(int n, Callable<?> task) throws Exception {
    ExecutorService pool = Executors.newFixedThreadPool(n);
    CountDownLatch ready = new CountDownLatch(n);
    CountDownLatch go = new CountDownLatch(1);
    List<Future<Object>> fs = new ArrayList<>();
    for (int i = 0; i < n; i++) {
      fs.add(
          pool.submit(
              () -> {
                ready.countDown();
                go.await();
                try {
                  return task.call();
                } catch (Throwable t) {
                  return t;
                }
              }));
    }
    ready.await();
    go.countDown();
    List<Object> out = new ArrayList<>();
    for (Future<Object> f : fs) {
      out.add(f.get(60, TimeUnit.SECONDS));
    }
    pool.shutdown();
    return out;
  }

  /** 复式不变式:每张凭证借贷平衡;账户余额 = 分录累计;D 类账户余额合计 = C 类账户余额合计。 */
  public static void assertLedgerConsistent(JdbcTemplate jdbc) {
    Integer unbalanced =
        jdbc.queryForObject(
            "SELECT COUNT(*) FROM (SELECT journal_id FROM journal_entry GROUP BY journal_id "
                + "HAVING SUM(CASE WHEN direction='D' THEN amount ELSE 0 END) "
                + "<> SUM(CASE WHEN direction='C' THEN amount ELSE 0 END)) x",
            Integer.class);
    assertThat(unbalanced).as("unbalanced journals").isZero();

    Integer mismatch =
        jdbc.queryForObject(
            "SELECT COUNT(*) FROM (SELECT a.id FROM account a LEFT JOIN journal_entry e "
                + "ON e.account_id = a.id GROUP BY a.id, a.balance, a.normal_side "
                + "HAVING a.balance <> COALESCE(SUM(CASE WHEN e.direction = a.normal_side "
                + "THEN e.amount ELSE -e.amount END), 0)) x",
            Integer.class);
    assertThat(mismatch).as("balance vs entries mismatch").isZero();

    Long d =
        jdbc.queryForObject(
            "SELECT COALESCE(SUM(balance),0) FROM account WHERE normal_side='D'", Long.class);
    Long c =
        jdbc.queryForObject(
            "SELECT COALESCE(SUM(balance),0) FROM account WHERE normal_side='C'", Long.class);
    assertThat(d).as("D side total == C side total").isEqualTo(c);
  }
}
