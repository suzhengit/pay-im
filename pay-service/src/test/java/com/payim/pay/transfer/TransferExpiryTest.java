package com.payim.pay.transfer;

import static com.payim.pay.account.TestSupport.assertLedgerConsistent;
import static com.payim.pay.account.TestSupport.newUser;
import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import com.payim.pay.account.FundingService;
import com.payim.pay.account.LedgerService;
import java.time.Clock;
import java.time.Duration;
import java.time.Instant;
import java.time.ZoneOffset;
import java.util.UUID;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.context.TestConfiguration;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Import;
import org.springframework.context.annotation.Primary;
import org.springframework.jdbc.core.JdbcTemplate;

@SpringBootTest
@Import(TransferExpiryTest.ClockConfig.class)
class TransferExpiryTest {

  static final AtomicReference<Instant> NOW = new AtomicReference<>(Instant.now());

  @TestConfiguration
  static class ClockConfig {
    @Bean
    @Primary
    Clock testClock() {
      return new Clock() {
        public java.time.ZoneId getZone() {
          return ZoneOffset.UTC;
        }

        public Clock withZone(java.time.ZoneId z) {
          return this;
        }

        public Instant instant() {
          return NOW.get();
        }
      };
    }
  }

  @Autowired TransferService transfers;
  @Autowired LedgerService ledger;
  @Autowired FundingService funding;
  @Autowired JdbcTemplate jdbc;

  @Test
  void expiredTransferCannotBeConfirmedButIsRefunded() {
    NOW.set(Instant.now());
    long from = newUser();
    long to = newUser();
    funding.recharge(from, UUID.randomUUID().toString(), "SIM", 1000);
    Transfer t = transfers.create(from, to, UUID.randomUUID().toString(), 400);
    assertThatThrownBy(() -> transfers.refund(t.id(), 0, RefundReason.EXPIRED))
        .isInstanceOf(TransferException.class);

    NOW.set(Instant.now().plus(Duration.ofHours(25)));
    assertThatThrownBy(() -> transfers.confirm(t.id(), to)).isInstanceOf(TransferException.class);
    assertThat(transfers.refundExpired(100)).isGreaterThanOrEqualTo(1);
    assertThat(transfers.get(t.id()).status()).isEqualTo(TransferStatus.REFUNDED);
    assertThat(transfers.refundExpired(100)).isZero();
    assertThat(ledger.userBalance(from)).isEqualTo(1000);
    NOW.set(Instant.now());
    assertLedgerConsistent(jdbc);
  }
}
