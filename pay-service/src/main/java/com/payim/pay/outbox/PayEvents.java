package com.payim.pay.outbox;

import com.payim.pay.transfer.RefundReason;
import com.payim.pay.transfer.Transfer;
import java.time.Instant;
import java.util.LinkedHashMap;
import java.util.Map;

/** 事件工厂。载荷字段与 IM 侧 {@code PayEventContent} 对应,见 docs/consistency.md 的事件契约。 */
public final class PayEvents {
  private PayEvents() {}

  public static PayEvent transferCompleted(Transfer t, Instant now) {
    Map<String, Object> p = base("TRANSFER_EVENT", "CLAIMED", t.id(), t.toUser(), t.amount(), now);
    p.put("from_uid", t.fromUser());
    p.put("to_uid", t.toUser());
    return new PayEvent(
        "transfer.completed",
        "transfer",
        String.valueOf(t.id()),
        2,
        "transfer.completed:" + t.id(),
        p);
  }

  public static PayEvent transferRefunded(Transfer t, RefundReason reason, Instant now) {
    String event = reason == RefundReason.REJECTED ? "REJECTED" : "REFUNDED";
    Map<String, Object> p = base("TRANSFER_EVENT", event, t.id(), t.fromUser(), t.amount(), now);
    p.put("from_uid", t.fromUser());
    p.put("to_uid", t.toUser());
    return new PayEvent(
        "transfer.refunded",
        "transfer",
        String.valueOf(t.id()),
        2,
        "transfer.refunded:" + t.id(),
        p);
  }

  public static PayEvent redPacketClaimed(long packetId, long userId, long amount, Instant now) {
    return redPacketClaimed(packetId, userId, amount, now, null);
  }

  /** convId 非空时写入载荷 {@code conv_id},IM 侧据此定位会话(见 docs/consistency.md §5)。 */
  public static PayEvent redPacketClaimed(
      long packetId, long userId, long amount, Instant now, String convId) {
    Map<String, Object> p = base("RED_PACKET_EVENT", "CLAIMED", packetId, userId, amount, now);
    putConv(p, convId);
    return new PayEvent(
        "redpacket.claimed",
        "redpacket",
        String.valueOf(packetId),
        1,
        "redpacket.claimed:" + packetId + ":" + userId,
        p);
  }

  public static PayEvent redPacketFinished(long packetId, Instant now) {
    return redPacketFinished(packetId, now, null);
  }

  public static PayEvent redPacketFinished(long packetId, Instant now, String convId) {
    Map<String, Object> p = base("RED_PACKET_EVENT", "FINISHED", packetId, 0, 0, now);
    putConv(p, convId);
    return new PayEvent(
        "redpacket.finished",
        "redpacket",
        String.valueOf(packetId),
        2,
        "redpacket.finished:" + packetId,
        p);
  }

  public static PayEvent redPacketExpired(long packetId, long senderId, long refund, Instant now) {
    return redPacketExpired(packetId, senderId, refund, now, null);
  }

  public static PayEvent redPacketExpired(
      long packetId, long senderId, long refund, Instant now, String convId) {
    Map<String, Object> p = base("RED_PACKET_EVENT", "EXPIRED", packetId, senderId, refund, now);
    putConv(p, convId);
    return new PayEvent(
        "redpacket.expired",
        "redpacket",
        String.valueOf(packetId),
        2,
        "redpacket.expired:" + packetId,
        p);
  }

  private static void putConv(Map<String, Object> p, String convId) {
    if (convId != null) {
      p.put("conv_id", convId);
    }
  }

  private static Map<String, Object> base(
      String msgType, String event, long bizId, long actor, long amount, Instant now) {
    Map<String, Object> p = new LinkedHashMap<>();
    p.put("msg_type", msgType);
    p.put("biz_id", String.valueOf(bizId));
    p.put("event", event);
    p.put("actor_uid", actor);
    p.put("amount_cent", amount);
    p.put("event_time_ms", now.toEpochMilli());
    return p;
  }
}
