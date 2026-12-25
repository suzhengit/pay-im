package com.payim.pay.account;

import static com.payim.pay.account.TestSupport.assertLedgerConsistent;
import static com.payim.pay.account.TestSupport.newUser;
import static com.payim.pay.account.TestSupport.runConcurrently;
import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import java.util.List;
import java.util.UUID;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.jdbc.core.JdbcTemplate;

@SpringBootTest
class LedgerServiceTest {

  @Autowired LedgerService ledger;
  @Autowired FundingService funding;
  @Autowired JdbcTemplate jdbc;

  private long fundedUser(long amount) {
    long u = newUser();
    funding.recharge(u, UUID.randomUUID().toString(), "SIM", amount);
    return u;
  }

  private String key() {
    return "t:" + UUID.randomUUID();
  }

  @Test
  void postRequiresBalancedEntries() {
    long a = ledger.ensureUserAccount(newUser());
    long b = ledger.ensureUserAccount(newUser());
    assertThatThrownBy(
            () ->
                ledger.post(
                    new PostingRequest(
                        key(),
                        "T",
                        1,
                        List.of(LedgerEntry.debit(a, 10), LedgerEntry.credit(b, 9)))))
        .isInstanceOf(UnbalancedPostingException.class);
    assertThatThrownBy(
            () -> ledger.post(new PostingRequest(key(), "T", 1, List.of(LedgerEntry.debit(a, 10)))))
        .isInstanceOf(UnbalancedPostingException.class);
  }

  @Test
  void amountBoundaries() {
    long u = fundedUser(1000);
    long a = ledger.ensureUserAccount(u);
    long b = ledger.ensureUserAccount(newUser());
    for (long bad : new long[] {0, -1, Long.MIN_VALUE}) {
      assertThatThrownBy(() -> ledger.transfer(key(), "T", 1, a, b, bad))
          .as("amount %d", bad)
          .isInstanceOf(InvalidAmountException.class);
    }
    // Long.MAX_VALUE 超过余额
    assertThatThrownBy(() -> ledger.transfer(key(), "T", 1, a, b, Long.MAX_VALUE))
        .isInstanceOf(InsufficientBalanceException.class);
    // 借贷合计溢出
    assertThatThrownBy(
            () ->
                ledger.post(
                    new PostingRequest(
                        key(),
                        "T",
                        1,
                        List.of(
                            LedgerEntry.debit(a, Long.MAX_VALUE),
                            LedgerEntry.debit(a, 1),
                            LedgerEntry.credit(b, Long.MAX_VALUE)))))
        .isInstanceOf(InvalidAmountException.class);
    assertThat(ledger.userBalance(u)).isEqualTo(1000);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void creditOverflowIsRejected() {
    // 清算户为 D 类,充值借记会增加余额;把清算户余额顶到接近 Long.MAX 再加 1 必须报错而不是回绕
    long u = newUser();
    long userAcc = ledger.ensureUserAccount(u);
    long escrow = ledger.ensureAccount(AccountType.TRF_ESCROW, newUser());
    long clearing = ledger.clearingAccountId();
    long before = ledger.balanceOf(clearing).orElseThrow();
    long room = Long.MAX_VALUE - before;
    ledger.post(
        new PostingRequest(
            key(),
            "T",
            1,
            List.of(LedgerEntry.debit(clearing, room), LedgerEntry.credit(userAcc, room))));
    assertThatThrownBy(
            () ->
                ledger.post(
                    new PostingRequest(
                        key(),
                        "T",
                        1,
                        List.of(LedgerEntry.debit(clearing, 1), LedgerEntry.credit(escrow, 1)))))
        .isInstanceOf(InvalidAmountException.class);
    // 还原:冲回,保持后续测试不受影响
    ledger.post(
        new PostingRequest(
            key(),
            "T",
            1,
            List.of(LedgerEntry.credit(clearing, room), LedgerEntry.debit(userAcc, room))));
    assertLedgerConsistent(jdbc);
  }

  @Test
  void replayWithSameKeyDoesNotPostTwice() {
    long u = fundedUser(500);
    long a = ledger.ensureUserAccount(u);
    long b = ledger.ensureUserAccount(newUser());
    String k = key();
    long j1 = ledger.transfer(k, "T", 1, a, b, 100);
    long j2 = ledger.transfer(k, "T", 1, a, b, 100);
    assertThat(j2).isEqualTo(j1);
    assertThat(ledger.userBalance(u)).isEqualTo(400);
    assertThatThrownBy(() -> ledger.transfer(k, "T", 1, a, b, 101))
        .isInstanceOf(IdempotencyConflictException.class);
    assertThat(ledger.userBalance(u)).isEqualTo(400);
  }

  @Test
  void failedPostingRollsBackAndDoesNotBurnKey() {
    long u = fundedUser(50);
    long a = ledger.ensureUserAccount(u);
    long b = ledger.ensureUserAccount(newUser());
    String k = key();
    assertThatThrownBy(() -> ledger.transfer(k, "T", 1, a, b, 80))
        .isInstanceOf(InsufficientBalanceException.class);
    Integer n =
        jdbc.queryForObject("SELECT COUNT(*) FROM journal WHERE idem_key = ?", Integer.class, k);
    assertThat(n).isZero();
    ledger.transfer(k, "T", 1, a, b, 50);
    assertThat(ledger.userBalance(u)).isZero();
  }

  @Test
  void concurrentOverdraftNeverGoesNegative() throws Exception {
    long u = fundedUser(100);
    long a = ledger.ensureUserAccount(u);
    long target = ledger.ensureUserAccount(newUser());
    List<Object> res = runConcurrently(40, () -> ledger.transfer(key(), "T", 1, a, target, 10));
    long ok = res.stream().filter(r -> r instanceof Long).count();
    long insufficient = res.stream().filter(r -> r instanceof InsufficientBalanceException).count();
    assertThat(ok).isEqualTo(10);
    assertThat(insufficient).isEqualTo(30);
    assertThat(ledger.userBalance(u)).isZero();
    assertThat(ledger.balanceOf(target)).contains(100L);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void concurrentSameKeyPostsOnce() throws Exception {
    long u = fundedUser(1000);
    long a = ledger.ensureUserAccount(u);
    long b = ledger.ensureUserAccount(newUser());
    String k = key();
    List<Object> res = runConcurrently(20, () -> ledger.transfer(k, "T", 1, a, b, 100));
    assertThat(res).allMatch(r -> r instanceof Long);
    assertThat(res.stream().distinct().count()).isEqualTo(1);
    assertThat(ledger.userBalance(u)).isEqualTo(900);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void concurrentOppositeTransfersDoNotDeadlock() throws Exception {
    long u1 = fundedUser(10_000);
    long u2 = fundedUser(10_000);
    long a = ledger.ensureUserAccount(u1);
    long b = ledger.ensureUserAccount(u2);
    int[] i = {0};
    List<Object> res =
        runConcurrently(
            30,
            () -> {
              boolean fwd;
              synchronized (i) {
                fwd = (i[0]++ % 2) == 0;
              }
              return fwd
                  ? ledger.transfer(key(), "T", 1, a, b, 5)
                  : ledger.transfer(key(), "T", 1, b, a, 5);
            });
    assertThat(res).allMatch(r -> r instanceof Long);
    assertThat(ledger.userBalance(u1) + ledger.userBalance(u2)).isEqualTo(20_000);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void reverseRestoresBalancesAndOnlyOnce() {
    long u = fundedUser(300);
    long a = ledger.ensureUserAccount(u);
    long b = ledger.ensureUserAccount(newUser());
    long j = ledger.transfer(key(), "T", 1, a, b, 120);
    long r1 = ledger.reverse(j, "oops");
    long r2 = ledger.reverse(j, "oops");
    assertThat(r2).isEqualTo(r1);
    assertThat(ledger.userBalance(u)).isEqualTo(300);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void missingAccountRejected() {
    long a = ledger.ensureUserAccount(fundedUser(10));
    assertThatThrownBy(() -> ledger.transfer(key(), "T", 1, a, 999_999_999L, 1))
        .isInstanceOf(AccountNotFoundException.class);
  }

  @Test
  void fundingFlowAndIdempotency() {
    long u = newUser();
    String k = UUID.randomUUID().toString();
    var o1 = funding.recharge(u, k, "SIM", 5000);
    var o2 = funding.recharge(u, k, "SIM", 5000);
    assertThat(o2.id()).isEqualTo(o1.id());
    assertThat(o1.status()).isEqualTo("SUCCESS");
    assertThat(ledger.userBalance(u)).isEqualTo(5000);
    assertThatThrownBy(() -> funding.recharge(u, k, "SIM", 6000))
        .isInstanceOf(IdempotencyConflictException.class);

    var w = funding.withdraw(u, UUID.randomUUID().toString(), "SIM", 2000);
    assertThat(w.status()).isEqualTo("SUCCESS");
    assertThat(ledger.userBalance(u)).isEqualTo(3000);
    assertThatThrownBy(() -> funding.withdraw(u, UUID.randomUUID().toString(), "SIM", 3001))
        .isInstanceOf(InsufficientBalanceException.class);
    var f = funding.withdraw(u, UUID.randomUUID().toString(), "FAIL", 100);
    assertThat(f.status()).isEqualTo("FAILED");
    assertThat(ledger.userBalance(u)).isEqualTo(3000);
    assertThatThrownBy(() -> funding.recharge(u, UUID.randomUUID().toString(), "SIM", 0))
        .isInstanceOf(InvalidAmountException.class);
    assertThatThrownBy(() -> funding.recharge(u, UUID.randomUUID().toString(), "SIM", -5))
        .isInstanceOf(InvalidAmountException.class);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void concurrentWithdrawalsCannotOverdraw() throws Exception {
    long u = fundedUser(100);
    List<Object> res =
        runConcurrently(25, () -> funding.withdraw(u, UUID.randomUUID().toString(), "SIM", 10));
    assertThat(res.stream().filter(r -> r instanceof ChannelOrder).count()).isEqualTo(10);
    assertThat(res.stream().filter(r -> r instanceof InsufficientBalanceException).count())
        .isEqualTo(15);
    assertThat(ledger.userBalance(u)).isZero();
    assertLedgerConsistent(jdbc);
  }
}
