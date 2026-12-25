package com.payim.pay.outbox;

/** 业务代码发布事件的接口。实现必须保证事件与调用方的资金变更同生共死(同一本地事务)。 */
public interface PayEventPublisher {

  void publish(PayEvent event);

  /** 不发布任何事件(未接入 outbox 时的默认值)。 */
  PayEventPublisher NOOP = event -> {};
}
