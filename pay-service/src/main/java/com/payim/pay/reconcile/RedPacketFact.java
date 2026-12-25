package com.payim.pay.reconcile;

import com.payim.pay.redpacket.RedPacketStatus;

/** 红包业务单据的对账事实:对账模块只读,不依赖红包存储的具体实现。 */
public record RedPacketFact(
    long id, RedPacketStatus status, long totalAmount, long remainingAmount, long claimedAmount) {}
