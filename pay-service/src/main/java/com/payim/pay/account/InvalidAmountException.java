package com.payim.pay.account;

public class InvalidAmountException extends LedgerException {
  public InvalidAmountException(String message) {
    super("INVALID_AMOUNT", message);
  }
}
