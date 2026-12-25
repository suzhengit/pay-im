package com.payim.pay.redpacket;

import java.time.Instant;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.OptionalLong;

/**
 * 红包持久化抽象,是并发正确性的最终裁判。PostgreSQL 实现直接对应 docs/ledger-schema.sql: 红包行 FOR UPDATE 串行化同一红包、槽位
 * (red_packet_id, claimer_id) 唯一索引、 remaining_* 的 CHECK 约束、状态迁移触发器。本模块不引入 JDBC,测试用 {@link
 * InMemoryRedPacketRepository}。
 */
public interface RedPacketRepository {
  long nextId();

  /** 以 CREATED 状态插入并预分配槽位。idemKey 已存在时返回已有红包且 created=false。 */
  InsertResult insertCreated(
      long id,
      String idemKey,
      long senderId,
      String conversationId,
      RedPacketKind kind,
      long[] amounts,
      Instant expireAt);

  record InsertResult(RedPacketView packet, boolean created) {}

  /** CREATED -> OPEN。 */
  RedPacketView markOpen(long id);

  /** 冻结失败时丢弃 CREATED 订单(SQL 版本由事务回滚实现)。 */
  void discardCreated(long id);

  Optional<RedPacketView> find(long id);

  /**
   * 在红包锁内预占一个槽位。hint 为 Redis 弹出的金额,优先匹配同额空槽,否则取序号最小的空槽;返回值金额以槽位为准。 同一用户重复领取返回首次金额且 duplicate=true。抛
   * NOT_FOUND / NOT_CLAIMABLE / EMPTY。
   */
  Reservation reserveClaim(long id, long userId, long hint, Instant now);

  record Reservation(long amount, boolean duplicate) {}

  /** 撤销预占(记账失败)。数据库实现中领取与记账处于同一事务,失败时整体回滚,所以这里是空操作;内存实现没有事务,需要显式复位。 */
  void revertClaim(long id, long userId);

  /** 原子 OPEN -> EXPIRED 并返回应退回的剩余金额;不满足条件(非 OPEN 或未到期)返回 empty。 */
  OptionalLong expire(long id, Instant now);

  /** EXPIRED -> REFUNDED_FAILED。 */
  void markRefundFailed(long id);

  List<Long> findExpiredOpenIds(Instant now, int limit);

  /** 用于重建 Redis 库存:未领金额与已领 用户 -> 金额。 */
  StockSnapshot stockSnapshot(long id);

  record StockSnapshot(List<Long> unclaimed, Map<Long, Long> claimed) {}

  /** 领取记录,按领取先后(槽位序号)排列。 */
  List<ClaimRecord> claims(long id);

  /**
   * @param claimedAt 领取时间(服务端时钟)
   */
  record ClaimRecord(long userId, long amount, Instant claimedAt) {}
}
