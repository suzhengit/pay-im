package com.payim.pay.auth;

/** 令牌校验失败。message 只用于服务端日志/测试,不回显给客户端。 */
public class AuthException extends RuntimeException {
  public AuthException(String message) {
    super(message);
  }
}
