package com.payim.pay.api;

import com.payim.pay.account.ChannelOrder;
import com.payim.pay.binding.OrderNos;
import com.payim.pay.redpacket.RedPacketKind;
import com.payim.pay.redpacket.RedPacketRepository.ClaimRecord;
import com.payim.pay.redpacket.RedPacketService.ClaimResult;
import com.payim.pay.redpacket.RedPacketView;
import com.payim.pay.transfer.Transfer;
import jakarta.validation.constraints.Max;
import jakarta.validation.constraints.Min;
import jakarta.validation.constraints.NotBlank;
import jakarta.validation.constraints.NotNull;
import jakarta.validation.constraints.Pattern;
import jakarta.validation.constraints.Positive;
import java.time.Instant;
import java.util.List;

/** 接口请求/响应体。金额一律为分(long)。 */
public final class Dtos {
  private Dtos() {}

  /** IM 会话 id:群 g:&lt;id&gt;,单聊 s:&lt;小uid&gt;:&lt;大uid&gt;(与 im-server 一致,同时挡住路径注入)。 */
  public static final String CONV_ID_PATTERN =
      "g:[1-9][0-9]{0,18}|s:[1-9][0-9]{0,18}:[1-9][0-9]{0,18}";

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
      Instant expireAt,
      String payOrderNo) {
    static TransferResponse of(Transfer t) {
      return new TransferResponse(
          t.id(),
          t.fromUser(),
          t.toUser(),
          t.amount(),
          t.fee(),
          t.status().name(),
          t.refundReason() == null ? null : t.refundReason().name(),
          t.expireAt(),
          OrderNos.transfer(t.id()));
    }
  }

  public record BalanceResponse(long userId, long balance) {}

  /** 发红包。ttlSeconds 缺省 24 小时。发送者取自令牌,会话成员资格由服务端校验。 */
  public record CreateRedPacketRequest(
      @NotNull @Pattern(regexp = CONV_ID_PATTERN) String conversationId,
      @NotNull RedPacketKind kind,
      @NotNull @Positive @Max(MAX_AMOUNT_CENT) Long totalAmount,
      @NotNull @Min(1) @Max(200) Integer count,
      @Min(60) @Max(604_800) Integer ttlSeconds) {}

  /** myAmount:当前用户领到的金额,未领为空(仅详情接口填充)。 */
  public record RedPacketResponse(
      long id,
      long senderId,
      String conversationId,
      String kind,
      long totalAmount,
      int totalCount,
      long remainingAmount,
      int remainingCount,
      String status,
      Instant expireAt,
      Long myAmount,
      String payOrderNo) {
    static RedPacketResponse of(RedPacketView v, Long myAmount) {
      return new RedPacketResponse(
          v.id(),
          v.senderId(),
          v.conversationId(),
          v.kind().name(),
          v.totalAmount(),
          v.totalCount(),
          v.remainingAmount(),
          v.remainingCount(),
          v.status().name(),
          v.expireAt(),
          myAmount,
          OrderNos.redPacket(v.id()));
    }
  }

  public record ClaimResponse(long packetId, long amount, boolean firstTime) {
    static ClaimResponse of(long packetId, ClaimResult r) {
      return new ClaimResponse(packetId, r.amount(), r.firstTime());
    }
  }

  public record ClaimItem(long userId, long amount, Instant claimedAt) {}

  public record ClaimListResponse(long packetId, List<ClaimItem> claims) {
    static ClaimListResponse of(long packetId, List<ClaimRecord> rs) {
      return new ClaimListResponse(
          packetId,
          rs.stream().map(r -> new ClaimItem(r.userId(), r.amount(), r.claimedAt())).toList());
    }
  }
}
