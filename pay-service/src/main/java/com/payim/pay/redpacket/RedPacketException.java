package com.payim.pay.redpacket;

/** 红包业务异常。 */
public class RedPacketException extends RuntimeException {
  public enum Code {
    INVALID_ARGUMENT,
    NOT_FOUND,
    /** 已被领完。 */
    EMPTY,
    /** 已过期或不在 OPEN 状态。 */
    NOT_CLAIMABLE,
    INSUFFICIENT_FUNDS,
    ILLEGAL_TRANSITION
  }

  private final Code code;

  public RedPacketException(Code code, String message) {
    super(message);
    this.code = code;
  }

  public Code code() {
    return code;
  }
}
