package com.payim.pay.api;

import com.payim.pay.account.ChannelOrder;
import com.payim.pay.transfer.Transfer;
import jakarta.validation.constraints.NotBlank;
import jakarta.validation.constraints.NotNull;
import jakarta.validation.constraints.Positive;
import java.time.Instant;

/** 接口请求/响应体。金额一律为分(long)。 */
public final class Dtos {
  private Dtos() {}

  public record FundingRequest(@NotBlank String channel, @NotNull @Positive Long amount) {}

  public record FundingResponse(
      long orderId, String channel, String channelTxn, String kind, long amount, String status) {
    static FundingResponse of(ChannelOrder o) {
      return new FundingResponse(
          o.id(), o.channel(), o.channelTxn(), o.kind().name(), o.amount(), o.status());
    }
  }

  public record TransferRequest(@NotNull Long toUserId, @NotNull @Positive Long amount) {}

  public record RefundRequest(@NotBlank String reason) {}

  public record TransferResponse(
      long id,
      long fromUser,
      long toUser,
      long amount,
      long fee,
      String status,
      String refundReason,
      Instant expireAt) {
    static TransferResponse of(Transfer t) {
      return new TransferResponse(
          t.id(),
          t.fromUser(),
          t.toUser(),
          t.amount(),
          t.fee(),
          t.status().name(),
          t.refundReason() == null ? null : t.refundReason().name(),
          t.expireAt());
    }
  }

  public record BalanceResponse(long userId, long balance) {}
}
