package com.payim.pay.account;

/** 充值/提现订单。 */
public record ChannelOrder(
    long id,
    String channel,
    String channelTxn,
    PaymentChannel.Kind kind,
    long userId,
    long amount,
    String status,
    Long journalId) {}
