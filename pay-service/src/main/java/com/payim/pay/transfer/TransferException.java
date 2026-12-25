package com.payim.pay.transfer;

/** 转账业务异常。code: NOT_FOUND / FORBIDDEN / INVALID_STATE / INVALID_REQUEST。 */
public class TransferException extends RuntimeException {
  private final String code;

  public TransferException(String code, String message) {
    super(message);
    this.code = code;
  }

  public String code() {
    return code;
  }
}
