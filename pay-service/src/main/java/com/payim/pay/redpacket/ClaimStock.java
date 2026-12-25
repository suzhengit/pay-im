package com.payim.pay.redpacket;

import java.util.Collection;
import java.util.Map;

/**
 * 抢红包的高速预扣层(Redis 抽象)。只做加速,数据库唯一约束与账本是最终裁判。
 *
 * <p>语义:每个红包一个"份额队列"和一个"已领取者 -> 金额"映射;{@link #tryClaim} 原子地完成 查重 + 弹出份额 + 记录领取者。
 */
public interface ClaimStock {
  enum Status {
    /** 成功预扣一份。 */
    OK,
    /** 该用户已预扣过,amount 为首次金额。 */
    ALREADY,
    /** 份额已发完。 */
    EMPTY,
    /** 库存不存在(未加载或 Redis 丢失),需要从数据库重建。 */
    MISSING
  }

  record Outcome(Status status, long amount) {}

  /** 仅当库存不存在时加载(SETNX 语义,并发重建安全)。claimed 为已领取的 用户 -> 金额。 */
  void loadIfAbsent(long packetId, Collection<Long> unclaimed, Map<Long, Long> claimed);

  Outcome tryClaim(long packetId, long userId);

  /** 撤销一次预扣(数据库拒绝或记账失败时):把份额放回队列并删除领取记录。 */
  void rollback(long packetId, long userId, long amount);

  /** 删除库存(红包结束或过期)。 */
  void remove(long packetId);
}
