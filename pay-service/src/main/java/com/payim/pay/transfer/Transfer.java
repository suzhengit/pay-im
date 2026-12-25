package com.payim.pay.transfer;

import java.time.Instant;

public record Transfer(
    long id,
    long fromUser,
    long toUser,
    long amount,
    long fee,
    TransferStatus status,
    RefundReason refundReason,
    Instant expireAt) {}
