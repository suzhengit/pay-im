package com.payim.pay.redpacket;

import java.time.Clock;
import java.time.Duration;
import java.util.List;
import java.util.OptionalLong;
import java.util.Random;
import java.util.concurrent.ThreadLocalRandom;

/** 红包引擎:创建(冻结)、领取(Redis 预扣 + 数据库兜底)、过期退回。设计见 docs/redpacket-design.md。 */
public class RedPacketService {
  public record ClaimResult(long amount, boolean firstTime) {}

  private final RedPacketRepository repo;
  private final LedgerPort ledger;
  private final ClaimStock stock;
  private final Clock clock;
  private final Random random;

  public RedPacketService(
      RedPacketRepository repo, LedgerPort ledger, ClaimStock stock, Clock clock, Random random) {
    this.repo = repo;
    this.ledger = ledger;
    this.stock = stock;
    this.clock = clock;
    this.random = random;
  }

  public RedPacketService(
      RedPacketRepository repo, LedgerPort ledger, ClaimStock stock, Clock clock) {
    this(repo, ledger, stock, clock, null);
  }

  private Random rnd() {
    return random != null ? random : ThreadLocalRandom.current();
  }

  /** 创建红包。totalAmount 为总额(分);FIXED 要求能被 count 整除。同一 idemKey 重复调用返回同一红包,只扣一次款。 */
  public RedPacketView create(
      String idemKey,
      long senderId,
      RedPacketKind kind,
      long totalAmount,
      int count,
      Duration ttl) {
    if (idemKey == null || idemKey.isBlank() || ttl == null || ttl.isNegative() || ttl.isZero()) {
      throw new RedPacketException(RedPacketException.Code.INVALID_ARGUMENT, "bad idemKey/ttl");
    }
    long[] amounts =
        kind == RedPacketKind.RANDOM
            ? AmountSplitter.splitRandom(totalAmount, count, rnd())
            : AmountSplitter.splitFixed(totalAmount, count);

    long id = repo.nextId();
    RedPacketRepository.InsertResult ins =
        repo.insertCreated(id, idemKey, senderId, kind, amounts, clock.instant().plus(ttl));
    if (!ins.created()) {
      return ins.packet(); // 幂等重放
    }
    try {
      ledger.freezeToEscrow(id, senderId, totalAmount);
    } catch (RuntimeException e) {
      repo.discardCreated(id);
      throw e;
    }
    RedPacketView opened = repo.markOpen(id);
    stock.loadIfAbsent(id, boxed(amounts), java.util.Map.of());
    return opened;
  }

  /** 领取红包。同一用户重复调用返回首次金额(firstTime=false)。 */
  public ClaimResult claim(long packetId, long userId) {
    ClaimStock.Outcome o = stock.tryClaim(packetId, userId);
    if (o.status() == ClaimStock.Status.MISSING) { // Redis 丢失或过期:以数据库重建后重试一次
      rebuildStock(packetId);
      o = stock.tryClaim(packetId, userId);
      if (o.status() == ClaimStock.Status.MISSING) {
        throw new RedPacketException(RedPacketException.Code.NOT_CLAIMABLE, "stock unavailable");
      }
    }
    if (o.status() == ClaimStock.Status.EMPTY) {
      throw new RedPacketException(RedPacketException.Code.EMPTY, "red packet is empty");
    }
    // OK / ALREADY 都过数据库:ALREADY 通常是重试,数据库按唯一键幂等返回。
    boolean fromRedisPop = o.status() == ClaimStock.Status.OK;
    RedPacketRepository.Reservation res;
    try {
      res = repo.reserveClaim(packetId, userId, o.amount(), clock.instant());
    } catch (RuntimeException e) {
      if (fromRedisPop) {
        stock.rollback(packetId, userId, o.amount());
      }
      throw e;
    }
    if (fromRedisPop && res.amount() != o.amount()) {
      // Redis 与数据库不一致(以数据库为准):撤销预扣,避免 Redis 再次发出该份额
      stock.rollback(packetId, userId, o.amount());
    }
    try {
      ledger.payFromEscrow(packetId, userId, res.amount()); // 幂等键 rp:claim:{id}:{user}
    } catch (RuntimeException e) {
      if (!res.duplicate()) {
        repo.revertClaim(packetId, userId);
        stock.rollback(packetId, userId, o.amount());
      }
      throw e;
    }
    return new ClaimResult(res.amount(), !res.duplicate());
  }

  /** 过期退回单个红包,幂等。返回退回金额(未到期/已终态返回 0)。 */
  public long expire(long packetId) {
    OptionalLong refund = repo.expire(packetId, clock.instant());
    if (refund.isEmpty()) {
      return 0;
    }
    stock.remove(packetId);
    RedPacketView p = repo.find(packetId).orElseThrow();
    try {
      if (refund.getAsLong() > 0) {
        ledger.refundFromEscrow(packetId, p.senderId(), refund.getAsLong());
      }
    } catch (RuntimeException e) {
      repo.markRefundFailed(packetId); // 人工处理
      throw e;
    }
    return refund.getAsLong();
  }

  /** 扫描并退回所有到期红包,供定时任务调用。返回处理个数。 */
  public int expireDue(int batchSize) {
    List<Long> ids = repo.findExpiredOpenIds(clock.instant(), batchSize);
    int n = 0;
    for (long id : ids) {
      try {
        expire(id);
        n++;
      } catch (RuntimeException ignored) {
        // 单个失败不影响其他红包;失败的已标记 REFUNDED_FAILED
      }
    }
    return n;
  }

  private void rebuildStock(long packetId) {
    RedPacketView p =
        repo.find(packetId)
            .orElseThrow(
                () ->
                    new RedPacketException(
                        RedPacketException.Code.NOT_FOUND, "red packet not found: " + packetId));
    if (p.status() != RedPacketStatus.OPEN) {
      throw new RedPacketException(
          RedPacketException.Code.NOT_CLAIMABLE, "red packet not claimable: " + p.status());
    }
    RedPacketRepository.StockSnapshot s = repo.stockSnapshot(packetId);
    stock.loadIfAbsent(packetId, s.unclaimed(), s.claimed());
  }

  private static List<Long> boxed(long[] a) {
    return java.util.Arrays.stream(a).boxed().toList();
  }
}
