package com.payim.pay.outbox;

/**
 * 消息队列抽象(生产实现为 NATS JetStream,见 docs/architecture.md §3.2;尚未接入,测试用 {@link InMemoryEventBus})。
 *
 * <p>语义:至少一次。{@code publish} 正常返回表示队列已持久化接收(等价 JetStream 的 PubAck);抛异常表示结果未知,调用方必须重试, 因此 同一 eventId
 * 可能被投递多次,队列可用 eventId(Nats-Msg-Id)去重,消费端必须幂等。
 */
public interface EventBus {
  void publish(String subject, String eventId, String payload);
}
