package com.payim.pay.account;

public class AccountNotFoundException extends LedgerException {
  public AccountNotFoundException(String message) {
    super("ACCOUNT_NOT_FOUND", message);
  }
}
