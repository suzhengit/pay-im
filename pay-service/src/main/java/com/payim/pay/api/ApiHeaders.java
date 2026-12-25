package com.payim.pay.api;

/** 公共请求头。用户身份只来自 {@code Authorization: Bearer <JWT>}(见 auth 包),不再接受客户端自报的 X-User-Id。 */
public final class ApiHeaders {
  public static final String IDEMPOTENCY_KEY = "Idempotency-Key";

  private ApiHeaders() {}
}
