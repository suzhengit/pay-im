package com.payim.pay.outbox;

import com.fasterxml.jackson.core.JsonProcessingException;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.payim.pay.account.InsertIgnore;
import java.nio.charset.StandardCharsets;
import java.time.Instant;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.stereotype.Repository;

/** outbox 表访问。投递状态迁移全部用 CAS(WHERE 条件),多实例中继器并发安全。 */
@Repository
public class OutboxRepository {
  private static final ObjectMapper JSON = new ObjectMapper();
  private static final int MAX_ERROR = 500;

  private final JdbcTemplate jdbc;
  private final InsertIgnore insertIgnore;

  public OutboxRepository(JdbcTemplate jdbc, InsertIgnore insertIgnore) {
    this.jdbc = jdbc;
    this.insertIgnore = insertIgnore;
  }

  /** 确定性 event_id:同一 dedupKey 永远得到同一 id。 */
  public static String eventIdOf(String dedupKey) {
    return UUID.nameUUIDFromBytes(dedupKey.getBytes(StandardCharsets.UTF_8)).toString();
  }

  /** 写入一条待投递事件;dedupKey 已存在则忽略,返回是否新写入。须在业务事务内调用。 */
  public boolean insert(PayEvent e, Instant now) {
    String eventId = eventIdOf(e.dedupKey());
    Map<String, Object> body = new java.util.LinkedHashMap<>(e.payload());
    body.put("event_id", eventId);
    body.put("event_type", e.eventType());
    body.put("aggregate_version", e.version());
    String json;
    try {
      json = JSON.writeValueAsString(body);
    } catch (JsonProcessingException ex) {
      throw new IllegalArgumentException("bad event payload", ex);
    }
    return insertIgnore.execute(
            "INSERT INTO outbox (event_id, aggregate_type, aggregate_id, aggregate_version, "
                + "event_type, payload, next_attempt_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
            "(event_id)",
            eventId,
            e.aggregateType(),
            e.aggregateId(),
            e.version(),
            e.eventType(),
            json,
            odt(now))
        == 1;
  }

  /** 到期且未被他人持有租约的待投递行 id,按写入顺序。 */
  public List<Long> findDue(Instant now, int limit) {
    return jdbc.queryForList(
        "SELECT id FROM outbox WHERE status = 'PENDING' AND next_attempt_at <= ? "
            + "AND (locked_until IS NULL OR locked_until <= ?) ORDER BY id LIMIT ?",
        Long.class,
        odt(now),
        odt(now),
        limit);
  }

  /** 抢占租约(CAS)。成功返回该行;中继器在租约期内宕机,租约到期后他人可重新抢占。 */
  public java.util.Optional<OutboxRecord> claim(long id, Instant now, Instant leaseUntil) {
    int n =
        jdbc.update(
            "UPDATE outbox SET locked_until = ? WHERE id = ? AND status = 'PENDING' "
                + "AND next_attempt_at <= ? AND (locked_until IS NULL OR locked_until <= ?)",
            odt(leaseUntil),
            id,
            odt(now),
            odt(now));
    if (n != 1) {
      return java.util.Optional.empty();
    }
    return jdbc
        .query(
            "SELECT id, event_id, event_type, aggregate_type, aggregate_id, aggregate_version, "
                + "payload, attempts FROM outbox WHERE id = ?",
            (rs, i) ->
                new OutboxRecord(
                    rs.getLong("id"),
                    rs.getString("event_id"),
                    rs.getString("event_type"),
                    rs.getString("aggregate_type"),
                    rs.getString("aggregate_id"),
                    rs.getLong("aggregate_version"),
                    rs.getString("payload"),
                    rs.getInt("attempts")),
            id)
        .stream()
        .findFirst();
  }

  public void markPublished(long id, Instant now) {
    jdbc.update(
        "UPDATE outbox SET status = 'PUBLISHED', published_at = ?, locked_until = NULL "
            + "WHERE id = ? AND status = 'PENDING'",
        odt(now),
        id);
  }

  /** 记录一次失败并安排下次重试;{@code dead} 为 true 时进入死信状态,不再自动重试。 */
  public void markFailed(long id, int attempts, Instant nextAttempt, boolean dead, String error) {
    String msg = error == null ? "" : error.substring(0, Math.min(error.length(), MAX_ERROR));
    jdbc.update(
        "UPDATE outbox SET attempts = ?, next_attempt_at = ?, locked_until = NULL, last_error = ?, "
            + "status = ? WHERE id = ? AND status = 'PENDING'",
        attempts,
        odt(nextAttempt),
        msg,
        dead ? "DEAD" : "PENDING",
        id);
  }

  public long countByStatus(String status) {
    return jdbc.queryForObject("SELECT COUNT(*) FROM outbox WHERE status = ?", Long.class, status);
  }

  private static OffsetDateTime odt(Instant i) {
    return i.atOffset(ZoneOffset.UTC);
  }
}
