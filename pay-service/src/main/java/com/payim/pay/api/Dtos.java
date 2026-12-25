package com.payim.pay.api;

import com.payim.pay.account.ChannelOrder;
import com.payim.pay.transfer.Transfer;
import jakarta.validation.constraints.Max;
import jakarta.validation.constraints.NotBlank;
import jakarta.validation.constraints.NotNull;
import jakarta.validation.constraints.Pattern;
import jakarta.validation.constraints.Positive;
import java.time.Instant;

/** 接口请求/响应体。金额一律为分(long)。 */
public final class Dtos {
  private Dtos() {}

  /** 单笔金额上限(分):1,000,000 元。限制爆仓/溢出/误操作的破坏面,真实风控限额另行配置。 */
  public static final long MAX_AMOUNT_CENT = 100_000_000L;

  public record FundingRequest(
      @NotBlank @Pattern(regexp = "[A-Za-z0-9_-]{1,32}") String channel,
      @NotNull @Positive @Max(MAX_AMOUNT_CENT) Long amount) {}

  public record FundingResponse(
      long orderId, String channel, String channelTxn, String kind, long amount, String status) {
    static FundingResponse of(ChannelOrder o) {
      return new FundingResponse(
          o.id(), o.channel(), o.channelTxn(), o.kind().name(), o.amount(), o.status());
    }
  }

  /** 手续费不在请求里:由服务端按配置计算,请求体里多余的 fee 字段被忽略。 */
  public record TransferRequest(
      @NotNull @Positive Long toUserId, @NotNull @Positive @Max(MAX_AMOUNT_CENT) Long amount) {}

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
