package com.payim.pay.account;

public class AccountNotActiveException extends LedgerException {
  public AccountNotActiveException(String message) {
    super("ACCOUNT_NOT_ACTIVE", message);
  }
}
