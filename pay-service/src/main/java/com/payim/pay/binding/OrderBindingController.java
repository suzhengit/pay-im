package com.payim.pay.binding;

import com.fasterxml.jackson.annotation.JsonProperty;
import jakarta.validation.Valid;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.PostMapping;
import org.springframework.web.bind.annotation.RequestBody;
import org.springframework.web.bind.annotation.RequestMapping;
import org.springframework.web.bind.annotation.RestController;

/** im-server 调用的内部接口。鉴权由 AuthFilter 的 {@code X-Internal-Key}(常量时间比较)统一完成。 */
@RestController
@RequestMapping("/internal/v1/orders")
public class OrderBindingController {

  /** 成功响应。status:BOUND(本次新绑定)或 ALREADY_BOUND(同一 msg_id 重复绑定,幂等成功)。 */
  public record BindResponse(
      @JsonProperty("order_no") String orderNo,
      @JsonProperty("msg_type") String msgType,
      @JsonProperty("biz_id") String bizId,
      @JsonProperty("msg_id") long msgId,
      @JsonProperty("status") String status) {}

  private final OrderBindingService service;

  public OrderBindingController(OrderBindingService service) {
    this.service = service;
  }

  @PostMapping("/{no}/bind")
  public BindResponse bind(
      @PathVariable("no") String no, @Valid @RequestBody BindOrderRequest req) {
    OrderBindingService.Result r = service.bind(no, req);
    return new BindResponse(
        r.orderNo(),
        r.msgType(),
        r.bizId(),
        r.msgId(),
        r.alreadyBound() ? "ALREADY_BOUND" : "BOUND");
  }
}
