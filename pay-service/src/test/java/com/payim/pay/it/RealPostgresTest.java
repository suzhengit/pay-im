package com.payim.pay.it;

import static com.payim.pay.account.TestSupport.assertLedgerConsistent;
import static com.payim.pay.account.TestSupport.newUser;
import static com.payim.pay.account.TestSupport.runConcurrently;
import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import com.payim.pay.account.AccountType;
import com.payim.pay.account.FundingService;
import com.payim.pay.account.LedgerEntry;
import com.payim.pay.account.LedgerService;
import com.payim.pay.account.PostingRequest;
import com.payim.pay.account.TestSupport;
import java.util.List;
import java.util.UUID;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.condition.EnabledIfSystemProperty;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.dao.DataAccessException;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.transaction.PlatformTransactionManager;
import org.springframework.transaction.support.TransactionTemplate;

/**
 * 只在 {@code -Dspring.profiles.active=it-pg}(真实 PostgreSQL)下运行:H2 没有的触发器、READ COMMITTED 下的乐观锁、ON
 * CONFLICT 分支。默认 {@code mvn test} 跳过。
 */
@SpringBootTest
@EnabledIfSystemProperty(named = "spring.profiles.active", matches = ".*it-pg.*")
class RealPostgresTest {
  @Autowired JdbcTemplate jdbc;
  @Autowired LedgerService ledger;
  @Autowired FundingService funding;
  @Autowired PlatformTransactionManager tm;

  static String key() {
    return UUID.randomUUID().toString();
  }

  long funded(long amount) {
    long u = newUser();
    funding.recharge(u, key(), "SIM", amount);
    return u;
  }

  @Test
  void runsOnRealPostgres16() {
    String v = jdbc.queryForObject("SELECT version()", String.class);
    assertThat(v).startsWith("PostgreSQL 16");
    assertThat(jdbc.queryForObject("SELECT current_setting('transaction_isolation')", String.class))
        .isEqualTo("read committed");
    Integer triggers =
        jdbc.queryForObject(
            "SELECT COUNT(*) FROM pg_trigger WHERE NOT tgisinternal AND tgname IN "
                + "('journal_immutable','entry_immutable','entry_balanced','rp_transition','trf_transition') "
                + "AND tgrelid IN (SELECT oid FROM pg_class WHERE relnamespace = current_schema()::regnamespace)",
            Integer.class);
    assertThat(triggers).isEqualTo(5);
  }

  /**
   * 回归:freezeToEscrow/releaseFromEscrow 是接口默认方法,过去没有事务,经代理调用时每条分录单独提交,借贷平衡的 DEFERRED
   * 约束触发器在第一条分录就报"unbalanced"。
   */
  @Test
  void escrowDefaultMethodsRunInsideTransactionWithRealTriggers() {
    long u = funded(1000);
    long uAcc = ledger.ensureUserAccount(u);
    long escrow = ledger.ensureAccount(AccountType.RP_ESCROW, 7_700_000L + u);
    ledger.freezeToEscrow("t:" + key(), "RP_CREATE", u, uAcc, escrow, 400);
    ledger.releaseFromEscrow("t:" + key(), "RP_REFUND", u, escrow, uAcc, 400);
    assertThat(ledger.userBalance(u)).isEqualTo(1000);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void triggersMakeJournalAndEntriesAppendOnly() {
    long u = funded(500);
    assertThatThrownBy(() -> jdbc.update("UPDATE journal SET memo = 'x'"))
        .isInstanceOf(DataAccessException.class)
        .hasMessageContaining("append-only");
    assertThatThrownBy(() -> jdbc.update("DELETE FROM journal_entry"))
        .isInstanceOf(DataAccessException.class)
        .hasMessageContaining("append-only");
    assertThat(ledger.userBalance(u)).isEqualTo(500);
  }

  @Test
  void deferredTriggerRejectsUnbalancedJournalAtCommitButNotMidTransaction() {
    long u = funded(500);
    long acc = ledger.ensureUserAccount(u);
    // 绕过 LedgerService 直接写一张只有一条分录的凭证:提交时被拒,整个事务回滚
    TransactionTemplate tt = new TransactionTemplate(tm);
    assertThatThrownBy(
            () ->
                tt.executeWithoutResult(
                    st -> {
                      jdbc.update(
                          "INSERT INTO journal (idem_key, payload_hash, biz_type, biz_id) "
                              + "VALUES (?, 'h', 'ADJUST', 1)",
                          "bad:" + key());
                      Long jid = jdbc.queryForObject("SELECT MAX(id) FROM journal", Long.class);
                      jdbc.update(
                          "INSERT INTO journal_entry (journal_id, account_id, direction, amount, balance_after)"
                              + " VALUES (?, ?, 'C', 1, 1)",
                          jid,
                          acc);
                    }))
        .isInstanceOf(Exception.class)
        .hasStackTraceContaining("unbalanced");
  }

  @Test
  void illegalStateTransitionsAreRejectedByTriggers() {
    long a = funded(1000);
    long b = newUser();
    // 转账:PENDING_CONFIRM -> COMPLETED 合法,COMPLETED -> INIT 非法
    jdbc.update(
        "INSERT INTO transfer (idem_key, from_user, to_user, amount, status, expire_at) "
            + "VALUES (?, ?, ?, 10, 'PENDING_CONFIRM', now() + interval '1 day')",
        "trf:" + key(),
        a,
        b);
    Long id = jdbc.queryForObject("SELECT MAX(id) FROM transfer", Long.class);
    jdbc.update("UPDATE transfer SET status = 'COMPLETED' WHERE id = ?", id);
    assertThatThrownBy(() -> jdbc.update("UPDATE transfer SET status = 'INIT' WHERE id = ?", id))
        .hasMessageContaining("illegal transfer transition");
    assertThatThrownBy(
            () -> jdbc.update("UPDATE transfer SET status = 'REFUNDED' WHERE id = ?", id))
        .hasMessageContaining("illegal transfer transition");
  }

  /** 同一幂等键 64 个并发请求:ON CONFLICT DO NOTHING 之后只有一张凭证,金额只动一次。 */
  @Test
  void concurrentSameIdempotencyKeyPostsOnce() throws Exception {
    long a = funded(1000);
    long b = newUser();
    long aAcc = ledger.ensureUserAccount(a);
    long bAcc = ledger.ensureUserAccount(b);
    String k = "same:" + key();
    var results = runConcurrently(64, () -> ledger.transfer(k, "ADJUST", 1, aAcc, bAcc, 300));
    assertThat(results).noneMatch(r -> r instanceof Throwable);
    assertThat(results.stream().distinct().count()).isEqualTo(1);
    assertThat(ledger.userBalance(a)).isEqualTo(700);
    assertThat(ledger.userBalance(b)).isEqualTo(300);
    assertThat(
            jdbc.queryForObject(
                "SELECT COUNT(*) FROM journal WHERE idem_key = ?", Integer.class, k))
        .isEqualTo(1);
    assertLedgerConsistent(jdbc);
  }

  /** 并发创建同一用户账户:ON CONFLICT 分支,只有一个账户。 */
  @Test
  void concurrentEnsureAccountCreatesOne() throws Exception {
    long u = newUser();
    var results = runConcurrently(32, () -> ledger.ensureUserAccount(u));
    assertThat(results).noneMatch(r -> r instanceof Throwable);
    assertThat(results.stream().distinct().count()).isEqualTo(1);
    assertThat(
            jdbc.queryForObject(
                "SELECT COUNT(*) FROM account WHERE owner_type='USER' AND owner_id = ?",
                Integer.class,
                u))
        .isEqualTo(1);
  }

  /** 100 个并发各转 100:READ COMMITTED + 乐观锁重试,恰好 10 个成功,余额不为负。 */
  @Test
  void concurrentOverdrawExactlyTenSucceed() throws Exception {
    long a = funded(1000);
    long b = newUser();
    long aAcc = ledger.ensureUserAccount(a);
    long bAcc = ledger.ensureUserAccount(b);
    var results = runConcurrently(100, () -> ledger.transfer(key(), "ADJUST", 1, aAcc, bAcc, 100));
    long ok = results.stream().filter(r -> !(r instanceof Throwable)).count();
    assertThat(ok).isEqualTo(10);
    assertThat(ledger.userBalance(a)).isZero();
    assertThat(ledger.userBalance(b)).isEqualTo(1000);
    assertLedgerConsistent(jdbc);
  }

  /** 热点账户:200 个并发各入账 1 分,乐观锁冲突重试后全部成功,余额与分录累计一致。 */
  @Test
  void hotAccountOptimisticLockRetriesLoseNoUpdate() throws Exception {
    long hot = newUser();
    long hotAcc = ledger.ensureUserAccount(hot);
    long src = funded(1_000);
    long srcAcc = ledger.ensureUserAccount(src);
    var results =
        runConcurrently(200, () -> ledger.transfer(key(), "ADJUST", 1, srcAcc, hotAcc, 1));
    long ok = results.stream().filter(r -> !(r instanceof Throwable)).count();
    assertThat(ok)
        .as("failures: %s", results.stream().filter(r -> r instanceof Throwable).findFirst())
        .isEqualTo(200);
    assertThat(ledger.userBalance(hot)).isEqualTo(200);
    assertThat(ledger.userBalance(src)).isEqualTo(800);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void checkConstraintsRejectNegativeBalanceAndBadEntries() {
    long u = funded(100);
    long acc = ledger.ensureUserAccount(u);
    assertThatThrownBy(() -> jdbc.update("UPDATE account SET balance = -1 WHERE id = ?", acc))
        .isInstanceOf(DataAccessException.class);
    assertThatThrownBy(
            () ->
                ledger.post(
                    new PostingRequest(
                        key(),
                        "ADJUST",
                        1,
                        List.of(LedgerEntry.debit(acc, 500), LedgerEntry.credit(1, 500)))))
        .isInstanceOf(RuntimeException.class);
    assertThat(TestSupport.isPostgres(jdbc)).isTrue();
    assertLedgerConsistent(jdbc);
  }
}
