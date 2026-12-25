package com.payim.pay.redpacket;

import com.payim.pay.account.InsertIgnore;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.time.Instant;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.OptionalLong;
import org.springframework.dao.DuplicateKeyException;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.transaction.PlatformTransactionManager;
import org.springframework.transaction.support.TransactionTemplate;

/**
 * 红包的 JDBC 实现(表见 {@code V10__red_packet.sql},对应 docs/ledger-schema.sql §4)。并发正确性的来源:
 *
 * <ul>
 *   <li>同一红包的领取、过期、撤销都先 {@code SELECT ... FOR UPDATE} 红包行,串行化;不同红包互不阻塞。
 *   <li>槽位 {@code (red_packet_id, claimer_id)} 唯一约束:即使绕过行锁也不会让同一用户领两次。
 *   <li>{@code rp_remaining_ok} CHECK:剩余金额/份数不会为负,不会超发。
 *   <li>每个方法自带 {@code REQUIRED} 事务:在调用方事务内时加入其中(领取与记账同一事务),单独调用时自成事务。
 * </ul>
 */
public class JdbcRedPacketRepository implements RedPacketRepository {
  private final JdbcTemplate jdbc;
  private final TransactionTemplate tx;
  private final InsertIgnore insertIgnore;

  public JdbcRedPacketRepository(
      JdbcTemplate jdbc, PlatformTransactionManager tm, InsertIgnore insertIgnore) {
    this.jdbc = jdbc;
    this.insertIgnore = insertIgnore;
    this.tx = new TransactionTemplate(tm);
  }

  private static final String COLS =
      "id, idem_key, sender_id, conversation_id, kind, total_amount, total_count, "
          + "remaining_amount, remaining_count, status, expire_at";

  private static RedPacketView map(ResultSet rs) throws SQLException {
    long conv = rs.getLong("conversation_id");
    Long convId = rs.wasNull() ? null : conv;
    return new RedPacketView(
        rs.getLong("id"),
        rs.getString("idem_key"),
        rs.getLong("sender_id"),
        convId,
        RedPacketKind.valueOf(rs.getString("kind")),
        rs.getLong("total_amount"),
        rs.getInt("total_count"),
        rs.getLong("remaining_amount"),
        rs.getInt("remaining_count"),
        RedPacketStatus.valueOf(rs.getString("status")),
        rs.getObject("expire_at", OffsetDateTime.class).toInstant());
  }

  private static OffsetDateTime odt(Instant i) {
    return i.atOffset(ZoneOffset.UTC);
  }

  @Override
  public long nextId() {
    return jdbc.queryForObject("SELECT nextval('red_packet_id_seq')", Long.class);
  }

  @Override
  public InsertResult insertCreated(
      long id,
      String idemKey,
      long senderId,
      Long conversationId,
      RedPacketKind kind,
      long[] amounts,
      Instant expireAt) {
    long total = 0;
    for (long a : amounts) {
      if (a < 1) {
        throw new RedPacketException(RedPacketException.Code.INVALID_ARGUMENT, "slot < 1");
      }
      total = Math.addExact(total, a);
    }
    final long sum = total;
    return tx.execute(
        st -> {
          Optional<RedPacketView> existing = findByIdemKey(idemKey);
          if (existing.isPresent()) {
            return new InsertResult(existing.get(), false);
          }
          // PostgreSQL 用 ON CONFLICT DO NOTHING(并发同键会等对方提交,事务不会 aborted);H2 捕获唯一约束异常
          int inserted =
              insertIgnore.execute(
                  "INSERT INTO red_packet (id, idem_key, sender_id, conversation_id, kind, "
                      + "total_amount, total_count, remaining_amount, remaining_count, status, "
                      + "expire_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'CREATED', ?)",
                  "(idem_key)",
                  id,
                  idemKey,
                  senderId,
                  conversationId,
                  kind.name(),
                  sum,
                  amounts.length,
                  sum,
                  amounts.length,
                  odt(expireAt));
          if (inserted == 0) { // 并发同键:唯一约束 red_packet_idem_uk 兜底,返回对方已提交的红包
            return new InsertResult(
                findByIdemKey(idemKey)
                    .orElseThrow(() -> new IllegalStateException("idem key vanished: " + idemKey)),
                false);
          }
          jdbc.batchUpdate(
              "INSERT INTO red_packet_slot (red_packet_id, seq, amount) VALUES (?, ?, ?)",
              slotArgs(id, amounts));
          return new InsertResult(find(id).orElseThrow(), true);
        });
  }

  private static List<Object[]> slotArgs(long id, long[] amounts) {
    List<Object[]> rows = new ArrayList<>();
    for (int i = 0; i < amounts.length; i++) {
      rows.add(new Object[] {id, i + 1, amounts[i]});
    }
    return rows;
  }

  private Optional<RedPacketView> findByIdemKey(String idemKey) {
    return jdbc
        .query(
            "SELECT " + COLS + " FROM red_packet WHERE idem_key = ?", (rs, n) -> map(rs), idemKey)
        .stream()
        .findFirst();
  }

  @Override
  public RedPacketView markOpen(long id) {
    return tx.execute(
        st -> {
          RedPacketView r = lock(id);
          r.status().transitTo(RedPacketStatus.OPEN);
          jdbc.update(
              "UPDATE red_packet SET status = 'OPEN', updated_at = CURRENT_TIMESTAMP, "
                  + "escrow_account = (SELECT a.id FROM account a WHERE a.owner_type = 'RP_ESCROW' "
                  + "AND a.owner_id = ?) WHERE id = ?",
              id,
              id);
          return find(id).orElseThrow();
        });
  }

  @Override
  public void discardCreated(long id) {
    tx.executeWithoutResult(
        st -> {
          Optional<RedPacketView> r = find(id);
          if (r.isPresent() && r.get().status() == RedPacketStatus.CREATED) {
            jdbc.update("DELETE FROM red_packet_slot WHERE red_packet_id = ?", id);
            jdbc.update("DELETE FROM red_packet WHERE id = ? AND status = 'CREATED'", id);
          }
        });
  }

  @Override
  public Optional<RedPacketView> find(long id) {
    return jdbc
        .query("SELECT " + COLS + " FROM red_packet WHERE id = ?", (rs, n) -> map(rs), id)
        .stream()
        .findFirst();
  }

  /** SELECT ... FOR UPDATE:持有行锁直到事务结束。 */
  private RedPacketView lock(long id) {
    return jdbc
        .query(
            "SELECT " + COLS + " FROM red_packet WHERE id = ? FOR UPDATE", (rs, n) -> map(rs), id)
        .stream()
        .findFirst()
        .orElseThrow(
            () ->
                new RedPacketException(
                    RedPacketException.Code.NOT_FOUND, "red packet not found: " + id));
  }

  @Override
  public Reservation reserveClaim(long id, long userId, long hint, Instant now) {
    return tx.execute(
        st -> {
          RedPacketView r = lock(id);
          List<Long> mine =
              jdbc.queryForList(
                  "SELECT amount FROM red_packet_slot WHERE red_packet_id = ? AND claimer_id = ?",
                  Long.class,
                  id,
                  userId);
          if (!mine.isEmpty()) {
            return new Reservation(mine.get(0), true);
          }
          if (r.status() != RedPacketStatus.OPEN || !r.expireAt().isAfter(now)) {
            if (r.status() == RedPacketStatus.FINISHED) {
              throw new RedPacketException(RedPacketException.Code.EMPTY, "red packet is finished");
            }
            throw new RedPacketException(
                RedPacketException.Code.NOT_CLAIMABLE, "red packet not claimable: " + r.status());
          }
          List<long[]> free =
              jdbc.query(
                  "SELECT seq, amount FROM red_packet_slot WHERE red_packet_id = ? "
                      + "AND claimer_id IS NULL ORDER BY seq",
                  (rs, n) -> new long[] {rs.getLong("seq"), rs.getLong("amount")},
                  id);
          if (free.isEmpty() || r.remainingCount() == 0) {
            throw new RedPacketException(RedPacketException.Code.EMPTY, "red packet is empty");
          }
          long[] pick = free.get(0);
          for (long[] s : free) {
            if (s[1] == hint) {
              pick = s;
              break;
            }
          }
          int n;
          try {
            n =
                jdbc.update(
                    "UPDATE red_packet_slot SET claimer_id = ?, claimed_at = ? "
                        + "WHERE red_packet_id = ? AND seq = ? AND claimer_id IS NULL",
                    userId,
                    odt(now),
                    id,
                    pick[0]);
          } catch (DuplicateKeyException e) {
            // rp_slot_claimer_uk:同一用户已占有槽位(行锁下不应发生,约束兜底),按重复领取处理
            return new Reservation(
                jdbc.queryForObject(
                    "SELECT amount FROM red_packet_slot WHERE red_packet_id = ? AND claimer_id = ?",
                    Long.class,
                    id,
                    userId),
                true);
          }
          if (n != 1) {
            throw new IllegalStateException("slot taken concurrently: " + id + "/" + pick[0]);
          }
          long amount = pick[1];
          RedPacketStatus next =
              r.remainingCount() - 1 == 0
                  ? r.status().transitTo(RedPacketStatus.FINISHED)
                  : r.status();
          // CHECK rp_remaining_ok 在这里兜底:remaining 不会为负
          jdbc.update(
              "UPDATE red_packet SET remaining_amount = remaining_amount - ?, "
                  + "remaining_count = remaining_count - 1, status = ?, "
                  + "updated_at = CURRENT_TIMESTAMP WHERE id = ?",
              amount,
              next.name(),
              id);
          return new Reservation(amount, false);
        });
  }

  @Override
  public void revertClaim(long id, long userId) {
    // 领取与记账在同一事务内(RedPacketService.TxRunner),记账失败时整个事务回滚,占用的槽位随之释放。
    // 这里不做任何事:单独撤销已提交的领取会让 FINISHED -> OPEN,而状态机不允许。
  }

  @Override
  public OptionalLong expire(long id, Instant now) {
    return tx.execute(
        st -> {
          RedPacketView r = lock(id);
          if (r.status() != RedPacketStatus.OPEN || r.expireAt().isAfter(now)) {
            return OptionalLong.empty();
          }
          r.status().transitTo(RedPacketStatus.EXPIRED);
          // remaining_* 保留为"应退回金额"(对账依赖:总额 = 剩余 + 已领)
          jdbc.update(
              "UPDATE red_packet SET status = 'EXPIRED', updated_at = CURRENT_TIMESTAMP "
                  + "WHERE id = ?",
              id);
          return OptionalLong.of(r.remainingAmount());
        });
  }

  @Override
  public void markRefundFailed(long id) {
    tx.executeWithoutResult(
        st -> {
          RedPacketView r = lock(id);
          r.status().transitTo(RedPacketStatus.REFUNDED_FAILED);
          jdbc.update(
              "UPDATE red_packet SET status = 'REFUNDED_FAILED', updated_at = CURRENT_TIMESTAMP "
                  + "WHERE id = ?",
              id);
        });
  }

  @Override
  public List<Long> findExpiredOpenIds(Instant now, int limit) {
    return jdbc.queryForList(
        "SELECT id FROM red_packet WHERE status = 'OPEN' AND expire_at <= ? ORDER BY expire_at, id "
            + "LIMIT ?",
        Long.class,
        odt(now),
        limit);
  }

  @Override
  public StockSnapshot stockSnapshot(long id) {
    if (find(id).isEmpty()) {
      throw new RedPacketException(
          RedPacketException.Code.NOT_FOUND, "red packet not found: " + id);
    }
    List<Long> unclaimed = new ArrayList<>();
    Map<Long, Long> claimed = new HashMap<>();
    jdbc.query(
        "SELECT amount, claimer_id FROM red_packet_slot WHERE red_packet_id = ? ORDER BY seq",
        rs -> {
          long who = rs.getLong("claimer_id");
          if (rs.wasNull()) {
            unclaimed.add(rs.getLong("amount"));
          } else {
            claimed.put(who, rs.getLong("amount"));
          }
        },
        id);
    return new StockSnapshot(unclaimed, claimed);
  }

  @Override
  public List<ClaimRecord> claims(long id) {
    return jdbc.query(
        "SELECT claimer_id, amount, claimed_at FROM red_packet_slot "
            + "WHERE red_packet_id = ? AND claimer_id IS NOT NULL ORDER BY claimed_at, seq",
        (rs, n) ->
            new ClaimRecord(
                rs.getLong("claimer_id"),
                rs.getLong("amount"),
                rs.getObject("claimed_at", OffsetDateTime.class).toInstant()),
        id);
  }
}
