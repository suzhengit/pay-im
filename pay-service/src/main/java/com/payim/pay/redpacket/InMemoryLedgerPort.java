package com.payim.pay.redpacket;

import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;

/** 内存账本,仅用于测试与本地演示。真实实现应通过 LedgerService 记 RP_CREATE/RP_CLAIM/RP_REFUND 凭证。 */
public class InMemoryLedgerPort implements LedgerPort {
  private final Map<Long, Long> users = new HashMap<>();
  private final Map<Long, Long> escrows = new HashMap<>();
  private final Set<String> keys = new HashSet<>();

  public synchronized void deposit(long userId, long amount) {
    users.merge(userId, amount, Long::sum);
  }

  public synchronized long balance(long userId) {
    return users.getOrDefault(userId, 0L);
  }

  public synchronized long escrowBalance(long packetId) {
    return escrows.getOrDefault(packetId, 0L);
  }

  /** 所有用户余额 + 所有中间户余额。 */
  public synchronized long totalFunds() {
    return users.values().stream().mapToLong(Long::longValue).sum()
        + escrows.values().stream().mapToLong(Long::longValue).sum();
  }

  @Override
  public synchronized void freezeToEscrow(long packetId, long senderId, long amount) {
    if (!keys.add("rp:create:" + packetId)) {
      return;
    }
    if (balance(senderId) < amount) {
      keys.remove("rp:create:" + packetId);
      throw new RedPacketException(
          RedPacketException.Code.INSUFFICIENT_FUNDS, "insufficient balance");
    }
    users.merge(senderId, -amount, Long::sum);
    escrows.merge(packetId, amount, Long::sum);
  }

  @Override
  public synchronized void payFromEscrow(long packetId, long claimerId, long amount) {
    if (!keys.add("rp:claim:" + packetId + ":" + claimerId)) {
      return;
    }
    move(packetId, amount);
    users.merge(claimerId, amount, Long::sum);
  }

  @Override
  public synchronized void refundFromEscrow(long packetId, long senderId, long amount) {
    if (!keys.add("rp:refund:" + packetId)) {
      return;
    }
    move(packetId, amount);
    users.merge(senderId, amount, Long::sum);
  }

  private void move(long packetId, long amount) {
    long bal = escrowBalance(packetId);
    if (bal < amount) { // 对应 account.CHECK(balance >= 0)
      throw new IllegalStateException("escrow would go negative: packet " + packetId);
    }
    escrows.put(packetId, bal - amount);
  }
}
