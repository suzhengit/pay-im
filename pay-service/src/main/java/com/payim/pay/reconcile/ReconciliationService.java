package com.payim.pay.reconcile;

import com.payim.pay.redpacket.RedPacketStatus;
import java.sql.Timestamp;
import java.time.Clock;
import java.time.Duration;
import java.time.Instant;
import java.time.LocalDate;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.Set;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.dao.DuplicateKeyException;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.jdbc.support.GeneratedKeyHolder;
import org.springframework.jdbc.support.KeyHolder;
import org.springframework.transaction.PlatformTransactionManager;
import org.springframework.transaction.TransactionDefinition;
import org.springframework.transaction.support.TransactionTemplate;

/**
 * 日终对账。只读校验账本与业务单据,差异写入 recon_diff,绝不修改账户余额、分录或业务单据。
 *
 * <p>校验阶段在一个 REPEATABLE_READ 只读事务内完成,保证各项检查看到同一份快照。
 */
public class ReconciliationService {
  private static final Logger log = LoggerFactory.getLogger(ReconciliationService.class);
  static final String RECON_TYPE = "LEDGER_INTERNAL";
  private static final Duration RUNNING_TIMEOUT = Duration.ofHours(1);

  /** 每个业务单对这些业务类型只应有一张凭证。 */
  private static final String ONCE_PER_BIZ =
      "'RP_CREATE','RP_REFUND','TRF_CREATE','TRF_CONFIRM','TRF_REFUND'";

  private static final String SIGNED =
      "CASE WHEN e.direction = a.normal_side THEN e.amount ELSE -e.amount END";

  private final JdbcTemplate jdbc;
  private final PlatformTransactionManager tm;
  private final RedPacketFactSource packets;
  private final Clock clock;

  public ReconciliationService(
      JdbcTemplate jdbc, PlatformTransactionManager tm, RedPacketFactSource packets, Clock clock) {
    this.jdbc = jdbc;
    this.tm = tm;
    this.packets = packets;
    this.clock = clock;
  }

  /**
   * 执行 bizDate 的对账。同日已有批次时:存在已被处理(非 OPEN)的差错则拒绝;否则作废旧批次后重跑。
   *
   * @param trigger SCHEDULED 或 MANUAL
   */
  public ReconReport run(LocalDate bizDate, String trigger) {
    long batchId = openBatch(bizDate, trigger);
    List<ReconDiff> diffs;
    try {
      TransactionTemplate ro = new TransactionTemplate(tm);
      ro.setReadOnly(true);
      ro.setIsolationLevel(TransactionDefinition.ISOLATION_REPEATABLE_READ);
      diffs = ro.execute(s -> collect());
    } catch (RuntimeException e) {
      log.error("reconciliation batch {} failed", batchId, e);
      throw e;
    }
    TransactionTemplate rw = new TransactionTemplate(tm);
    rw.executeWithoutResult(
        s -> {
          for (ReconDiff d : diffs) {
            jdbc.update(
                "INSERT INTO recon_diff (batch_id, diff_type, ref_type, ref_id, expected, actual,"
                    + " diff_amount, detail) VALUES (?,?,?,?,?,?,?,?)",
                batchId,
                d.type().name(),
                d.refType(),
                d.refId(),
                d.expected(),
                d.actual(),
                d.diffAmount(),
                d.detail());
          }
          jdbc.update(
              "UPDATE recon_batch SET status = ?, diff_count = ?, finished_at = ? WHERE id = ?",
              diffs.isEmpty() ? "CLEAN" : "HAS_DIFF",
              diffs.size(),
              Timestamp.from(clock.instant()),
              batchId);
        });
    if (!diffs.isEmpty()) {
      log.warn("reconciliation {} found {} diffs (batch {})", bizDate, diffs.size(), batchId);
    }
    return report(batchId).orElseThrow();
  }

  public Optional<ReconReport> report(long batchId) {
    List<Object[]> rows =
        jdbc.query(
            "SELECT biz_date, status, trigger_type, started_at, finished_at FROM recon_batch"
                + " WHERE id = ?",
            (rs, i) ->
                new Object[] {
                  rs.getObject("biz_date", LocalDate.class),
                  rs.getString("status"),
                  rs.getString("trigger_type"),
                  rs.getTimestamp("started_at"),
                  rs.getTimestamp("finished_at")
                },
            batchId);
    if (rows.isEmpty()) {
      return Optional.empty();
    }
    Object[] r = rows.get(0);
    List<ReconDiff> diffs =
        jdbc.query(
            "SELECT diff_type, ref_type, ref_id, expected, actual, detail, status FROM recon_diff"
                + " WHERE batch_id = ? ORDER BY id",
            (rs, i) ->
                new ReconDiff(
                    DiffType.valueOf(rs.getString("diff_type")),
                    rs.getString("ref_type"),
                    rs.getString("ref_id"),
                    nullableLong(rs.getObject("expected")),
                    nullableLong(rs.getObject("actual")),
                    rs.getString("detail"),
                    rs.getString("status")),
            batchId);
    return Optional.of(
        new ReconReport(
            batchId,
            (LocalDate) r[0],
            (String) r[1],
            (String) r[2],
            ((Timestamp) r[3]).toInstant(),
            r[4] == null ? null : ((Timestamp) r[4]).toInstant(),
            diffs));
  }

  public Optional<Long> findBatchId(LocalDate bizDate) {
    List<Long> ids =
        jdbc.queryForList(
            "SELECT id FROM recon_batch WHERE biz_date = ? AND recon_type = ?",
            Long.class,
            bizDate,
            RECON_TYPE);
    return ids.stream().findFirst();
  }

  private static Long nullableLong(Object o) {
    return o == null ? null : ((Number) o).longValue();
  }

  private long openBatch(LocalDate bizDate, String trigger) {
    TransactionTemplate tx = new TransactionTemplate(tm);
    Long id =
        tx.execute(
            s -> {
              List<Object[]> old =
                  jdbc.query(
                      "SELECT id, status, started_at FROM recon_batch WHERE biz_date = ?"
                          + " AND recon_type = ?",
                      (rs, i) ->
                          new Object[] {
                            rs.getLong("id"), rs.getString("status"), rs.getTimestamp("started_at")
                          },
                      bizDate,
                      RECON_TYPE);
              if (!old.isEmpty()) {
                long oldId = (Long) old.get(0)[0];
                Instant started = ((Timestamp) old.get(0)[2]).toInstant();
                if ("RUNNING".equals(old.get(0)[1])
                    && started.isAfter(clock.instant().minus(RUNNING_TIMEOUT))) {
                  throw new ReconException("reconciliation for " + bizDate + " is still running");
                }
                Integer handled =
                    jdbc.queryForObject(
                        "SELECT COUNT(*) FROM recon_diff WHERE batch_id = ? AND status <> 'OPEN'",
                        Integer.class,
                        oldId);
                if (handled != null && handled > 0) {
                  throw new ReconException(
                      "batch "
                          + oldId
                          + " for "
                          + bizDate
                          + " already has handled diffs; cannot re-run");
                }
                jdbc.update("DELETE FROM recon_diff WHERE batch_id = ?", oldId);
                jdbc.update("DELETE FROM recon_batch WHERE id = ?", oldId);
              }
              KeyHolder kh = new GeneratedKeyHolder();
              try {
                jdbc.update(
                    con -> {
                      var ps =
                          con.prepareStatement(
                              "INSERT INTO recon_batch (biz_date, recon_type, trigger_type,"
                                  + " started_at) VALUES (?,?,?,?)",
                              new String[] {"id"});
                      ps.setObject(1, bizDate);
                      ps.setString(2, RECON_TYPE);
                      ps.setString(3, trigger);
                      ps.setTimestamp(4, Timestamp.from(clock.instant()));
                      return ps;
                    },
                    kh);
              } catch (DuplicateKeyException e) {
                throw new ReconException("reconciliation for " + bizDate + " is already running");
              }
              return kh.getKey().longValue();
            });
    return id;
  }

  /** 全部检查,返回去重后的差错列表。 */
  List<ReconDiff> collect() {
    Map<String, ReconDiff> out = new LinkedHashMap<>();
    List<ReconDiff> all = new ArrayList<>();
    all.addAll(balanceMismatch());
    all.addAll(unbalancedJournals());
    all.addAll(emptyJournals());
    all.addAll(duplicateEntries());
    all.addAll(duplicateJournals());
    all.addAll(globalImbalance());
    all.addAll(transferEscrows());
    all.addAll(redPacketEscrows());
    for (ReconDiff d : all) {
      out.putIfAbsent(d.key(), d);
    }
    return new ArrayList<>(out.values());
  }

  /** 每个账户余额 = 分录累计。 */
  private List<ReconDiff> balanceMismatch() {
    return jdbc.query(
        "SELECT a.id, a.owner_type, a.owner_id, a.balance, COALESCE(SUM("
            + SIGNED
            + "), 0) AS expected FROM account a LEFT JOIN journal_entry e ON e.account_id = a.id"
            + " GROUP BY a.id, a.owner_type, a.owner_id, a.balance, a.normal_side"
            + " HAVING a.balance <> COALESCE(SUM("
            + SIGNED
            + "), 0) ORDER BY a.id",
        (rs, i) ->
            new ReconDiff(
                DiffType.BALANCE_MISMATCH,
                "account",
                String.valueOf(rs.getLong("id")),
                rs.getLong("expected"),
                rs.getLong("balance"),
                "account "
                    + rs.getLong("id")
                    + " ("
                    + rs.getString("owner_type")
                    + ":"
                    + rs.getLong("owner_id")
                    + ") balance differs from sum of entries"));
  }

  /** 每张凭证借方合计 = 贷方合计。expected=借方,actual=贷方。 */
  private List<ReconDiff> unbalancedJournals() {
    String d = "SUM(CASE WHEN e.direction = 'D' THEN e.amount ELSE 0 END)";
    String c = "SUM(CASE WHEN e.direction = 'C' THEN e.amount ELSE 0 END)";
    return jdbc.query(
        "SELECT e.journal_id, j.biz_type, j.biz_id, "
            + d
            + " AS d, "
            + c
            + " AS c FROM journal_entry e JOIN journal j ON j.id = e.journal_id"
            + " GROUP BY e.journal_id, j.biz_type, j.biz_id HAVING "
            + d
            + " <> "
            + c
            + " ORDER BY e.journal_id",
        (rs, i) ->
            new ReconDiff(
                DiffType.UNBALANCED_JOURNAL,
                "journal",
                String.valueOf(rs.getLong("journal_id")),
                rs.getLong("d"),
                rs.getLong("c"),
                "journal "
                    + rs.getLong("journal_id")
                    + " ("
                    + rs.getString("biz_type")
                    + ":"
                    + rs.getLong("biz_id")
                    + ") expected=debit total, actual=credit total"));
  }

  private List<ReconDiff> emptyJournals() {
    return jdbc.query(
        "SELECT j.id, j.biz_type, j.biz_id FROM journal j WHERE NOT EXISTS"
            + " (SELECT 1 FROM journal_entry e WHERE e.journal_id = j.id) ORDER BY j.id",
        (rs, i) ->
            new ReconDiff(
                DiffType.EMPTY_JOURNAL,
                "journal",
                String.valueOf(rs.getLong("id")),
                null,
                0L,
                "journal "
                    + rs.getLong("id")
                    + " ("
                    + rs.getString("biz_type")
                    + ":"
                    + rs.getLong("biz_id")
                    + ") has no entries"));
  }

  private List<ReconDiff> duplicateEntries() {
    return jdbc.query(
        "SELECT journal_id, account_id, direction, amount, COUNT(*) AS n FROM journal_entry"
            + " GROUP BY journal_id, account_id, direction, amount HAVING COUNT(*) > 1"
            + " ORDER BY journal_id, account_id",
        (rs, i) ->
            new ReconDiff(
                DiffType.DUPLICATE_ENTRY,
                "journal_entry",
                rs.getLong("journal_id") + ":" + rs.getLong("account_id"),
                1L,
                rs.getLong("n"),
                "journal "
                    + rs.getLong("journal_id")
                    + " has "
                    + rs.getLong("n")
                    + " identical entries on account "
                    + rs.getLong("account_id")
                    + " ("
                    + rs.getString("direction")
                    + " "
                    + rs.getLong("amount")
                    + ")"));
  }

  private List<ReconDiff> duplicateJournals() {
    return jdbc.query(
        "SELECT biz_type, biz_id, COUNT(*) AS n FROM journal WHERE biz_type IN ("
            + ONCE_PER_BIZ
            + ") GROUP BY biz_type, biz_id HAVING COUNT(*) > 1 ORDER BY biz_type, biz_id",
        (rs, i) ->
            new ReconDiff(
                DiffType.DUPLICATE_JOURNAL,
                "journal_biz",
                rs.getString("biz_type") + ":" + rs.getLong("biz_id"),
                1L,
                rs.getLong("n"),
                rs.getLong("n")
                    + " journals for "
                    + rs.getString("biz_type")
                    + " biz_id="
                    + rs.getLong("biz_id")));
  }

  /** D 类账户余额合计 = C 类账户余额合计。expected=C 合计,actual=D 合计。 */
  private List<ReconDiff> globalImbalance() {
    Long d =
        jdbc.queryForObject(
            "SELECT COALESCE(SUM(balance), 0) FROM account WHERE normal_side = 'D'", Long.class);
    Long c =
        jdbc.queryForObject(
            "SELECT COALESCE(SUM(balance), 0) FROM account WHERE normal_side = 'C'", Long.class);
    if (d.equals(c)) {
      return List.of();
    }
    return List.of(
        new ReconDiff(
            DiffType.GLOBAL_IMBALANCE,
            "ledger",
            "ALL",
            c,
            d,
            "sum of D-side balances differs from sum of C-side balances (expected=C, actual=D)"));
  }

  /** 转账中间户:PENDING_CONFIRM 应等于 amount,其余应为 0;无单据的中间户余额应为 0。 */
  private List<ReconDiff> transferEscrows() {
    List<ReconDiff> out = new ArrayList<>();
    jdbc.query(
        "SELECT t.id, t.status, t.amount, t.escrow_account, a.balance FROM transfer t"
            + " LEFT JOIN account a ON a.id = t.escrow_account ORDER BY t.id",
        rs -> {
          long id = rs.getLong("id");
          String status = rs.getString("status");
          boolean pending = "PENDING_CONFIRM".equals(status);
          long expected = pending ? rs.getLong("amount") : 0L;
          Object escrow = rs.getObject("escrow_account");
          if (escrow == null) {
            if (pending || "COMPLETED".equals(status) || "REFUNDED".equals(status)) {
              out.add(
                  new ReconDiff(
                      DiffType.ESCROW_MISSING,
                      "transfer",
                      String.valueOf(id),
                      expected,
                      null,
                      "transfer " + id + " (" + status + ") has no escrow account"));
            }
            return;
          }
          long actual = rs.getLong("balance");
          if (actual != expected) {
            out.add(
                new ReconDiff(
                    expected == 0 ? DiffType.ESCROW_RESIDUAL : DiffType.ESCROW_MISMATCH,
                    "transfer",
                    String.valueOf(id),
                    expected,
                    actual,
                    "transfer "
                        + id
                        + " ("
                        + status
                        + ") escrow account "
                        + ((Number) escrow).longValue()));
          }
        });
    jdbc.query(
        "SELECT a.id, a.owner_id, a.balance FROM account a WHERE a.owner_type = 'TRF_ESCROW'"
            + " AND a.balance <> 0 AND NOT EXISTS (SELECT 1 FROM transfer t WHERE t.id ="
            + " a.owner_id) ORDER BY a.id",
        rs -> {
          out.add(
              new ReconDiff(
                  DiffType.ORPHAN_ESCROW,
                  "account",
                  String.valueOf(rs.getLong("id")),
                  0L,
                  rs.getLong("balance"),
                  "transfer escrow account "
                      + rs.getLong("id")
                      + " has no transfer "
                      + rs.getLong("owner_id")));
        });
    return out;
  }

  /** 红包中间户:OPEN 应等于剩余金额,终态应为 0;总额 = 剩余 + 已领。 */
  private List<ReconDiff> redPacketEscrows() {
    List<RedPacketFact> facts = packets.list();
    if (facts == null) {
      facts = List.of();
    }
    Map<Long, long[]> escrow = new HashMap<>(); // ownerId -> {accountId, balance}
    jdbc.query(
        "SELECT id, owner_id, balance FROM account WHERE owner_type = 'RP_ESCROW'",
        rs -> {
          escrow.put(rs.getLong("owner_id"), new long[] {rs.getLong("id"), rs.getLong("balance")});
        });
    List<ReconDiff> out = new ArrayList<>();
    Set<Long> known = new HashSet<>();
    for (RedPacketFact f : facts) {
      known.add(f.id());
      if (f.status() == RedPacketStatus.CREATED) {
        continue; // 尚未冻结资金
      }
      String ref = String.valueOf(f.id());
      if (f.totalAmount() != f.remainingAmount() + f.claimedAmount()) {
        out.add(
            new ReconDiff(
                DiffType.PACKET_AMOUNT_MISMATCH,
                "red_packet",
                ref,
                f.totalAmount(),
                f.remainingAmount() + f.claimedAmount(),
                "red packet "
                    + f.id()
                    + " total != remaining("
                    + f.remainingAmount()
                    + ") + claimed("
                    + f.claimedAmount()
                    + ")"));
      }
      boolean open = f.status() == RedPacketStatus.OPEN;
      long expected = open ? f.remainingAmount() : 0L;
      long[] acc = escrow.get(f.id());
      if (acc == null) {
        if (expected != 0) {
          out.add(
              new ReconDiff(
                  DiffType.ESCROW_MISSING,
                  "red_packet",
                  ref,
                  expected,
                  null,
                  "red packet " + f.id() + " (" + f.status() + ") has no escrow account"));
        }
        continue;
      }
      if (acc[1] != expected) {
        out.add(
            new ReconDiff(
                open ? DiffType.ESCROW_MISMATCH : DiffType.ESCROW_RESIDUAL,
                "red_packet",
                ref,
                expected,
                acc[1],
                "red packet " + f.id() + " (" + f.status() + ") escrow account " + acc[0]));
      }
    }
    if (packets.authoritative()) {
      escrow.forEach(
          (packetId, acc) -> {
            if (!known.contains(packetId) && acc[1] != 0) {
              out.add(
                  new ReconDiff(
                      DiffType.ORPHAN_ESCROW,
                      "account",
                      String.valueOf(acc[0]),
                      0L,
                      acc[1],
                      "red packet escrow account " + acc[0] + " has no red packet " + packetId));
            }
          });
    }
    return out;
  }
}
