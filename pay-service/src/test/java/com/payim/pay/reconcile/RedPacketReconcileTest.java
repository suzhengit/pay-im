package com.payim.pay.reconcile;

import static com.payim.pay.account.TestSupport.newUser;
import static org.assertj.core.api.Assertions.assertThat;

import com.payim.pay.account.FundingService;
import com.payim.pay.account.LedgerService;
import com.payim.pay.redpacket.FakeMembershipSource;
import com.payim.pay.redpacket.LedgerServiceAdapter;
import com.payim.pay.redpacket.RedPacketKind;
import com.payim.pay.redpacket.RedPacketService;
import com.payim.pay.redpacket.RedPacketStatus;
import java.time.Duration;
import java.time.Instant;
import java.time.LocalDate;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.List;
import java.util.UUID;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.jdbc.core.JdbcTemplate;

/** 对账里的红包核对用真实 red_packet / red_packet_slot 表(JdbcRedPacketFactSource)执行,不再跳过。 */
@SpringBootTest(
    properties = {
      "payim.reconcile.enabled=true",
      "payim.reconcile.schedule-enabled=false",
      "spring.datasource.url=${payim.test.db-url:jdbc:h2:mem:rprecon;MODE=PostgreSQL;DATABASE_TO_LOWER=TRUE;DEFAULT_NULL_ORDERING=HIGH;LOCK_TIMEOUT=10000;DB_CLOSE_DELAY=-1}"
    })
class RedPacketReconcileTest {
  @Autowired ReconciliationService recon;
  @Autowired RedPacketService packets;
  @Autowired FundingService funding;
  @Autowired LedgerService ledger;
  @Autowired FakeMembershipSource membership;
  @Autowired JdbcTemplate jdbc;

  private static int day = 0;

  private ReconReport run() {
    return recon.run(LocalDate.of(2030, 1, 1).plusDays(day++), "MANUAL");
  }

  private long funded(long amount) {
    long u = newUser();
    funding.recharge(u, UUID.randomUUID().toString(), "SIM", amount);
    return u;
  }

  private static boolean has(ReconReport r, DiffType t, long refId) {
    return r.diffs().stream()
        .anyMatch(d -> d.type() == t && d.refId().equals(String.valueOf(refId)));
  }

  private void expireInThePast(long id) {
    jdbc.update(
        "UPDATE red_packet SET expire_at = ? WHERE id = ?",
        OffsetDateTime.ofInstant(Instant.now().minusSeconds(10), ZoneOffset.UTC),
        id);
  }

  /** 覆盖 OPEN(部分领)、FINISHED、EXPIRED(已退回)、OPEN(未领)四种状态。 */
  private long[] lifecycle() {
    long a = funded(100_000);
    long b = newUser();
    long c = newUser();
    String conv = membership.group(a, b, c);
    long p1 =
        packets
            .create(
                "k" + UUID.randomUUID(),
                a,
                conv,
                RedPacketKind.RANDOM,
                1_000,
                4,
                Duration.ofHours(1))
            .id();
    packets.claim(p1, b);
    long p2 =
        packets
            .create(
                "k" + UUID.randomUUID(), a, conv, RedPacketKind.FIXED, 300, 3, Duration.ofHours(1))
            .id();
    packets.claim(p2, a);
    packets.claim(p2, b);
    packets.claim(p2, c);
    long p3 =
        packets
            .create(
                "k" + UUID.randomUUID(), a, conv, RedPacketKind.FIXED, 700, 7, Duration.ofHours(1))
            .id();
    packets.claim(p3, b);
    expireInThePast(p3);
    assertThat(packets.expireDue(10)).isGreaterThanOrEqualTo(1);
    long p4 =
        packets
            .create(
                "k" + UUID.randomUUID(), a, conv, RedPacketKind.FIXED, 500, 5, Duration.ofHours(1))
            .id();
    return new long[] {p1, p2, p3, p4};
  }

  @Test
  void realRedPacketsReconcileCleanAndTheCheckActuallyRuns() {
    long[] ids = lifecycle();
    var facts = new JdbcRedPacketFactSource(jdbc).list();
    assertThat(facts).extracting(RedPacketFact::id).contains(ids[0], ids[1], ids[2], ids[3]);
    assertThat(facts)
        .filteredOn(f -> f.id() == ids[1])
        .singleElement()
        .satisfies(
            f -> {
              assertThat(f.status()).isEqualTo(RedPacketStatus.FINISHED);
              assertThat(f.claimedAmount()).isEqualTo(300);
              assertThat(f.remainingAmount()).isZero();
            });
    assertThat(facts)
        .filteredOn(f -> f.id() == ids[2])
        .singleElement()
        .satisfies(
            f -> {
              assertThat(f.status()).isEqualTo(RedPacketStatus.EXPIRED);
              assertThat(f.remainingAmount()).isEqualTo(600); // 保留为已退回金额
              assertThat(f.claimedAmount()).isEqualTo(100);
            });
    ReconReport r = run();
    assertThat(r.diffs()).isEmpty();
    assertThat(r.status()).isEqualTo("CLEAN");
  }

  @Test
  void tamperedPacketRowIsDetected() {
    long[] ids = lifecycle();
    long p1 = ids[0];
    jdbc.update("UPDATE red_packet SET remaining_amount = remaining_amount - 1 WHERE id = ?", p1);
    try {
      ReconReport r = run();
      assertThat(has(r, DiffType.PACKET_AMOUNT_MISMATCH, p1)).isTrue();
      assertThat(has(r, DiffType.ESCROW_MISMATCH, p1)).isTrue(); // 中间户 = 实际剩余,红包行被改小
    } finally {
      jdbc.update("UPDATE red_packet SET remaining_amount = remaining_amount + 1 WHERE id = ?", p1);
    }
    assertThat(run().diffs()).isEmpty();
  }

  @Test
  void tamperedClaimRecordIsDetected() {
    long[] ids = lifecycle();
    long p2 = ids[1];
    long claimer =
        jdbc.queryForObject(
            "SELECT claimer_id FROM red_packet_slot WHERE red_packet_id = ? AND seq = 1",
            Long.class,
            p2);
    jdbc.update(
        "UPDATE red_packet_slot SET claimer_id = NULL, claimed_at = NULL "
            + "WHERE red_packet_id = ? AND seq = 1",
        p2);
    try {
      assertThat(has(run(), DiffType.PACKET_AMOUNT_MISMATCH, p2)).isTrue();
    } finally {
      jdbc.update(
          "UPDATE red_packet_slot SET claimer_id = ?, claimed_at = CURRENT_TIMESTAMP "
              + "WHERE red_packet_id = ? AND seq = 1",
          claimer,
          p2);
    }
    assertThat(run().diffs()).isEmpty();
  }

  @Test
  void expiredPacketWhoseRefundNeverHappenedLeavesResidualEscrow() {
    long a = funded(10_000);
    String conv = membership.group(a);
    long p =
        packets
            .create(
                "k" + UUID.randomUUID(), a, conv, RedPacketKind.FIXED, 400, 2, Duration.ofHours(1))
            .id();
    expireInThePast(p);
    jdbc.update("UPDATE red_packet SET status = 'EXPIRED' WHERE id = ?", p); // 过期但没退钱
    ReconReport r = run();
    assertThat(has(r, DiffType.ESCROW_RESIDUAL, p)).isTrue();
    List<ReconDiff> mine =
        r.diffs().stream().filter(d -> d.refId().equals(String.valueOf(p))).toList();
    assertThat(mine).extracting(ReconDiff::actual).contains(400L);
    // 补退回后恢复
    new LedgerServiceAdapter(ledger).refundFromEscrow(p, a, 400);
  }

  @Test
  void escrowWithoutAnyPacketIsReportedAsOrphan() {
    long a = funded(10_000);
    long ghost = 888_000_000L + newUser();
    LedgerServiceAdapter port = new LedgerServiceAdapter(ledger);
    port.freezeToEscrow(ghost, a, 250); // 有钱在中间户,但没有红包单据
    long escrowAcc = ledger.ensureAccount(com.payim.pay.account.AccountType.RP_ESCROW, ghost);
    ReconReport r = run();
    assertThat(
            r.diffs().stream()
                .anyMatch(
                    d ->
                        d.type() == DiffType.ORPHAN_ESCROW
                            && d.refId().equals(String.valueOf(escrowAcc))))
        .isTrue();
    port.refundFromEscrow(ghost, a, 250);
  }
}
