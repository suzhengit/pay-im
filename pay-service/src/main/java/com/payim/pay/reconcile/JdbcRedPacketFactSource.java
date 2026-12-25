package com.payim.pay.reconcile;

import com.payim.pay.redpacket.RedPacketStatus;
import java.util.List;
import org.springframework.jdbc.core.JdbcTemplate;

/**
 * 读 {@code red_packet} / {@code red_packet_slot} 的红包对账事实(只读)。必须用与对账相同的 JdbcTemplate,这样在对账的只读
 * REPEATABLE_READ 事务内与账本看到同一份快照。已领金额取自槽位表(claimer_id 非空),而不是红包行,所以 "总额 = 剩余 + 已领" 校验能发现红包行被改。
 */
public class JdbcRedPacketFactSource implements RedPacketFactSource {
  private final JdbcTemplate jdbc;

  public JdbcRedPacketFactSource(JdbcTemplate jdbc) {
    this.jdbc = jdbc;
  }

  @Override
  public List<RedPacketFact> list() {
    return jdbc.query(
        "SELECT p.id, p.status, p.total_amount, p.remaining_amount, "
            + "COALESCE(SUM(CASE WHEN s.claimer_id IS NOT NULL THEN s.amount ELSE 0 END), 0) "
            + "AS claimed FROM red_packet p LEFT JOIN red_packet_slot s ON s.red_packet_id = p.id "
            + "GROUP BY p.id, p.status, p.total_amount, p.remaining_amount ORDER BY p.id",
        (rs, n) ->
            new RedPacketFact(
                rs.getLong("id"),
                RedPacketStatus.valueOf(rs.getString("status")),
                rs.getLong("total_amount"),
                rs.getLong("remaining_amount"),
                rs.getLong("claimed")));
  }
}
