package com.payim.pay.account;

/** 账户类型,与 ledger-schema.sql 中 account.owner_type 一致。 */
public enum AccountType {
  USER('C'),
  RP_ESCROW('C'),
  TRF_ESCROW('C'),
  FEE('C'),
  EXTERNAL_CLEARING('D');

  private final char normalSide;

  AccountType(char normalSide) {
    this.normalSide = normalSide;
  }

  public char normalSide() {
    return normalSide;
  }

  /** 只有外部清算户允许为负。 */
  public boolean allowNegative() {
    return this == EXTERNAL_CLEARING;
  }
}
