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
    ILLEGAL_TRANSITION,
    /** 无权领取(例如不是红包所在群的成员)。 */
    FORBIDDEN,
    /** 同一幂等键对应的请求内容不同。 */
    IDEMPOTENCY_CONFLICT,
    /** 依赖的外部服务(会话成员查询)不可用,已按拒绝处理。 */
    UPSTREAM_UNAVAILABLE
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
