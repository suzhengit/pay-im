package com.payim.pay.api;

/** 公共请求头。X-User-Id 是鉴权模块(auth)落地前的占位:由网关校验 token 后注入。 */
public final class ApiHeaders {
  public static final String IDEMPOTENCY_KEY = "Idempotency-Key";
  public static final String USER_ID = "X-User-Id";

  private ApiHeaders() {}
}
