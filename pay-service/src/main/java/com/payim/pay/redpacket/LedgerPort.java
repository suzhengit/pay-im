package com.payim.pay.redpacket;

/**
 * 红包模块对账本的依赖。所有方法按业务键幂等(见 docs/ledger-design.md §3): rp:create:{id} / rp:claim:{id}:{user} /
 * rp:refund:{id}。
 */
public interface LedgerPort {
  /** 发送者 -> 红包中间户。余额不足抛 {@link RedPacketException.Code#INSUFFICIENT_FUNDS}。 */
  void freezeToEscrow(long packetId, long senderId, long amount);

  /** 红包中间户 -> 领取者。 */
  void payFromEscrow(long packetId, long claimerId, long amount);

  /** 红包中间户 -> 发送者(过期退回)。 */
  void refundFromEscrow(long packetId, long senderId, long amount);
}
