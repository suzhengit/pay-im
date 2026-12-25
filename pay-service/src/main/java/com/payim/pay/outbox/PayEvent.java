package com.payim.pay.outbox;

import java.util.Map;

/**
 * 支付层对外事件(领域事件)。{@code dedupKey} 由业务语义决定(如 {@code transfer.completed:12}),同一 dedupKey 只会产生一条 outbox
 * 记录,业务重试不会产生重复事件;event_id 由它确定性派生。
 *
 * @param eventType 如 {@code transfer.completed},投递主题为 {@code pay.events.} + eventType
 * @param version 聚合版本(状态推进序号),消费端可用于判断新旧
 */
public record PayEvent(
    String eventType,
    String aggregateType,
    String aggregateId,
    long version,
    String dedupKey,
    Map<String, Object> payload) {

  public String subject() {
    return "pay.events." + eventType;
  }
}
