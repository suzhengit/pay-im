package com.payim.pay.account;

import java.util.List;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.stereotype.Service;
import org.springframework.transaction.annotation.Transactional;

/**
 * 充值/提现(模拟通道)。幂等键按用户隔离:库内键 = {@code u{userId}:{clientKey}}。
 *
 * <p>分录:充值 借清算户 贷用户;提现 借用户 贷清算户。通道在同一事务内同步调用(模拟通道无副作用);接入真实通道时应拆为 先落 PENDING 单、异步回调后入账。
 */
@Service
public class FundingService {

  private final JdbcTemplate jdbc;
  private final LedgerService ledger;
  private final PaymentChannel channel;
  private final InsertIgnore insertIgnore;

  public FundingService(
      JdbcTemplate jdbc, LedgerService ledger, PaymentChannel channel, InsertIgnore insertIgnore) {
    this.jdbc = jdbc;
    this.insertIgnore = insertIgnore;
    this.ledger = ledger;
    this.channel = channel;
  }

  @Transactional
  public ChannelOrder recharge(long userId, String clientKey, String channelName, long amount) {
    return run(PaymentChannel.Kind.RECHARGE, userId, clientKey, channelName, amount);
  }

  @Transactional
  public ChannelOrder withdraw(long userId, String clientKey, String channelName, long amount) {
    return run(PaymentChannel.Kind.WITHDRAW, userId, clientKey, channelName, amount);
  }

  private ChannelOrder run(
      PaymentChannel.Kind kind, long userId, String clientKey, String channelName, long amount) {
    if (amount <= 0) {
      throw new InvalidAmountException("amount must be positive: " + amount);
    }
    if (clientKey == null || clientKey.isBlank() || clientKey.length() > 150) {
      throw new IdempotencyConflictException("invalid idempotency key");
    }
    if (channelName == null || channelName.isBlank() || channelName.length() > 32) {
      throw new InvalidAmountException("invalid channel");
    }
    String idem = "u" + userId + ":" + kind.name() + ":" + clientKey;
    int inserted =
        insertIgnore.execute(
            "INSERT INTO channel_order (idem_key, channel, kind, user_id, amount) "
                + "VALUES (?, ?, ?, ?, ?)",
            "(idem_key)",
            idem,
            channelName,
            kind.name(),
            userId,
            amount);
    ChannelOrder order = load(idem);
    if (inserted == 0) {
      if (order.userId() != userId
          || order.amount() != amount
          || order.kind() != kind
          || !order.channel().equals(channelName)) {
        throw new IdempotencyConflictException("idempotency key reused with different request");
      }
      return order;
    }

    PaymentChannel.Result r = channel.execute(channelName, kind, order.id(), amount);
    if (!r.success()) {
      jdbc.update(
          "UPDATE channel_order SET status = 'FAILED', updated_at = CURRENT_TIMESTAMP WHERE id = ?",
          order.id());
      return load(idem);
    }
    long userAcc = ledger.ensureUserAccount(userId);
    long clearing = ledger.clearingAccountId();
    long journal;
    if (kind == PaymentChannel.Kind.RECHARGE) {
      journal =
          ledger.post(
              new PostingRequest(
                  "recharge:" + channelName + ":" + r.channelTxn(),
                  "RECHARGE",
                  order.id(),
                  List.of(
                      LedgerEntry.debit(clearing, amount), LedgerEntry.credit(userAcc, amount))));
    } else {
      journal =
          ledger.post(
              new PostingRequest(
                  "withdraw:" + order.id(),
                  "WITHDRAW",
                  order.id(),
                  List.of(
                      LedgerEntry.debit(userAcc, amount), LedgerEntry.credit(clearing, amount))));
    }
    jdbc.update(
        "UPDATE channel_order SET status = 'SUCCESS', channel_txn = ?, journal_id = ?, "
            + "updated_at = CURRENT_TIMESTAMP WHERE id = ?",
        r.channelTxn(),
        journal,
        order.id());
    return load(idem);
  }

  private ChannelOrder load(String idem) {
    return jdbc.queryForObject(
        "SELECT id, channel, channel_txn, kind, user_id, amount, status, journal_id "
            + "FROM channel_order WHERE idem_key = ?",
        (rs, i) ->
            new ChannelOrder(
                rs.getLong("id"),
                rs.getString("channel"),
                rs.getString("channel_txn"),
                PaymentChannel.Kind.valueOf(rs.getString("kind")),
                rs.getLong("user_id"),
                rs.getLong("amount"),
                rs.getString("status"),
                (Long) rs.getObject("journal_id")),
        idem);
  }
}
