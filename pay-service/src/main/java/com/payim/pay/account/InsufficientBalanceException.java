package com.payim.pay.account;

public class InsufficientBalanceException extends LedgerException {
  public InsufficientBalanceException(String message) {
    super("INSUFFICIENT_BALANCE", message);
  }
}
