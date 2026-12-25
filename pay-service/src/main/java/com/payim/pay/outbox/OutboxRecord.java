package com.payim.pay.outbox;

/** outbox 表的一行(待投递视图)。 */
public record OutboxRecord(
    long id,
    String eventId,
    String eventType,
    String aggregateType,
    String aggregateId,
    long aggregateVersion,
    String payload,
    int attempts) {

  public String subject() {
    return "pay.events." + eventType;
  }
}
