package com.payim.pay.account;

import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HexFormat;
import java.util.List;
import java.util.Optional;
import java.util.concurrent.ThreadLocalRandom;
import java.util.concurrent.locks.LockSupport;
import org.springframework.dao.EmptyResultDataAccessException;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.stereotype.Service;
import org.springframework.transaction.annotation.Transactional;

/**
 * 复式账本实现。
 *
 * <p>并发控制:每次改余额读出 (balance, version),在应用层校验后用 {@code UPDATE ... WHERE id=? AND version=?} 乐观更新,
 * 失败则重读重试; 数据库 CHECK(balance >= 0) 与 journal.idem_key 唯一约束兜底。多账户按 id 升序更新以避免死锁。
 *
 * <p>要求事务隔离级别为 READ COMMITTED(PostgreSQL/H2 默认),重试才能读到别人已提交的新版本。
 */
@Service
public class LedgerServiceImpl implements LedgerService {

  static final long FEE_ACCOUNT_ID = 2L;
  static final long CLEARING_ACCOUNT_ID = 1L;
  private static final int MAX_RETRIES = 200;

  private final JdbcTemplate jdbc;
  private final InsertIgnore insertIgnore;

  public LedgerServiceImpl(JdbcTemplate jdbc, InsertIgnore insertIgnore) {
    this.jdbc = jdbc;
    this.insertIgnore = insertIgnore;
  }

  @Override
  public long feeAccountId() {
    return FEE_ACCOUNT_ID;
  }

  @Override
  public long clearingAccountId() {
    return CLEARING_ACCOUNT_ID;
  }

  @Override
  @Transactional
  public long ensureUserAccount(long userId) {
    return ensureAccount(AccountType.USER, userId);
  }

  @Override
  @Transactional
  public long ensureAccount(AccountType type, long ownerId) {
    Long id = findAccount(type, ownerId);
    if (id != null) {
      return id;
    }
    insertIgnore.execute(
        "INSERT INTO account (owner_type, owner_id, normal_side, allow_negative) "
            + "VALUES (?, ?, ?, ?)",
        "(owner_type, owner_id, currency)",
        type.name(),
        ownerId,
        String.valueOf(type.normalSide()),
        type.allowNegative());
    id = findAccount(type, ownerId);
    if (id == null) {
      throw new AccountNotFoundException("cannot create account " + type + ":" + ownerId);
    }
    return id;
  }

  private Long findAccount(AccountType type, long ownerId) {
    List<Long> ids =
        jdbc.queryForList(
            "SELECT id FROM account WHERE owner_type = ? AND owner_id = ? AND currency = 'CNY'",
            Long.class,
            type.name(),
            ownerId);
    return ids.isEmpty() ? null : ids.get(0);
  }

  @Override
  @Transactional
  public long transfer(
      String idemKey, String bizType, long bizId, long fromAccount, long toAccount, long amount) {
    if (fromAccount == toAccount) {
      throw new UnbalancedPostingException("from and to account must differ");
    }
    return post(
        new PostingRequest(
            idemKey,
            bizType,
            bizId,
            List.of(
                LedgerEntry.debit(fromAccount, amount), LedgerEntry.credit(toAccount, amount))));
  }

  /**
   * 接口默认方法不带事务注解,经代理调用时不会开事务,内部再调 {@code this.transfer} 属于自调用,同样不开。PostgreSQL 的借贷平衡约束触发器是
   * DEFERRED,必须在同一事务里提交时才检查;没有事务时每条分录单独提交,第一条就会报"unbalanced"。(H2 没有触发器,此前未暴露。)
   */
  @Override
  @Transactional
  public long freezeToEscrow(
      String idemKey,
      String bizType,
      long bizId,
      long userAccount,
      long escrowAccount,
      long amount) {
    return LedgerService.super.freezeToEscrow(
        idemKey, bizType, bizId, userAccount, escrowAccount, amount);
  }

  @Override
  @Transactional
  public long releaseFromEscrow(
      String idemKey,
      String bizType,
      long bizId,
      long escrowAccount,
      long userAccount,
      long amount) {
    return LedgerService.super.releaseFromEscrow(
        idemKey, bizType, bizId, escrowAccount, userAccount, amount);
  }

  @Override
  @Transactional
  public long post(PostingRequest req) {
    return doPost(req, null);
  }

  @Override
  @Transactional
  public long reverse(long journalId, String memo) {
    List<java.util.Map<String, Object>> rows =
        jdbc.queryForList("SELECT biz_id FROM journal WHERE id = ?", journalId);
    if (rows.isEmpty()) {
      throw new LedgerException("JOURNAL_NOT_FOUND", "journal not found: " + journalId);
    }
    long bizId = ((Number) rows.get(0).get("biz_id")).longValue();
    List<LedgerEntry> reversed =
        jdbc.query(
            "SELECT account_id, direction, amount FROM journal_entry WHERE journal_id = ? ORDER BY id",
            (rs, i) ->
                new LedgerEntry(
                    rs.getLong("account_id"),
                    Direction.valueOf(rs.getString("direction")).opposite(),
                    rs.getLong("amount")),
            journalId);
    return doPost(
        new PostingRequest("reverse:" + journalId, "ADJUST", bizId, reversed, memo), journalId);
  }

  @Override
  public Optional<Long> balanceOf(long accountId) {
    List<Long> r =
        jdbc.queryForList("SELECT balance FROM account WHERE id = ?", Long.class, accountId);
    return r.isEmpty() ? Optional.empty() : Optional.of(r.get(0));
  }

  @Override
  public long userBalance(long userId) {
    Long id = findAccount(AccountType.USER, userId);
    return id == null ? 0L : balanceOf(id).orElse(0L);
  }

  // ---------------------------------------------------------------- internals

  private long doPost(PostingRequest req, Long reverses) {
    validate(req);
    String hash = hash(req.entries());

    int inserted =
        insertIgnore.execute(
            "INSERT INTO journal (idem_key, payload_hash, biz_type, biz_id, memo, reverses_id) "
                + "VALUES (?, ?, ?, ?, ?, ?)",
            "(idem_key)",
            req.idemKey(),
            hash,
            req.bizType(),
            req.bizId(),
            req.memo(),
            reverses);
    if (inserted == 0) {
      return replay(req.idemKey(), hash);
    }
    long journalId =
        jdbc.queryForObject("SELECT id FROM journal WHERE idem_key = ?", Long.class, req.idemKey());

    List<LedgerEntry> sorted = new ArrayList<>(req.entries());
    sorted.sort(
        Comparator.comparingLong(LedgerEntry::accountId).thenComparing(LedgerEntry::direction));
    for (LedgerEntry e : sorted) {
      applyEntry(journalId, e);
    }
    return journalId;
  }

  private long replay(String idemKey, String hash) {
    var row = jdbc.queryForMap("SELECT id, payload_hash FROM journal WHERE idem_key = ?", idemKey);
    if (!hash.equals(row.get("payload_hash"))) {
      throw new IdempotencyConflictException(
          "idempotency key reused with different payload: " + idemKey);
    }
    return ((Number) row.get("id")).longValue();
  }

  private void applyEntry(long journalId, LedgerEntry e) {
    for (int attempt = 0; attempt < MAX_RETRIES; attempt++) {
      Acc a;
      try {
        a =
            jdbc.queryForObject(
                "SELECT balance, version, normal_side, allow_negative, status "
                    + "FROM account WHERE id = ?",
                (rs, i) ->
                    new Acc(
                        rs.getLong("balance"),
                        rs.getLong("version"),
                        rs.getString("normal_side").charAt(0),
                        rs.getBoolean("allow_negative"),
                        rs.getString("status")),
                e.accountId());
      } catch (EmptyResultDataAccessException ex) {
        throw new AccountNotFoundException("account not found: " + e.accountId());
      }
      if (!"ACTIVE".equals(a.status())) {
        throw new AccountNotActiveException("account not active: " + e.accountId());
      }
      long delta = a.normalSide() == e.direction().code() ? e.amount() : -e.amount();
      long newBalance;
      try {
        newBalance = Math.addExact(a.balance(), delta);
      } catch (ArithmeticException ex) {
        throw new InvalidAmountException("balance overflow on account " + e.accountId());
      }
      if (newBalance < 0 && !a.allowNegative()) {
        throw new InsufficientBalanceException("insufficient balance on account " + e.accountId());
      }
      int rows =
          jdbc.update(
              "UPDATE account SET balance = ?, version = version + 1, "
                  + "updated_at = CURRENT_TIMESTAMP WHERE id = ? AND version = ?",
              newBalance,
              e.accountId(),
              a.version());
      if (rows == 1) {
        jdbc.update(
            "INSERT INTO journal_entry (journal_id, account_id, direction, amount, balance_after) "
                + "VALUES (?, ?, ?, ?, ?)",
            journalId,
            e.accountId(),
            String.valueOf(e.direction().code()),
            e.amount(),
            newBalance);
        return;
      }
      // 版本冲突: 别的事务先提交了, 退避后重读
      LockSupport.parkNanos(ThreadLocalRandom.current().nextLong(50_000L, 2_000_000L));
    }
    throw new ConcurrentUpdateException("too many concurrent updates on account " + e.accountId());
  }

  private static void validate(PostingRequest req) {
    if (req == null || req.idemKey() == null || req.idemKey().isBlank()) {
      throw new IdempotencyConflictException("idempotency key required");
    }
    if (req.idemKey().length() > 200) {
      throw new InvalidAmountException("idempotency key too long");
    }
    if (req.bizType() == null || req.bizType().isBlank()) {
      throw new UnbalancedPostingException("bizType required");
    }
    List<LedgerEntry> es = req.entries();
    if (es == null || es.size() < 2) {
      throw new UnbalancedPostingException("a journal needs at least two entries");
    }
    long d = 0;
    long c = 0;
    for (LedgerEntry e : es) {
      if (e == null || e.direction() == null) {
        throw new UnbalancedPostingException("invalid entry");
      }
      if (e.amount() <= 0) {
        throw new InvalidAmountException("amount must be positive: " + e.amount());
      }
      try {
        if (e.direction() == Direction.D) {
          d = Math.addExact(d, e.amount());
        } else {
          c = Math.addExact(c, e.amount());
        }
      } catch (ArithmeticException ex) {
        throw new InvalidAmountException("amount overflow");
      }
    }
    if (d != c) {
      throw new UnbalancedPostingException("unbalanced: D=" + d + " C=" + c);
    }
  }

  private static String hash(List<LedgerEntry> entries) {
    StringBuilder sb = new StringBuilder();
    entries.stream()
        .sorted(
            Comparator.comparingLong(LedgerEntry::accountId)
                .thenComparing(LedgerEntry::direction)
                .thenComparingLong(LedgerEntry::amount))
        .forEach(
            e ->
                sb.append(e.accountId())
                    .append(':')
                    .append(e.direction())
                    .append(':')
                    .append(e.amount())
                    .append(';'));
    try {
      byte[] h =
          MessageDigest.getInstance("SHA-256")
              .digest(sb.toString().getBytes(StandardCharsets.UTF_8));
      return HexFormat.of().formatHex(h);
    } catch (NoSuchAlgorithmException ex) {
      throw new IllegalStateException(ex);
    }
  }

  private record Acc(
      long balance, long version, char normalSide, boolean allowNegative, String status) {}
}
