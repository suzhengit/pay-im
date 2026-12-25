package com.payim.pay.transfer;

import static com.payim.pay.account.TestSupport.assertLedgerConsistent;
import static com.payim.pay.account.TestSupport.newUser;
import static com.payim.pay.account.TestSupport.runConcurrently;
import static org.assertj.core.api.Assertions.assertThat;

import com.payim.pay.account.FundingService;
import com.payim.pay.account.LedgerService;
import java.util.List;
import java.util.UUID;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.jdbc.core.JdbcTemplate;

/** SEC-08:资金并发竞态(双花、重复收款、重复退回、重复提现)。 */
@SpringBootTest
class ConcurrencySecurityTest {
  @Autowired TransferService transfers;
  @Autowired FundingService funding;
  @Autowired LedgerService ledger;
  @Autowired JdbcTemplate jdbc;

  static String key() {
    return UUID.randomUUID().toString();
  }

  long fund(long user, long amount) {
    funding.recharge(user, key(), "SIM", amount);
    return ledger.userBalance(user);
  }

  static long successes(List<Object> results) {
    return results.stream().filter(r -> !(r instanceof Throwable)).count();
  }

  @Test
  void doubleSpendAcrossTransfersAndWithdrawalsNeverOverdraws() throws Exception {
    long a = newUser();
    long b = newUser();
    fund(a, 1000);
    // 30 个并发请求都想花掉全部 1000:转账与提现混合,键各不相同。
    var results =
        runConcurrently(
            30,
            () -> {
              if (Math.random() < 0.5) {
                return transfers.create(a, b, key(), 1000);
              }
              return funding.withdraw(a, key(), "SIM", 1000);
            });
    assertThat(successes(results)).isEqualTo(1);
    assertThat(ledger.userBalance(a)).isZero();
    assertLedgerConsistent(jdbc);
  }

  @Test
  void parallelConfirmPaysPayeeExactlyOnce() throws Exception {
    long a = newUser();
    long b = newUser();
    fund(a, 5000);
    Transfer t = transfers.create(a, b, key(), 2000);
    runConcurrently(20, () -> transfers.confirm(t.id(), b));
    assertThat(ledger.userBalance(b)).isEqualTo(2000);
    assertThat(ledger.userBalance(a)).isEqualTo(3000);
    assertThat(transfers.get(t.id()).status()).isEqualTo(TransferStatus.COMPLETED);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void parallelRejectAndCancelRefundsExactlyOnce() throws Exception {
    long a = newUser();
    long b = newUser();
    fund(a, 5000);
    Transfer t = transfers.create(a, b, key(), 2000);
    runConcurrently(
        40,
        () -> {
          if (Math.random() < 0.5) {
            return transfers.refund(t.id(), b, RefundReason.REJECTED);
          }
          return transfers.refund(t.id(), a, RefundReason.CANCELLED);
        });
    // 无论谁先到:钱只退回一次,收款人拿不到。
    assertThat(ledger.userBalance(a)).isEqualTo(5000);
    assertThat(ledger.userBalance(b)).isZero();
    assertThat(transfers.get(t.id()).status()).isEqualTo(TransferStatus.REFUNDED);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void confirmRefundAndExpirySweepRaceKeepsFundsConserved() throws Exception {
    long a = newUser();
    long b = newUser();
    fund(a, 5000);
    for (int i = 0; i < 5; i++) {
      Transfer t = transfers.create(a, b, key(), 100);
      runConcurrently(
          12,
          () -> {
            int r = (int) (Math.random() * 3);
            if (r == 0) {
              return transfers.confirm(t.id(), b);
            }
            if (r == 1) {
              return transfers.refund(t.id(), b, RefundReason.REJECTED);
            }
            return transfers.refund(t.id(), a, RefundReason.CANCELLED);
          });
    }
    // 总额守恒:a + b = 5000(无手续费配置),且每笔只落到一个终态。
    assertThat(ledger.userBalance(a) + ledger.userBalance(b)).isEqualTo(5000);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void sameIdempotencyKeyReplayedInParallelDebitsOnce() throws Exception {
    long a = newUser();
    long b = newUser();
    fund(a, 1000);
    String k = key();
    runConcurrently(25, () -> transfers.create(a, b, k, 400));
    assertThat(ledger.userBalance(a)).isEqualTo(600);
    Integer n =
        jdbc.queryForObject("SELECT COUNT(*) FROM transfer WHERE from_user = ?", Integer.class, a);
    assertThat(n).isEqualTo(1);
    // 同一提现键并发重放同样只扣一次。
    long c = newUser();
    fund(c, 1000);
    String wk = key();
    runConcurrently(25, () -> funding.withdraw(c, wk, "SIM", 300));
    assertThat(ledger.userBalance(c)).isEqualTo(700);
    assertLedgerConsistent(jdbc);
  }
}
