package com.payim.pay.account;

public class IdempotencyConflictException extends LedgerException {
  public IdempotencyConflictException(String message) {
    super("IDEMPOTENCY_CONFLICT", message);
  }
}
