package com.payim.pay.redpacket;

import static com.payim.pay.account.TestSupport.newUser;
import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import com.payim.pay.account.InsertIgnore;
import java.time.Instant;
import java.util.List;
import java.util.UUID;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.dao.DataIntegrityViolationException;
import org.springframework.dao.DuplicateKeyException;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.transaction.PlatformTransactionManager;

/** JDBC 仓储契约与数据库兜底约束(与 InMemoryRedPacketRepository 的语义一致)。 */
@SpringBootTest
class JdbcRedPacketRepositoryTest {
  @Autowired JdbcTemplate jdbc;
  @Autowired PlatformTransactionManager tm;
  @Autowired InsertIgnore insertIgnore;

  Instant now = Instant.parse("2026-12-25T00:00:00Z");

  JdbcRedPacketRepository repo() {
    return new JdbcRedPacketRepository(jdbc, tm, insertIgnore);
  }

  RedPacketView open(JdbcRedPacketRepository r, long... amounts) {
    long id = r.nextId();
    r.insertCreated(
        id,
        "k" + UUID.randomUUID(),
        newUser(),
        "g:9",
        RedPacketKind.RANDOM,
        amounts,
        now.plusSeconds(3600));
    return r.markOpen(id);
  }

  @Test
  void insertIsIdempotentByKeyAndPersistsSlots() {
    var r = repo();
    long id = r.nextId();
    String key = "k" + UUID.randomUUID();
    var first = r.insertCreated(id, key, 5, "g:9", RedPacketKind.FIXED, new long[] {10, 10}, now);
    assertThat(first.created()).isTrue();
    assertThat(first.packet().totalAmount()).isEqualTo(20);
    assertThat(first.packet().conversationId()).isEqualTo("g:9");
    var second =
        r.insertCreated(r.nextId(), key, 5, "g:9", RedPacketKind.FIXED, new long[] {10, 10}, now);
    assertThat(second.created()).isFalse();
    assertThat(second.packet().id()).isEqualTo(id);
    assertThat(r.stockSnapshot(id).unclaimed()).containsExactly(10L, 10L);
  }

  @Test
  void reserveClaimPrefersHintedSlotAndIsIdempotentPerUser() {
    var r = repo();
    RedPacketView p = open(r, 5, 7, 9);
    var res = r.reserveClaim(p.id(), 11, 9, now);
    assertThat(res.amount()).isEqualTo(9); // 优先匹配 Redis 弹出的同额槽位
    assertThat(res.duplicate()).isFalse();
    var again = r.reserveClaim(p.id(), 11, 5, now);
    assertThat(again.duplicate()).isTrue();
    assertThat(again.amount()).isEqualTo(9);
    var fallback = r.reserveClaim(p.id(), 12, 999, now.plusSeconds(1)); // 没有同额槽位时取序号最小的空槽
    assertThat(fallback.amount()).isEqualTo(5);
    RedPacketView v = r.find(p.id()).orElseThrow();
    assertThat(v.remainingAmount()).isEqualTo(7);
    assertThat(v.remainingCount()).isEqualTo(1);
    assertThat(r.claims(p.id()))
        .extracting(RedPacketRepository.ClaimRecord::userId)
        .containsExactly(11L, 12L);
    r.reserveClaim(p.id(), 13, 7, now.plusSeconds(2));
    assertThat(r.find(p.id()).orElseThrow().status()).isEqualTo(RedPacketStatus.FINISHED);
    assertThatThrownBy(() -> r.reserveClaim(p.id(), 14, 1, now))
        .isInstanceOfSatisfying(
            RedPacketException.class,
            e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.EMPTY));
  }

  @Test
  void expiredOrNonOpenPacketIsNotClaimable() {
    var r = repo();
    RedPacketView p = open(r, 5, 5);
    assertThatThrownBy(() -> r.reserveClaim(p.id(), 1, 5, now.plusSeconds(3601)))
        .isInstanceOfSatisfying(
            RedPacketException.class,
            e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.NOT_CLAIMABLE));
    assertThat(r.expire(p.id(), now).isEmpty()).isTrue(); // 未到期
    assertThat(r.findExpiredOpenIds(now.plusSeconds(3601), 10)).contains(p.id());
    assertThat(r.expire(p.id(), now.plusSeconds(3601)).getAsLong()).isEqualTo(10);
    assertThat(r.expire(p.id(), now.plusSeconds(3601)).isEmpty()).isTrue(); // 幂等
    assertThatThrownBy(() -> r.reserveClaim(p.id(), 1, 5, now))
        .isInstanceOfSatisfying(
            RedPacketException.class,
            e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.NOT_CLAIMABLE));
    r.markRefundFailed(p.id());
    assertThat(r.find(p.id()).orElseThrow().status()).isEqualTo(RedPacketStatus.REFUNDED_FAILED);
    assertThatThrownBy(() -> r.markRefundFailed(p.id()))
        .isInstanceOfSatisfying(
            RedPacketException.class,
            e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.ILLEGAL_TRANSITION));
  }

  @Test
  void notFoundIsReported() {
    var r = repo();
    assertThat(r.find(-1)).isEmpty();
    assertThatThrownBy(() -> r.reserveClaim(-1, 1, 1, now))
        .isInstanceOfSatisfying(
            RedPacketException.class,
            e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.NOT_FOUND));
  }

  @Test
  void databaseRejectsSecondSlotForTheSameClaimerEvenBypassingTheService() {
    var r = repo();
    RedPacketView p = open(r, 5, 5);
    jdbc.update(
        "UPDATE red_packet_slot SET claimer_id = 77, claimed_at = CURRENT_TIMESTAMP "
            + "WHERE red_packet_id = ? AND seq = 1",
        p.id());
    assertThatThrownBy(
            () ->
                jdbc.update(
                    "UPDATE red_packet_slot SET claimer_id = 77, claimed_at = CURRENT_TIMESTAMP "
                        + "WHERE red_packet_id = ? AND seq = 2",
                    p.id()))
        .isInstanceOf(DuplicateKeyException.class);
    // 同一用户可以领不同的红包
    RedPacketView q = open(r, 5);
    jdbc.update(
        "UPDATE red_packet_slot SET claimer_id = 77, claimed_at = CURRENT_TIMESTAMP "
            + "WHERE red_packet_id = ? AND seq = 1",
        q.id());
  }

  @Test
  void databaseChecksRejectOverIssueAndBadShapes() {
    var r = repo();
    RedPacketView p = open(r, 5, 5);
    // 剩余金额不能为负 / 不能超过总额 / 份数与金额必须一致
    assertThatThrownBy(
            () -> jdbc.update("UPDATE red_packet SET remaining_amount = -1 WHERE id = ?", p.id()))
        .isInstanceOf(DataIntegrityViolationException.class);
    assertThatThrownBy(
            () -> jdbc.update("UPDATE red_packet SET remaining_count = 0 WHERE id = ?", p.id()))
        .isInstanceOf(DataIntegrityViolationException.class);
    assertThatThrownBy(
            () -> jdbc.update("UPDATE red_packet SET remaining_amount = 11 WHERE id = ?", p.id()))
        .isInstanceOf(DataIntegrityViolationException.class);
    // H2 由 CHECK 拒绝(完整性异常);PostgreSQL 上状态机触发器先于 CHECK 触发(P0001),同样拒绝
    assertThatThrownBy(
            () -> jdbc.update("UPDATE red_packet SET status = 'BOGUS' WHERE id = ?", p.id()))
        .isInstanceOf(org.springframework.dao.DataAccessException.class);
    assertThatThrownBy(
            () ->
                jdbc.update(
                    "INSERT INTO red_packet_slot (red_packet_id, seq, amount) VALUES (?, 99, 0)",
                    p.id()))
        .isInstanceOf(DataIntegrityViolationException.class);
    assertThatThrownBy(
            () ->
                r.insertCreated(
                    r.nextId(),
                    "z" + UUID.randomUUID(),
                    1,
                    "g:1",
                    RedPacketKind.FIXED,
                    new long[] {5, 0},
                    now))
        .isInstanceOf(RedPacketException.class);
    assertThat(List.of(r.find(p.id()).orElseThrow().remainingAmount())).containsExactly(10L);
  }
}
