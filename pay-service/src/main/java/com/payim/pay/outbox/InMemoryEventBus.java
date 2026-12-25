package com.payim.pay.outbox;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.function.Consumer;

/** 内存队列:记录投递并同步分发给订阅者。可选按 eventId 去重(模拟 JetStream 的 Nats-Msg-Id 去重窗口)。 */
public class InMemoryEventBus implements EventBus {
  public record Delivery(String subject, String eventId, String payload) {}

  private final boolean dedupById;
  private final Set<String> seen = new HashSet<>();
  private final List<Delivery> deliveries = new CopyOnWriteArrayList<>();
  private final List<Consumer<Delivery>> subscribers = new CopyOnWriteArrayList<>();

  public InMemoryEventBus() {
    this(false);
  }

  public InMemoryEventBus(boolean dedupById) {
    this.dedupById = dedupById;
  }

  public void subscribe(Consumer<Delivery> subscriber) {
    subscribers.add(subscriber);
  }

  @Override
  public void publish(String subject, String eventId, String payload) {
    Delivery d = new Delivery(subject, eventId, payload);
    synchronized (this) {
      if (dedupById && !seen.add(eventId)) {
        return;
      }
      deliveries.add(d);
    }
    for (Consumer<Delivery> s : subscribers) {
      s.accept(d);
    }
  }

  public List<Delivery> deliveries() {
    return new ArrayList<>(deliveries);
  }
}
