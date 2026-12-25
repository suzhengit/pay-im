package com.payim.pay.redpacket;

import java.time.Instant;

/** 红包快照(不可变)。 */
public record RedPacketView(
    long id,
    String idemKey,
    long senderId,
    /** 红包所在会话;经 HTTP 创建的红包必有值,仅引擎层直接创建的可能为空(此时不能经 HTTP 领取)。 */
    String conversationId,
    RedPacketKind kind,
    long totalAmount,
    int totalCount,
    long remainingAmount,
    int remainingCount,
    RedPacketStatus status,
    Instant expireAt) {}
