package com.payim.pay.transfer;

import static com.payim.pay.account.TestSupport.assertLedgerConsistent;
import static com.payim.pay.account.TestSupport.newUser;
import static com.payim.pay.account.TestSupport.runConcurrently;
import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import com.payim.pay.account.FundingService;
import com.payim.pay.account.IdempotencyConflictException;
import com.payim.pay.account.InsufficientBalanceException;
import com.payim.pay.account.InvalidAmountException;
import com.payim.pay.account.LedgerService;
import java.util.List;
import java.util.UUID;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.jdbc.core.JdbcTemplate;

@SpringBootTest(properties = "payim.transfer.fee-bps=100")
class TransferServiceTest {

  @Autowired TransferService transfers;
  @Autowired LedgerService ledger;
  @Autowired FundingService funding;
  @Autowired JdbcTemplate jdbc;

  private long funded(long amount) {
    long u = newUser();
    funding.recharge(u, UUID.randomUUID().toString(), "SIM", amount);
    return u;
  }

  private String key() {
    return UUID.randomUUID().toString();
  }

  @Test
  void createConfirmFlowChargesFeeAndPaysPayee() {
    long from = funded(10_000);
    long to = newUser();
    long feeBefore = ledger.balanceOf(ledger.feeAccountId()).orElseThrow();
    Transfer t = transfers.create(from, to, key(), 1000);
    assertThat(t.status()).isEqualTo(TransferStatus.PENDING_CONFIRM);
    assertThat(t.fee()).isEqualTo(10);
    assertThat(ledger.userBalance(from)).isEqualTo(10_000 - 1010);
    assertThat(ledger.userBalance(to)).isZero();

    Transfer c = transfers.confirm(t.id(), to);
    assertThat(c.status()).isEqualTo(TransferStatus.COMPLETED);
    assertThat(transfers.confirm(t.id(), to).status()).isEqualTo(TransferStatus.COMPLETED);
    assertThat(ledger.userBalance(to)).isEqualTo(1000);
    assertThat(ledger.balanceOf(ledger.feeAccountId()).orElseThrow()).isEqualTo(feeBefore + 10);
    assertThatThrownBy(() -> transfers.refund(t.id(), to, RefundReason.REJECTED))
        .isInstanceOf(TransferException.class);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void refundReturnsPrincipalAndKeepsFee() {
    long from = funded(5000);
    long to = newUser();
    Transfer t = transfers.create(from, to, key(), 1000);
    Transfer r = transfers.refund(t.id(), to, RefundReason.REJECTED);
    assertThat(r.status()).isEqualTo(TransferStatus.REFUNDED);
    assertThat(transfers.refund(t.id(), to, RefundReason.REJECTED).status())
        .isEqualTo(TransferStatus.REFUNDED);
    assertThat(ledger.userBalance(from)).isEqualTo(5000 - 10);
    assertThatThrownBy(() -> transfers.confirm(t.id(), to)).isInstanceOf(TransferException.class);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void permissionsEnforced() {
    long from = funded(5000);
    long to = newUser();
    Transfer t = transfers.create(from, to, key(), 100);
    assertThatThrownBy(() -> transfers.confirm(t.id(), from))
        .isInstanceOf(TransferException.class)
        .extracting(e -> ((TransferException) e).code())
        .isEqualTo("FORBIDDEN");
    assertThatThrownBy(() -> transfers.refund(t.id(), to, RefundReason.CANCELLED))
        .isInstanceOf(TransferException.class);
    assertThat(transfers.refund(t.id(), from, RefundReason.CANCELLED).status())
        .isEqualTo(TransferStatus.REFUNDED);
  }

  @Test
  void duplicateRequestReturnsSameTransferAndChargesOnce() {
    long from = funded(5000);
    long to = newUser();
    String k = key();
    Transfer t1 = transfers.create(from, to, k, 1000);
    Transfer t2 = transfers.create(from, to, k, 1000);
    assertThat(t2.id()).isEqualTo(t1.id());
    assertThat(ledger.userBalance(from)).isEqualTo(5000 - 1010);
    assertThatThrownBy(() -> transfers.create(from, to, k, 1001))
        .isInstanceOf(IdempotencyConflictException.class);
    assertThatThrownBy(() -> transfers.create(from, newUser(), k, 1000))
        .isInstanceOf(IdempotencyConflictException.class);
  }

  @Test
  void concurrentDuplicateSubmissionCreatesOneTransfer() throws Exception {
    long from = funded(100_000);
    long to = newUser();
    String k = key();
    List<Object> res = runConcurrently(20, () -> transfers.create(from, to, k, 1000).id());
    assertThat(res).allMatch(r -> r instanceof Long);
    assertThat(res.stream().distinct().count()).isEqualTo(1);
    assertThat(ledger.userBalance(from)).isEqualTo(100_000 - 1010);
    Integer n =
        jdbc.queryForObject(
            "SELECT COUNT(*) FROM transfer WHERE from_user = ?", Integer.class, from);
    assertThat(n).isEqualTo(1);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void concurrentOverspendByDistinctRequests() throws Exception {
    long from = funded(5050); // 5 笔 1000+10 手续费
    long to = newUser();
    List<Object> res = runConcurrently(20, () -> transfers.create(from, to, key(), 1000));
    assertThat(res.stream().filter(r -> r instanceof Transfer).count()).isEqualTo(5);
    assertThat(res.stream().filter(r -> r instanceof InsufficientBalanceException).count())
        .isEqualTo(15);
    assertThat(ledger.userBalance(from)).isZero();
    assertLedgerConsistent(jdbc);
  }

  @Test
  void confirmAndRefundRaceHasExactlyOneWinner() throws Exception {
    for (int round = 0; round < 5; round++) {
      long from = funded(5000);
      long to = newUser();
      Transfer t = transfers.create(from, to, key(), 1000);
      int[] i = {0};
      List<Object> res =
          runConcurrently(
              10,
              () -> {
                boolean confirm;
                synchronized (i) {
                  confirm = (i[0]++ % 2) == 0;
                }
                return confirm
                    ? transfers.confirm(t.id(), to)
                    : transfers.refund(t.id(), from, RefundReason.CANCELLED);
              });
      Transfer fin = transfers.get(t.id());
      assertThat(fin.status()).isIn(TransferStatus.COMPLETED, TransferStatus.REFUNDED);
      long payee = ledger.userBalance(to);
      long sender = ledger.userBalance(from);
      if (fin.status() == TransferStatus.COMPLETED) {
        assertThat(payee).isEqualTo(1000);
        assertThat(sender).isEqualTo(5000 - 1010);
      } else {
        assertThat(payee).isZero();
        assertThat(sender).isEqualTo(5000 - 10);
      }
      assertThat(res).hasSize(10);
      assertLedgerConsistent(jdbc);
    }
  }

  @Test
  void amountBoundaries() {
    long from = funded(1000);
    long to = newUser();
    for (long bad : new long[] {0, -1, Long.MIN_VALUE}) {
      assertThatThrownBy(() -> transfers.create(from, to, key(), bad))
          .isInstanceOf(InvalidAmountException.class);
    }
    // amount * feeBps 溢出
    assertThatThrownBy(() -> transfers.create(from, to, key(), Long.MAX_VALUE))
        .isInstanceOf(InvalidAmountException.class);
    assertThatThrownBy(() -> transfers.create(from, from, key(), 1))
        .isInstanceOf(TransferException.class);
    assertThatThrownBy(() -> transfers.create(from, to, key(), 1000))
        .isInstanceOf(InsufficientBalanceException.class); // 1000+10 > 1000
    assertThat(ledger.userBalance(from)).isEqualTo(1000);
  }
}
