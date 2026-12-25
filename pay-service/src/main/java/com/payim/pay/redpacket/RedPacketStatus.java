package com.payim.pay.redpacket;

import java.util.Set;

/**
 * 红包状态机,与 docs/ledger-schema.sql 的触发器 trg_rp_transition 保持一致。
 *
 * <pre>
 * CREATED -> OPEN -> FINISHED
 *              \-> EXPIRED -> REFUNDED_FAILED
 * </pre>
 */
public enum RedPacketStatus {
  CREATED,
  OPEN,
  FINISHED,
  EXPIRED,
  REFUNDED_FAILED;

  public boolean canTransitTo(RedPacketStatus target) {
    return allowed().contains(target);
  }

  private Set<RedPacketStatus> allowed() {
    return switch (this) {
      case CREATED -> Set.of(OPEN);
      case OPEN -> Set.of(FINISHED, EXPIRED);
      case EXPIRED -> Set.of(REFUNDED_FAILED);
      case FINISHED, REFUNDED_FAILED -> Set.of();
    };
  }

  public RedPacketStatus transitTo(RedPacketStatus target) {
    if (!canTransitTo(target)) {
      throw new RedPacketException(
          RedPacketException.Code.ILLEGAL_TRANSITION,
          "illegal transition " + this + " -> " + target);
    }
    return target;
  }
}
