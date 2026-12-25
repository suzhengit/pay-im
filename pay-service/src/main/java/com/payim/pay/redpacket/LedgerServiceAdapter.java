package com.payim.pay.redpacket;

import com.payim.pay.account.AccountType;
import com.payim.pay.account.InsufficientBalanceException;
import com.payim.pay.account.LedgerService;

/** {@link LedgerPort} 对接账本核心 {@link LedgerService}:幂等键与 docs/ledger-design.md §3 一致。 */
public class LedgerServiceAdapter implements LedgerPort {
  private final LedgerService ledger;

  public LedgerServiceAdapter(LedgerService ledger) {
    this.ledger = ledger;
  }

  @Override
  public void freezeToEscrow(long packetId, long senderId, long amount) {
    long user = ledger.ensureUserAccount(senderId);
    long escrow = ledger.ensureAccount(AccountType.RP_ESCROW, packetId);
    try {
      ledger.freezeToEscrow("rp:create:" + packetId, "RP_CREATE", packetId, user, escrow, amount);
    } catch (InsufficientBalanceException e) {
      throw new RedPacketException(
          RedPacketException.Code.INSUFFICIENT_FUNDS, "insufficient balance");
    }
  }

  @Override
  public void payFromEscrow(long packetId, long claimerId, long amount) {
    long escrow = ledger.ensureAccount(AccountType.RP_ESCROW, packetId);
    long user = ledger.ensureUserAccount(claimerId);
    ledger.releaseFromEscrow(
        "rp:claim:" + packetId + ":" + claimerId, "RP_CLAIM", packetId, escrow, user, amount);
  }

  @Override
  public void refundFromEscrow(long packetId, long senderId, long amount) {
    long escrow = ledger.ensureAccount(AccountType.RP_ESCROW, packetId);
    long user = ledger.ensureUserAccount(senderId);
    ledger.releaseFromEscrow("rp:refund:" + packetId, "RP_REFUND", packetId, escrow, user, amount);
  }
}
