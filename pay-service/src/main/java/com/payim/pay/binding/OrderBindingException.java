package com.payim.pay.binding;

import org.springframework.http.HttpStatus;

/** 绑定失败。code 为 im-server 客户端识别的错误码:PAY_ORDER_INVALID / PAY_ORDER_MISMATCH / BAD_REQUEST。 */
public class OrderBindingException extends RuntimeException {
  public static final String INVALID = "PAY_ORDER_INVALID";
  public static final String MISMATCH = "PAY_ORDER_MISMATCH";

  private final HttpStatus status;
  private final String code;

  public OrderBindingException(HttpStatus status, String code, String message) {
    super(message);
    this.status = status;
    this.code = code;
  }

  /** 订单不存在、不属于该发送人、格式错误:统一 404,不泄露订单是否存在。 */
  public static OrderBindingException notFound() {
    return new OrderBindingException(HttpStatus.NOT_FOUND, INVALID, "pay order not found");
  }

  /** 订单存在但当前不可用(状态不对、已过期、已绑定别的消息)。 */
  public static OrderBindingException unusable(String why) {
    return new OrderBindingException(HttpStatus.CONFLICT, INVALID, why);
  }

  /** 订单存在,但消息内容与订单不一致。 */
  public static OrderBindingException mismatch(String what) {
    return new OrderBindingException(HttpStatus.UNPROCESSABLE_ENTITY, MISMATCH, what);
  }

  public HttpStatus status() {
    return status;
  }

  public String code() {
    return code;
  }
}
