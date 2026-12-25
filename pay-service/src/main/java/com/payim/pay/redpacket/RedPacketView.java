package com.payim.pay.redpacket;

import java.time.Instant;

/** 红包快照(不可变)。 */
public record RedPacketView(
    long id,
    String idemKey,
    long senderId,
    RedPacketKind kind,
    long totalAmount,
    int totalCount,
    long remainingAmount,
    int remainingCount,
    RedPacketStatus status,
    Instant expireAt) {}
