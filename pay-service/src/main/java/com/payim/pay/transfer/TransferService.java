package com.payim.pay.transfer;

import com.payim.pay.account.AccountType;
import com.payim.pay.account.IdempotencyConflictException;
import com.payim.pay.account.InsertIgnore;
import com.payim.pay.account.InvalidAmountException;
import com.payim.pay.account.LedgerEntry;
import com.payim.pay.account.LedgerService;
import com.payim.pay.account.PostingRequest;
import com.payim.pay.outbox.PayEventPublisher;
import com.payim.pay.outbox.PayEvents;
import java.time.Clock;
import java.time.Duration;
import java.time.Instant;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.ArrayList;
import java.util.List;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.beans.factory.annotation.Value;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.stereotype.Service;
import org.springframework.transaction.PlatformTransactionManager;
import org.springframework.transaction.annotation.Transactional;
import org.springframework.transaction.support.TransactionTemplate;

/**
 * 用户间转账,状态机见 docs/ledger-design.md 5.2。
 *
 * <ul>
 *   <li>create:发送者 -(amount+fee)-> 转账中间户(amount) + 手续费户(fee),状态 PENDING_CONFIRM
 *   <li>confirm:中间户 -> 收款人,COMPLETED
 *   <li>refund:中间户 -> 发送者,REFUNDED(手续费不退)
 * </ul>
 *
 * 终态迁移用 {@code UPDATE ... WHERE status = 'PENDING_CONFIRM'} 做 CAS,confirm 与 refund 互斥,只会成功一个。
 */
@Service
public class TransferService {

  private final JdbcTemplate jdbc;
  private final LedgerService ledger;
  private final Clock clock;
  private final long feeBps;
  private final Duration expireAfter;
  private final InsertIgnore insertIgnore;
  private PayEventPublisher events = PayEventPublisher.NOOP;
  private TransactionTemplate tx;

  public TransferService(
      JdbcTemplate jdbc,
      InsertIgnore insertIgnore,
      LedgerService ledger,
      Clock clock,
      @Value("${payim.transfer.fee-bps:0}") long feeBps,
      @Value("${payim.transfer.expire-hours:24}") long expireHours) {
    this.jdbc = jdbc;
    this.insertIgnore = insertIgnore;
    this.ledger = ledger;
    this.clock = clock;
    if (feeBps < 0 || feeBps > 10_000) {
      // 配置错误(负费率会让分录不平或反向补贴)在启动时失败,而不是运行时记错账。
      throw new IllegalArgumentException("payim.transfer.fee-bps must be in [0, 10000]");
    }
    this.feeBps = feeBps;
    this.expireAfter = Duration.ofHours(expireHours);
  }

  /** 事件发布器(outbox)。在资金事务内调用,见 docs/consistency.md。 */
  @Autowired(required = false)
  public void setEventPublisher(PayEventPublisher events) {
    this.events = events;
  }

  /** 用于 {@link #refundExpired} 的逐笔事务(类内自调用不会触发 @Transactional 代理)。 */
  @Autowired(required = false)
  public void setTransactionManager(PlatformTransactionManager tm) {
    this.tx = new TransactionTemplate(tm);
  }

  @Transactional
  public Transfer create(long fromUser, long toUser, String clientKey, long amount) {
    if (amount <= 0) {
      throw new InvalidAmountException("amount must be positive: " + amount);
    }
    if (fromUser == toUser) {
      throw new TransferException("INVALID_REQUEST", "cannot transfer to self");
    }
    if (clientKey == null || clientKey.isBlank() || clientKey.length() > 150) {
      throw new IdempotencyConflictException("invalid idempotency key");
    }
    long fee;
    long total;
    try {
      fee = Math.multiplyExact(amount, feeBps) / 10_000;
      total = Math.addExact(amount, fee);
    } catch (ArithmeticException e) {
      throw new InvalidAmountException("amount overflow");
    }
    String idem = "u" + fromUser + ":" + clientKey;
    int inserted =
        insertIgnore.execute(
            "INSERT INTO transfer (idem_key, from_user, to_user, amount, fee, expire_at) "
                + "VALUES (?, ?, ?, ?, ?, ?)",
            "(idem_key)",
            idem,
            fromUser,
            toUser,
            amount,
            fee,
            odt(clock.instant().plus(expireAfter)));
    long id = jdbc.queryForObject("SELECT id FROM transfer WHERE idem_key = ?", Long.class, idem);
    Transfer t = get(id);
    if (inserted == 0) {
      if (t.fromUser() != fromUser || t.toUser() != toUser || t.amount() != amount) {
        throw new IdempotencyConflictException("idempotency key reused with different request");
      }
      return t;
    }

    long escrow = ledger.ensureAccount(AccountType.TRF_ESCROW, id);
    long fromAcc = ledger.ensureUserAccount(fromUser);
    ledger.ensureUserAccount(toUser);
    List<LedgerEntry> entries = new ArrayList<>();
    entries.add(LedgerEntry.debit(fromAcc, total));
    entries.add(LedgerEntry.credit(escrow, amount));
    if (fee > 0) {
      entries.add(LedgerEntry.credit(ledger.feeAccountId(), fee));
    }
    ledger.post(new PostingRequest("trf:create:" + id, "TRF_CREATE", id, entries));
    cas(id, TransferStatus.INIT, TransferStatus.PENDING_CONFIRM, null, escrow);
    return get(id);
  }

  /** 收款人确认收款。重复确认返回已完成的转账。 */
  @Transactional
  public Transfer confirm(long transferId, long userId) {
    Transfer t = get(transferId);
    if (t.toUser() != userId) {
      throw new TransferException("FORBIDDEN", "not the payee");
    }
    if (t.status() == TransferStatus.COMPLETED) {
      return t;
    }
    if (t.status() != TransferStatus.PENDING_CONFIRM) {
      throw new TransferException("INVALID_STATE", "transfer not confirmable: " + t.status());
    }
    if (!t.expireAt().isAfter(clock.instant())) {
      throw new TransferException("INVALID_STATE", "transfer expired");
    }
    if (!cas(transferId, TransferStatus.PENDING_CONFIRM, TransferStatus.COMPLETED, null, null)) {
      Transfer now = get(transferId);
      if (now.status() == TransferStatus.COMPLETED) {
        return now;
      }
      throw new TransferException("INVALID_STATE", "transfer not confirmable: " + now.status());
    }
    long escrow = escrowOf(transferId);
    long toAcc = ledger.ensureUserAccount(t.toUser());
    ledger.transfer(
        "trf:confirm:" + transferId, "TRF_CONFIRM", transferId, escrow, toAcc, t.amount());
    Transfer done = get(transferId);
    events.publish(PayEvents.transferCompleted(done, clock.instant()));
    return done;
  }

  /** 退回给发送者。REJECTED 仅收款人,CANCELLED 仅发送者,EXPIRED 为系统调用(userId 忽略)且要求已过期。 */
  @Transactional
  public Transfer refund(long transferId, long userId, RefundReason reason) {
    Transfer t = get(transferId);
    switch (reason) {
      case REJECTED -> {
        if (t.toUser() != userId) {
          throw new TransferException("FORBIDDEN", "only payee can reject");
        }
      }
      case CANCELLED -> {
        if (t.fromUser() != userId) {
          throw new TransferException("FORBIDDEN", "only sender can cancel");
        }
      }
      case EXPIRED -> {
        if (t.status() == TransferStatus.PENDING_CONFIRM && t.expireAt().isAfter(clock.instant())) {
          throw new TransferException("INVALID_STATE", "not expired yet");
        }
      }
    }
    if (t.status() == TransferStatus.REFUNDED) {
      return t;
    }
    if (t.status() != TransferStatus.PENDING_CONFIRM) {
      throw new TransferException("INVALID_STATE", "transfer not refundable: " + t.status());
    }
    if (!cas(transferId, TransferStatus.PENDING_CONFIRM, TransferStatus.REFUNDED, reason, null)) {
      Transfer now = get(transferId);
      if (now.status() == TransferStatus.REFUNDED) {
        return now;
      }
      throw new TransferException("INVALID_STATE", "transfer not refundable: " + now.status());
    }
    long escrow = escrowOf(transferId);
    long fromAcc = ledger.ensureUserAccount(t.fromUser());
    ledger.transfer(
        "trf:refund:" + transferId, "TRF_REFUND", transferId, escrow, fromAcc, t.amount());
    Transfer done = get(transferId);
    events.publish(PayEvents.transferRefunded(done, reason, clock.instant()));
    return done;
  }

  /** 定时任务入口:退回已过期的待确认转账,返回处理条数。 */
  public int refundExpired(int limit) {
    List<Long> ids =
        jdbc.queryForList(
            "SELECT id FROM transfer WHERE status = 'PENDING_CONFIRM' AND expire_at <= ? "
                + "ORDER BY expire_at LIMIT ?",
            Long.class,
            odt(clock.instant()),
            limit);
    int n = 0;
    for (long id : ids) {
      try {
        if (tx != null) {
          tx.executeWithoutResult(st -> refund(id, 0, RefundReason.EXPIRED));
        } else {
          refund(id, 0, RefundReason.EXPIRED);
        }
        n++;
      } catch (TransferException ignored) {
        // 被并发确认/退回抢先,跳过
      }
    }
    return n;
  }

  public Transfer get(long id) {
    List<Transfer> r =
        jdbc.query(
            "SELECT id, from_user, to_user, amount, fee, status, refund_reason, expire_at "
                + "FROM transfer WHERE id = ?",
            (rs, i) ->
                new Transfer(
                    rs.getLong("id"),
                    rs.getLong("from_user"),
                    rs.getLong("to_user"),
                    rs.getLong("amount"),
                    rs.getLong("fee"),
                    TransferStatus.valueOf(rs.getString("status")),
                    rs.getString("refund_reason") == null
                        ? null
                        : RefundReason.valueOf(rs.getString("refund_reason")),
                    rs.getObject("expire_at", OffsetDateTime.class).toInstant()),
            id);
    if (r.isEmpty()) {
      throw new TransferException("NOT_FOUND", "transfer not found: " + id);
    }
    return r.get(0);
  }

  private long escrowOf(long id) {
    return jdbc.queryForObject("SELECT escrow_account FROM transfer WHERE id = ?", Long.class, id);
  }

  private boolean cas(
      long id, TransferStatus from, TransferStatus to, RefundReason reason, Long escrow) {
    return jdbc.update(
            "UPDATE transfer SET status = ?, refund_reason = COALESCE(?, refund_reason), "
                + "escrow_account = COALESCE(?, escrow_account), updated_at = CURRENT_TIMESTAMP "
                + "WHERE id = ? AND status = ?",
            to.name(),
            reason == null ? null : reason.name(),
            escrow,
            id,
            from.name())
        == 1;
  }

  private static OffsetDateTime odt(Instant i) {
    return i.atOffset(ZoneOffset.UTC);
  }
}
