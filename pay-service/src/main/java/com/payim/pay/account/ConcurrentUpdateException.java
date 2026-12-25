package com.payim.pay.account;

public class ConcurrentUpdateException extends LedgerException {
  public ConcurrentUpdateException(String message) {
    super("CONCURRENT_UPDATE", message);
  }
}
