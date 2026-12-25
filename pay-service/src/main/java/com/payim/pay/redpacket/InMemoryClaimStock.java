package com.payim.pay.redpacket;

import java.util.ArrayDeque;
import java.util.Collection;
import java.util.Deque;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/** {@link ClaimStock} 内存实现,语义与 {@link RedisClaimStock} 的 Lua 脚本一致,用于测试。 */
public class InMemoryClaimStock implements ClaimStock {
  private static final class Stock {
    final Deque<Long> queue = new ArrayDeque<>();
    final Map<Long, Long> claimed = new HashMap<>();
  }

  private final Map<Long, Stock> stocks = new ConcurrentHashMap<>();

  @Override
  public void loadIfAbsent(long packetId, Collection<Long> unclaimed, Map<Long, Long> claimed) {
    stocks.computeIfAbsent(
        packetId,
        id -> {
          Stock s = new Stock();
          s.queue.addAll(unclaimed);
          s.claimed.putAll(claimed);
          return s;
        });
  }

  @Override
  public Outcome tryClaim(long packetId, long userId) {
    Stock s = stocks.get(packetId);
    if (s == null) {
      return new Outcome(Status.MISSING, 0);
    }
    synchronized (s) {
      Long got = s.claimed.get(userId);
      if (got != null) {
        return new Outcome(Status.ALREADY, got);
      }
      Long amount = s.queue.pollFirst();
      if (amount == null) {
        return new Outcome(Status.EMPTY, 0);
      }
      s.claimed.put(userId, amount);
      return new Outcome(Status.OK, amount);
    }
  }

  @Override
  public void rollback(long packetId, long userId, long amount) {
    Stock s = stocks.get(packetId);
    if (s == null) {
      return;
    }
    synchronized (s) {
      Long got = s.claimed.get(userId);
      if (got != null && got == amount) {
        s.claimed.remove(userId);
        s.queue.addLast(amount);
      }
    }
  }

  @Override
  public void remove(long packetId) {
    stocks.remove(packetId);
  }
}
