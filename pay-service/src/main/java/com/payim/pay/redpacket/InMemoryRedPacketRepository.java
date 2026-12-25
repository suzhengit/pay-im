package com.payim.pay.redpacket;

import java.time.Instant;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.OptionalLong;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicLong;

/** 内存实现:每个红包一把锁,等价于 SELECT ... FOR UPDATE;槽位 claimer 唯一性等价于唯一索引。 */
public class InMemoryRedPacketRepository implements RedPacketRepository {
  private static final class Row {
    final long id;
    final String idemKey;
    final long senderId;
    final String conversationId;
    final RedPacketKind kind;
    final long total;
    final int count;
    final Instant expireAt;
    final long[] slots;
    final Long[] claimers;
    final Instant[] claimedAt;
    long remainingAmount;
    int remainingCount;
    RedPacketStatus status = RedPacketStatus.CREATED;

    Row(
        long id,
        String idemKey,
        long senderId,
        String conversationId,
        RedPacketKind kind,
        long[] amounts,
        Instant exp) {
      this.id = id;
      this.idemKey = idemKey;
      this.senderId = senderId;
      this.conversationId = conversationId;
      this.kind = kind;
      this.slots = amounts.clone();
      this.claimers = new Long[amounts.length];
      this.claimedAt = new Instant[amounts.length];
      this.count = amounts.length;
      long sum = 0;
      for (long a : amounts) {
        if (a < 1) {
          throw new RedPacketException(RedPacketException.Code.INVALID_ARGUMENT, "slot < 1");
        }
        sum += a;
      }
      this.total = sum;
      this.remainingAmount = sum;
      this.remainingCount = count;
      this.expireAt = exp;
    }

    RedPacketView view() {
      return new RedPacketView(
          id,
          idemKey,
          senderId,
          conversationId,
          kind,
          total,
          count,
          remainingAmount,
          remainingCount,
          status,
          expireAt);
    }
  }

  private final AtomicLong seq = new AtomicLong();
  private final Map<Long, Row> rows = new ConcurrentHashMap<>();
  private final Map<String, Long> byKey = new ConcurrentHashMap<>();

  @Override
  public long nextId() {
    return seq.incrementAndGet();
  }

  @Override
  public InsertResult insertCreated(
      long id,
      String idemKey,
      long senderId,
      String conversationId,
      RedPacketKind kind,
      long[] amounts,
      Instant expireAt) {
    Row row = new Row(id, idemKey, senderId, conversationId, kind, amounts, expireAt);
    Long existing = byKey.putIfAbsent(idemKey, id); // 唯一索引 idem_key
    if (existing != null) {
      Row e = rows.get(existing);
      synchronized (e) {
        return new InsertResult(e.view(), false);
      }
    }
    rows.put(id, row);
    return new InsertResult(row.view(), true);
  }

  private Row row(long id) {
    Row r = rows.get(id);
    if (r == null) {
      throw new RedPacketException(
          RedPacketException.Code.NOT_FOUND, "red packet not found: " + id);
    }
    return r;
  }

  @Override
  public RedPacketView markOpen(long id) {
    Row r = row(id);
    synchronized (r) {
      r.status = r.status.transitTo(RedPacketStatus.OPEN);
      return r.view();
    }
  }

  @Override
  public void discardCreated(long id) {
    Row r = rows.get(id);
    if (r != null) {
      synchronized (r) {
        if (r.status == RedPacketStatus.CREATED) {
          rows.remove(id);
          byKey.remove(r.idemKey);
        }
      }
    }
  }

  @Override
  public Optional<RedPacketView> find(long id) {
    Row r = rows.get(id);
    if (r == null) {
      return Optional.empty();
    }
    synchronized (r) {
      return Optional.of(r.view());
    }
  }

  @Override
  public Reservation reserveClaim(long id, long userId, long hint, Instant now) {
    Row r = row(id);
    synchronized (r) {
      for (int i = 0; i < r.count; i++) {
        if (r.claimers[i] != null && r.claimers[i] == userId) {
          return new Reservation(r.slots[i], true);
        }
      }
      if (r.status != RedPacketStatus.OPEN || !r.expireAt.isAfter(now)) {
        if (r.status == RedPacketStatus.FINISHED) {
          throw new RedPacketException(RedPacketException.Code.EMPTY, "red packet is finished");
        }
        throw new RedPacketException(
            RedPacketException.Code.NOT_CLAIMABLE, "red packet not claimable: " + r.status);
      }
      int pick = -1;
      for (int i = 0; i < r.count && pick < 0; i++) {
        if (r.claimers[i] == null && r.slots[i] == hint) {
          pick = i;
        }
      }
      for (int i = 0; i < r.count && pick < 0; i++) {
        if (r.claimers[i] == null) {
          pick = i;
        }
      }
      if (pick < 0 || r.remainingCount == 0) {
        throw new RedPacketException(RedPacketException.Code.EMPTY, "red packet is empty");
      }
      long amount = r.slots[pick];
      if (r.remainingAmount < amount) { // CHECK(remaining_amount >= 0)
        throw new IllegalStateException("over-issue detected on packet " + id);
      }
      r.claimers[pick] = userId;
      r.claimedAt[pick] = now;
      r.remainingAmount -= amount;
      r.remainingCount--;
      if (r.remainingCount == 0) {
        r.status = r.status.transitTo(RedPacketStatus.FINISHED);
      }
      return new Reservation(amount, false);
    }
  }

  @Override
  public void revertClaim(long id, long userId) {
    Row r = row(id);
    synchronized (r) {
      for (int i = 0; i < r.count; i++) {
        if (r.claimers[i] != null && r.claimers[i] == userId) {
          r.claimers[i] = null;
          r.claimedAt[i] = null;
          r.remainingAmount += r.slots[i];
          r.remainingCount++;
          // SQL 版本领取与记账在同一事务,不会出现回退;内存版为演示补偿路径直接复位。
          if (r.status == RedPacketStatus.FINISHED) {
            r.status = RedPacketStatus.OPEN;
          }
          return;
        }
      }
    }
  }

  @Override
  public OptionalLong expire(long id, Instant now) {
    Row r = row(id);
    synchronized (r) {
      if (r.status != RedPacketStatus.OPEN || r.expireAt.isAfter(now)) {
        return OptionalLong.empty();
      }
      r.status = r.status.transitTo(RedPacketStatus.EXPIRED);
      return OptionalLong.of(r.remainingAmount);
    }
  }

  @Override
  public void markRefundFailed(long id) {
    Row r = row(id);
    synchronized (r) {
      r.status = r.status.transitTo(RedPacketStatus.REFUNDED_FAILED);
    }
  }

  @Override
  public List<Long> findExpiredOpenIds(Instant now, int limit) {
    List<Long> ids = new ArrayList<>();
    for (Row r : rows.values()) {
      synchronized (r) {
        if (r.status == RedPacketStatus.OPEN && !r.expireAt.isAfter(now) && ids.size() < limit) {
          ids.add(r.id);
        }
      }
    }
    return ids;
  }

  @Override
  public StockSnapshot stockSnapshot(long id) {
    Row r = row(id);
    synchronized (r) {
      List<Long> un = new ArrayList<>();
      Map<Long, Long> claimed = new HashMap<>();
      for (int i = 0; i < r.count; i++) {
        if (r.claimers[i] == null) {
          un.add(r.slots[i]);
        } else {
          claimed.put(r.claimers[i], r.slots[i]);
        }
      }
      return new StockSnapshot(un, claimed);
    }
  }

  @Override
  public List<ClaimRecord> claims(long id) {
    Row r = row(id);
    synchronized (r) {
      List<ClaimRecord> out = new ArrayList<>();
      for (int i = 0; i < r.count; i++) {
        if (r.claimers[i] != null) {
          out.add(new ClaimRecord(r.claimers[i], r.slots[i], r.claimedAt[i]));
        }
      }
      return out;
    }
  }

  /** 测试用:每个领取者 -> 金额。 */
  public Map<Long, Long> claimedAmounts(long id) {
    return stockSnapshot(id).claimed();
  }
}
