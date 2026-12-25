package com.payim.pay.account;

public class UnbalancedPostingException extends LedgerException {
  public UnbalancedPostingException(String message) {
    super("UNBALANCED_POSTING", message);
  }
}
