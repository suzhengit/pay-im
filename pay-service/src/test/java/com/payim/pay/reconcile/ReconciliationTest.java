package com.payim.pay.reconcile;

import static com.payim.pay.account.TestSupport.newUser;
import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.get;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.post;
import static org.springframework.test.web.servlet.result.MockMvcResultMatchers.content;
import static org.springframework.test.web.servlet.result.MockMvcResultMatchers.jsonPath;
import static org.springframework.test.web.servlet.result.MockMvcResultMatchers.status;

import com.payim.pay.account.AccountType;
import com.payim.pay.account.FundingService;
import com.payim.pay.account.LedgerService;
import com.payim.pay.account.TestSupport;
import com.payim.pay.redpacket.LedgerServiceAdapter;
import com.payim.pay.redpacket.RedPacketStatus;
import com.payim.pay.transfer.RefundReason;
import com.payim.pay.transfer.Transfer;
import com.payim.pay.transfer.TransferService;
import java.time.LocalDate;
import java.util.ArrayList;
import java.util.List;
import java.util.UUID;
import java.util.concurrent.CopyOnWriteArrayList;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.autoconfigure.web.servlet.AutoConfigureMockMvc;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.context.TestConfiguration;
import org.springframework.context.annotation.Bean;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.test.web.servlet.MockMvc;

@SpringBootTest(
    properties = {
      "payim.reconcile.enabled=true",
      "payim.reconcile.schedule-enabled=false",
      "spring.datasource.url=${payim.test.db-url:jdbc:h2:mem:recon;MODE=PostgreSQL;DATABASE_TO_LOWER=TRUE;DEFAULT_NULL_ORDERING=HIGH;LOCK_TIMEOUT=10000;DB_CLOSE_DELAY=-1}"
    })
@AutoConfigureMockMvc
class ReconciliationTest {
  /** 与 src/test/resources/application.properties 中的 payim.internal.api-key 一致。 */
  static final String INTERNAL_KEY = "test-internal-key-1234567890";

  static final List<RedPacketFact> FACTS = new CopyOnWriteArrayList<>();

  @TestConfiguration
  static class Cfg {
    @Bean
    RedPacketFactSource facts() {
      return () -> new ArrayList<>(FACTS);
    }
  }

  @Autowired ReconciliationService recon;
  @Autowired LedgerService ledger;
  @Autowired FundingService funding;
  @Autowired TransferService transfers;
  @Autowired JdbcTemplate jdbc;
  @Autowired MockMvc mvc;

  private int day = 0;

  @BeforeEach
  void clean() {
    FACTS.clear();
    jdbc.update("DELETE FROM recon_diff");
    jdbc.update("DELETE FROM recon_batch");
    jdbc.update("DELETE FROM channel_order");
    jdbc.update("DELETE FROM transfer");
    TestSupport.tamper(jdbc, "UPDATE journal SET reverses_id = NULL");
    TestSupport.tamper(jdbc, "DELETE FROM journal_entry");
    TestSupport.tamper(jdbc, "DELETE FROM journal");
    jdbc.update("DELETE FROM account WHERE id > 2");
    jdbc.update("UPDATE account SET balance = 0 WHERE id <= 2");
  }

  private ReconReport run() {
    return recon.run(LocalDate.of(2026, 1, 1).plusDays(day++), "MANUAL");
  }

  private long funded(long amount) {
    long u = newUser();
    funding.recharge(u, UUID.randomUUID().toString(), "SIM", amount);
    return u;
  }

  /** 发一个红包到 OPEN 状态:冻结 total,登记事实。 */
  private long openPacket(long sender, long packetId, long total) {
    LedgerServiceAdapter port = new LedgerServiceAdapter(ledger);
    port.freezeToEscrow(packetId, sender, total);
    FACTS.add(new RedPacketFact(packetId, RedPacketStatus.OPEN, total, total, 0));
    return ledger.ensureAccount(AccountType.RP_ESCROW, packetId);
  }

  private void setFact(
      long packetId, RedPacketStatus st, long total, long remaining, long claimed) {
    FACTS.removeIf(f -> f.id() == packetId);
    FACTS.add(new RedPacketFact(packetId, st, total, remaining, claimed));
  }

  private static ReconDiff find(ReconReport r, DiffType t, String refId) {
    return r.diffs().stream()
        .filter(d -> d.type() == t && d.refId().equals(refId))
        .findFirst()
        .orElseThrow(() -> new AssertionError("missing " + t + " " + refId + " in " + r.diffs()));
  }

  /** 构造覆盖各类业务的正常数据。 */
  private void normalData() {
    long a = funded(100_000);
    long b = funded(50_000);
    Transfer t1 = transfers.create(a, b, UUID.randomUUID().toString(), 3000);
    transfers.confirm(t1.id(), b);
    Transfer t2 = transfers.create(a, b, UUID.randomUUID().toString(), 2000);
    transfers.refund(t2.id(), b, RefundReason.REJECTED);
    transfers.create(b, a, UUID.randomUUID().toString(), 500); // 在途
    LedgerServiceAdapter port = new LedgerServiceAdapter(ledger);
    long p1 = 9001;
    openPacket(a, p1, 1000);
    port.payFromEscrow(p1, b, 600);
    setFact(p1, RedPacketStatus.OPEN, 1000, 400, 600);
    long p2 = 9002;
    openPacket(b, p2, 300);
    port.payFromEscrow(p2, a, 300);
    setFact(p2, RedPacketStatus.FINISHED, 300, 0, 300);
    long p3 = 9003;
    openPacket(a, p3, 700);
    port.refundFromEscrow(p3, a, 700);
    setFact(p3, RedPacketStatus.EXPIRED, 700, 700, 0);
  }

  @Test
  void normalDataHasZeroDiffs() {
    normalData();
    ReconReport r = run();
    assertThat(r.status()).isEqualTo("CLEAN");
    assertThat(r.diffs()).isEmpty();
    assertThat(ReconExporter.toCsv(r)).startsWith("batch_id,").hasLineCount(1);
  }

  @Test
  void tamperedBalanceIsLocatedToAccount() {
    normalData();
    long user = funded(1000);
    long acc = ledger.ensureUserAccount(user);
    jdbc.update("UPDATE account SET balance = balance + 500 WHERE id = ?", acc);
    ReconReport r = run();
    assertThat(r.status()).isEqualTo("HAS_DIFF");
    ReconDiff d = find(r, DiffType.BALANCE_MISMATCH, String.valueOf(acc));
    assertThat(d.expected()).isEqualTo(1000);
    assertThat(d.actual()).isEqualTo(1500);
    assertThat(d.diffAmount()).isEqualTo(500);
    assertThat(d.detail()).contains("USER:" + user);
    assertThat(find(r, DiffType.GLOBAL_IMBALANCE, "ALL").diffAmount()).isNotZero();
    assertThat(r.diffs()).hasSize(2);
  }

  @Test
  void deletedEntryIsLocatedToJournalAndAccount() {
    long a = funded(10_000);
    long b = newUser();
    Transfer t = transfers.create(a, b, UUID.randomUUID().toString(), 1000);
    long escrow = ledger.ensureAccount(AccountType.TRF_ESCROW, t.id());
    Long journal =
        jdbc.queryForObject(
            "SELECT id FROM journal WHERE biz_type='TRF_CREATE' AND biz_id = ?",
            Long.class,
            t.id());
    TestSupport.tamper(
        jdbc, "DELETE FROM journal_entry WHERE journal_id = ? AND account_id = ?", journal, escrow);
    ReconReport r = run();
    ReconDiff uj = find(r, DiffType.UNBALANCED_JOURNAL, String.valueOf(journal));
    assertThat(uj.expected()).isEqualTo(1000); // 借方仍在
    assertThat(uj.actual()).isZero(); // 贷方被删
    assertThat(uj.detail()).contains("TRF_CREATE:" + t.id());
    ReconDiff bm = find(r, DiffType.BALANCE_MISMATCH, String.valueOf(escrow));
    assertThat(bm.expected()).isZero();
    assertThat(bm.actual()).isEqualTo(1000);
    // 整张凭证的分录被删光:空凭证
    TestSupport.tamper(jdbc, "DELETE FROM journal_entry WHERE journal_id = ?", journal);
    ReconReport r2 = run();
    assertThat(find(r2, DiffType.EMPTY_JOURNAL, String.valueOf(journal)).actual()).isZero();
  }

  @Test
  void extraEscrowBalanceOnFinishedPacketIsResidual() {
    long a = funded(10_000);
    long p = 9101;
    long escrow = openPacket(a, p, 500);
    new LedgerServiceAdapter(ledger).payFromEscrow(p, funded(0 + 1), 500);
    setFact(p, RedPacketStatus.FINISHED, 500, 0, 500);
    assertThat(run().diffs()).isEmpty();
    // 终态后又有 200 入了中间户(账本自洽,仅业务口径不符)
    ledger.transfer(
        "stray:" + UUID.randomUUID(), "ADJUST", p, ledger.ensureUserAccount(a), escrow, 200);
    ReconReport r = run();
    ReconDiff d = find(r, DiffType.ESCROW_RESIDUAL, String.valueOf(p));
    assertThat(d.expected()).isZero();
    assertThat(d.actual()).isEqualTo(200);
    assertThat(d.detail()).contains("escrow account " + escrow);
    assertThat(r.diffs()).hasSize(1);
  }

  @Test
  void openPacketEscrowMismatchAndAmountMismatchAndOrphan() {
    long a = funded(10_000);
    openPacket(a, 9201, 500);
    setFact(9201L, RedPacketStatus.OPEN, 500, 300, 0); // 剩余 300 但中间户 500, 且 total != 剩余+已领
    openPacket(a, 9202, 100); // 无业务单据的中间户
    FACTS.removeIf(f -> f.id() == 9202);
    ReconReport r = run();
    ReconDiff m = find(r, DiffType.ESCROW_MISMATCH, "9201");
    assertThat(m.expected()).isEqualTo(300);
    assertThat(m.actual()).isEqualTo(500);
    assertThat(find(r, DiffType.PACKET_AMOUNT_MISMATCH, "9201").diffAmount()).isEqualTo(-200);
    ReconDiff o =
        find(
            r,
            DiffType.ORPHAN_ESCROW,
            String.valueOf(ledger.ensureAccount(AccountType.RP_ESCROW, 9202)));
    assertThat(o.actual()).isEqualTo(100);
  }

  @Test
  void duplicateEntryAndDuplicateJournalDetected() {
    long a = funded(10_000);
    long b = newUser();
    Transfer t = transfers.create(a, b, UUID.randomUUID().toString(), 1000);
    transfers.confirm(t.id(), b);
    Long journal =
        jdbc.queryForObject(
            "SELECT id FROM journal WHERE biz_type='TRF_CONFIRM' AND biz_id = ?",
            Long.class,
            t.id());
    long payee = ledger.ensureUserAccount(b);
    TestSupport.tamper(
        jdbc,
        "INSERT INTO journal_entry (journal_id, account_id, direction, amount, balance_after)"
            + " SELECT journal_id, account_id, direction, amount, balance_after FROM journal_entry"
            + " WHERE journal_id = ? AND account_id = ?",
        journal,
        payee);
    ReconReport r = run();
    ReconDiff d = find(r, DiffType.DUPLICATE_ENTRY, journal + ":" + payee);
    assertThat(d.actual()).isEqualTo(2);
    find(r, DiffType.UNBALANCED_JOURNAL, String.valueOf(journal));
    find(r, DiffType.BALANCE_MISMATCH, String.valueOf(payee));

    // 同一业务单被不同幂等键重复入账
    clean();
    long a2 = funded(10_000);
    long b2 = newUser();
    Transfer t2 = transfers.create(a2, b2, UUID.randomUUID().toString(), 1000);
    transfers.confirm(t2.id(), b2);
    long escrow2 = ledger.ensureAccount(AccountType.TRF_ESCROW, t2.id());
    ledger.transfer(
        "dup:" + UUID.randomUUID(),
        "TRF_CONFIRM",
        t2.id(),
        ledger.ensureUserAccount(a2),
        escrow2,
        10);
    ReconReport r2 = run();
    ReconDiff dj = find(r2, DiffType.DUPLICATE_JOURNAL, "TRF_CONFIRM:" + t2.id());
    assertThat(dj.actual()).isEqualTo(2);
    // 中间户被多入 10:转账已完成,中间户应为 0
    assertThat(find(r2, DiffType.ESCROW_RESIDUAL, String.valueOf(t2.id())).actual()).isEqualTo(10);
  }

  @Test
  void pendingTransferEscrowMismatch() {
    long a = funded(10_000);
    Transfer t = transfers.create(a, newUser(), UUID.randomUUID().toString(), 1000);
    assertThat(run().diffs()).isEmpty();
    jdbc.update("UPDATE transfer SET amount = 1200 WHERE id = ?", t.id());
    ReconReport r = run();
    ReconDiff d = find(r, DiffType.ESCROW_MISMATCH, String.valueOf(t.id()));
    assertThat(d.expected()).isEqualTo(1200);
    assertThat(d.actual()).isEqualTo(1000);
    assertThat(d.diffAmount()).isEqualTo(-200);
  }

  @Test
  void rerunReplacesUntouchedBatchButRefusesHandledOne() {
    long acc = ledger.ensureUserAccount(funded(100));
    jdbc.update("UPDATE account SET balance = 1 WHERE id = ?", acc);
    LocalDate d = LocalDate.of(2027, 3, 3);
    ReconReport r1 = recon.run(d, "SCHEDULED");
    ReconReport r2 = recon.run(d, "MANUAL");
    assertThat(r2.batchId()).isNotEqualTo(r1.batchId());
    assertThat(recon.report(r1.batchId())).isEmpty();
    assertThat(r2.diffs()).hasSameSizeAs(r1.diffs());
    // 对账不会修正资金
    assertThat(ledger.balanceOf(acc)).contains(1L);
    jdbc.update("UPDATE recon_diff SET status = 'INVESTIGATING' WHERE batch_id = ?", r2.batchId());
    assertThatThrownBy(() -> recon.run(d, "MANUAL")).isInstanceOf(ReconException.class);
  }

  @Test
  void exportsAndManualTriggerEndpoint() throws Exception {
    long acc = ledger.ensureUserAccount(funded(100));
    jdbc.update("UPDATE account SET balance = 150 WHERE id = ?", acc);
    String body =
        mvc.perform(
                post("/internal/reconcile/run")
                    .header("X-Internal-Key", INTERNAL_KEY)
                    .param("bizDate", "2027-04-01"))
            .andExpect(status().isOk())
            .andExpect(jsonPath("$.status").value("HAS_DIFF"))
            .andExpect(
                jsonPath("$.diffs[?(@.diffType=='BALANCE_MISMATCH')].refId")
                    .value(String.valueOf(acc)))
            .andExpect(jsonPath("$.diffs[0].diffAmount").value(50))
            .andReturn()
            .getResponse()
            .getContentAsString();
    assertThat(body).contains("\"expected\"");
    long batch = recon.findBatchId(LocalDate.of(2027, 4, 1)).orElseThrow();
    mvc.perform(
            get("/internal/reconcile/batches/" + batch + "/report.csv")
                .header("X-Internal-Key", INTERNAL_KEY))
        .andExpect(status().isOk())
        .andExpect(
            content()
                .string(
                    org.hamcrest.Matchers.containsString(
                        "BALANCE_MISMATCH,account," + acc + ",100,150,50,OPEN")));
    mvc.perform(
            get("/internal/reconcile/batches/" + batch + "/report.json")
                .header("X-Internal-Key", INTERNAL_KEY))
        .andExpect(status().isOk())
        .andExpect(jsonPath("$.diffCount").value(2));
    mvc.perform(get("/internal/reconcile/batches/99999").header("X-Internal-Key", INTERNAL_KEY))
        .andExpect(status().isNotFound());
    mvc.perform(
            post("/internal/reconcile/run")
                .header("X-Internal-Key", INTERNAL_KEY)
                .param("bizDate", "bad"))
        .andExpect(status().is4xxClientError());
    assertThat(new ArrayList<>(FACTS)).isEmpty();
  }
}
