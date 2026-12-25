package com.payim.pay.redpacket;

import com.payim.pay.outbox.PayEventPublisher;
import com.payim.pay.outbox.PayEvents;
import java.time.Clock;
import java.time.Duration;
import java.time.Instant;
import java.util.List;
import java.util.OptionalLong;
import java.util.Random;
import java.util.concurrent.ThreadLocalRandom;
import java.util.function.Supplier;

/** 红包引擎:创建(冻结)、领取(Redis 预扣 + 数据库兜底)、过期退回。设计见 docs/redpacket-design.md。 */
public class RedPacketService {
  public record ClaimResult(long amount, boolean firstTime) {}

  /**
   * 事务边界。数据库部署下由 TransactionTemplate 实现:领取的"占槽位 + 记账 + 写 outbox"、创建的"建单 + 冻结 + 标记 OPEN"、 过期的"退回 + 写
   * outbox"各在一个事务内,任一步失败整体回滚。内存实现默认直接执行(没有事务)。
   */
  @FunctionalInterface
  public interface TxRunner {
    TxRunner DIRECT = Supplier::get;

    <T> T run(Supplier<T> work);
  }

  private final RedPacketRepository repo;
  private final LedgerPort ledger;
  private final ClaimStock stock;
  private final Clock clock;
  private final Random random;
  private PayEventPublisher events = PayEventPublisher.NOOP;
  private ClaimAuthorizer authorizer = ClaimAuthorizer.ALLOW_ALL;
  private TxRunner tx = TxRunner.DIRECT;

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

  /**
   * 设置事件发布器(outbox)。生产环境的仓储实现应让"落账 + 写 outbox"处于同一数据库事务;事件按业务键去重,领取重试会补发事件。见 docs/consistency.md。
   */
  public RedPacketService withEventPublisher(PayEventPublisher events) {
    this.events = events;
    return this;
  }

  /** 设置领取资格校验(例如群成员校验)。默认不限制,生产装配必须显式提供。 */
  public RedPacketService withClaimAuthorizer(ClaimAuthorizer authorizer) {
    this.authorizer = java.util.Objects.requireNonNull(authorizer);
    return this;
  }

  /** 设置事务边界。生产装配必须提供,否则 outbox 写入(MANDATORY)会因不在事务内而失败。 */
  public RedPacketService withTransactions(TxRunner tx) {
    this.tx = java.util.Objects.requireNonNull(tx);
    return this;
  }

  private Random rnd() {
    return random != null ? random : ThreadLocalRandom.current();
  }

  /** 创建红包(不绑定会话,仅供引擎层/测试;不能经 HTTP 领取)。 */
  public RedPacketView create(
      String idemKey,
      long senderId,
      RedPacketKind kind,
      long totalAmount,
      int count,
      Duration ttl) {
    return create(idemKey, senderId, null, kind, totalAmount, count, ttl);
  }

  /**
   * 创建红包。totalAmount 为总额(分);FIXED 要求能被 count 整除。同一 idemKey 重复调用返回同一红包,只扣一次款; 同键但内容不同抛
   * IDEMPOTENCY_CONFLICT。数据库部署下"占幂等键 + 冻结资金 + 标记 OPEN"在一个事务内。
   */
  public RedPacketView create(
      String idemKey,
      long senderId,
      String conversationId,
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

    record Created(RedPacketView packet, boolean fresh) {}
    Created c =
        tx.run(
            () -> {
              long id = repo.nextId();
              RedPacketRepository.InsertResult ins =
                  repo.insertCreated(
                      id,
                      idemKey,
                      senderId,
                      conversationId,
                      kind,
                      amounts,
                      clock.instant().plus(ttl));
              if (!ins.created()) { // 幂等重放
                RedPacketView old = ins.packet();
                if (old.senderId() != senderId
                    || old.kind() != kind
                    || old.totalAmount() != totalAmount
                    || old.totalCount() != count
                    || !java.util.Objects.equals(old.conversationId(), conversationId)) {
                  throw new RedPacketException(
                      RedPacketException.Code.IDEMPOTENCY_CONFLICT,
                      "idempotency key reused with different request");
                }
                return new Created(old, false);
              }
              try {
                ledger.freezeToEscrow(id, senderId, totalAmount);
              } catch (RuntimeException e) {
                try {
                  repo.discardCreated(id);
                } catch (RuntimeException suppressed) {
                  e.addSuppressed(suppressed);
                }
                throw e;
              }
              return new Created(repo.markOpen(id), true);
            });
    if (c.fresh()) { // 事务提交后再写 Redis:回滚的红包不会出现在库存里
      stock.loadIfAbsent(c.packet().id(), boxed(amounts), java.util.Map.of());
    }
    return c.packet();
  }

  /** 领取红包。同一用户重复调用返回首次金额(firstTime=false)。 */
  public ClaimResult claim(long packetId, long userId) {
    // 先验资格再碰库存:非成员既不能领到钱,也不会占用/扰动 Redis 里的份额。
    if (!authorizer.mayClaim(packetId, userId)) {
      throw new RedPacketException(
          RedPacketException.Code.FORBIDDEN, "not allowed to claim this red packet");
    }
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
    final long hint = o.amount();
    boolean[] reserved = {false}; // 数据库已占槽位后才失败(记账/写 outbox)
    RedPacketRepository.Reservation res;
    try {
      // 占槽位 + 记账 + 写 outbox 在同一事务内:任何一步失败整体回滚,不会出现"领了没入账"或"入账没事件"。
      res =
          tx.run(
              () -> {
                RedPacketRepository.Reservation r =
                    repo.reserveClaim(packetId, userId, hint, clock.instant());
                reserved[0] = !r.duplicate();
                try {
                  ledger.payFromEscrow(packetId, userId, r.amount()); // 幂等键 rp:claim:{id}:{user}
                } catch (RuntimeException e) {
                  if (!r.duplicate()) {
                    repo.revertClaim(packetId, userId);
                  }
                  throw e;
                }
                // 重复领取也会走到这里:事件按 (packet,user) 去重,借此补发上次可能丢失的事件
                RedPacketView p = repo.find(packetId).orElseThrow();
                Instant now = clock.instant();
                events.publish(
                    PayEvents.redPacketClaimed(
                        packetId, userId, r.amount(), now, p.conversationId()));
                if (p.status() == RedPacketStatus.FINISHED) {
                  events.publish(PayEvents.redPacketFinished(packetId, now, p.conversationId()));
                }
                return r;
              });
    } catch (RuntimeException e) {
      if (fromRedisPop || reserved[0]) {
        stock.rollback(packetId, userId, hint);
      }
      throw e;
    }
    if (fromRedisPop && res.amount() != hint) {
      // Redis 与数据库不一致(以数据库为准):撤销预扣,避免 Redis 再次发出该份额
      stock.rollback(packetId, userId, hint);
    }
    return new ClaimResult(res.amount(), !res.duplicate());
  }

  public java.util.Optional<RedPacketView> find(long packetId) {
    return repo.find(packetId);
  }

  public List<RedPacketRepository.ClaimRecord> claims(long packetId) {
    return repo.claims(packetId);
  }

  /** 过期退回单个红包,幂等。返回退回金额(未到期/已终态返回 0)。 */
  public long expire(long packetId) {
    OptionalLong refund = repo.expire(packetId, clock.instant()); // 仓储内原子 OPEN -> EXPIRED
    if (refund.isEmpty()) {
      return 0;
    }
    stock.remove(packetId);
    RedPacketView p = repo.find(packetId).orElseThrow();
    try {
      // 退回 + 写 outbox 在同一事务内
      tx.run(
          () -> {
            if (refund.getAsLong() > 0) {
              ledger.refundFromEscrow(packetId, p.senderId(), refund.getAsLong());
            }
            events.publish(
                PayEvents.redPacketExpired(
                    packetId,
                    p.senderId(),
                    refund.getAsLong(),
                    clock.instant(),
                    p.conversationId()));
            return null;
          });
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
