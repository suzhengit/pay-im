package com.payim.pay.account;

/** 一条分录:账户、方向、金额(分,必须为正)。 */
public record LedgerEntry(long accountId, Direction direction, long amount) {

  public static LedgerEntry debit(long accountId, long amount) {
    return new LedgerEntry(accountId, Direction.D, amount);
  }

  public static LedgerEntry credit(long accountId, long amount) {
    return new LedgerEntry(accountId, Direction.C, amount);
  }
}
