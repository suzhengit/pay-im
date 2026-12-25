package com.payim.pay.binding;

import com.payim.pay.redpacket.RedPacketKind;
import com.payim.pay.redpacket.RedPacketRepository;
import com.payim.pay.redpacket.RedPacketStatus;
import com.payim.pay.redpacket.RedPacketView;
import com.payim.pay.transfer.Transfer;
import com.payim.pay.transfer.TransferException;
import com.payim.pay.transfer.TransferService;
import com.payim.pay.transfer.TransferStatus;
import java.time.Clock;
import java.time.Instant;
import java.util.List;
import java.util.Optional;
import org.springframework.dao.DuplicateKeyException;
import org.springframework.jdbc.core.JdbcTemplate;

/**
 * 支付单校验 + 绑定(docs/internal-api.md §2.1)。校验顺序:订单存在 -> 属于该发送人 -> 消息内容与订单一致 -> 绑定记录(同 msg_id 幂等,换
 * msg_id 冲突) -> 订单状态可用 -> 落库。
 *
 * <p>状态检查放在"已绑定"判断之后:同一 msg_id 的重试在订单后来被领完/过期时仍应返回成功(消息其实已绑定)。 写绑定用普通 INSERT 并捕获唯一约束冲突,不包在外层事务里
 * (PostgreSQL 语句失败会使整个事务中止),冲突后重新读取判定。
 */
public class OrderBindingService {
  public static final String CURRENCY = "CNY";

  /** 绑定结果。alreadyBound=true 表示此前已用同一 msg_id 绑定过。 */
  public record Result(
      String orderNo, String msgType, String bizId, long msgId, boolean alreadyBound) {}

  private final JdbcTemplate jdbc;
  private final TransferService transfers;
  private final RedPacketRepository redPackets; // 可为空:未启用红包模块
  private final Clock clock;

  public OrderBindingService(
      JdbcTemplate jdbc, TransferService transfers, RedPacketRepository redPackets, Clock clock) {
    this.jdbc = jdbc;
    this.transfers = transfers;
    this.redPackets = redPackets;
    this.clock = clock;
  }

  /** pay-service 红包类型与 IM 协议 {@code RedPacketContent.Kind} 的取值一致(docs/internal-api.md 映射表)。 */
  static Optional<RedPacketKind> kindOf(String kind) {
    if (kind == null) {
      return Optional.empty();
    }
    try {
      return Optional.of(RedPacketKind.valueOf(kind));
    } catch (IllegalArgumentException e) {
      return Optional.empty();
    }
  }

  public Result bind(String orderNo, BindOrderRequest req) {
    OrderNos.Parsed parsed = OrderNos.parse(orderNo).orElseThrow(OrderBindingException::notFound);
    Instant expireAt;
    boolean usable;
    if (parsed.msgType().equals("RED_PACKET")) {
      RedPacketView v = redPackets == null ? null : redPackets.find(parsed.id()).orElse(null);
      if (v == null || v.senderId() != req.senderUid()) {
        throw OrderBindingException.notFound();
      }
      checkRedPacket(parsed, req, v);
      expireAt = v.expireAt();
      usable = v.status() == RedPacketStatus.OPEN;
    } else {
      Transfer t;
      try {
        t = transfers.get(parsed.id());
      } catch (TransferException e) {
        throw OrderBindingException.notFound();
      }
      if (t.fromUser() != req.senderUid()) {
        throw OrderBindingException.notFound();
      }
      checkTransfer(parsed, req, t);
      expireAt = t.expireAt();
      usable = t.status() == TransferStatus.PENDING_CONFIRM;
    }

    Optional<Long> bound = boundMsgId(orderNo);
    if (bound.isPresent()) {
      return existing(orderNo, req, bound.get());
    }
    if (!usable || (expireAt != null && !expireAt.isAfter(clock.instant()))) {
      throw OrderBindingException.unusable("pay order is not in a bindable state");
    }
    try {
      jdbc.update(
          "INSERT INTO pay_order_binding (order_no, msg_type, biz_id, msg_id, sender_id, conv_id)"
              + " VALUES (?, ?, ?, ?, ?, ?)",
          orderNo,
          parsed.msgType(),
          parsed.id(),
          req.msgId(),
          req.senderUid(),
          req.convId());
    } catch (DuplicateKeyException e) {
      // 并发绑定同一订单,或该 msg_id 已绑定了别的订单。
      Optional<Long> now = boundMsgId(orderNo);
      if (now.isPresent()) {
        return existing(orderNo, req, now.get());
      }
      throw OrderBindingException.unusable("msg_id is already bound to another pay order");
    }
    return new Result(orderNo, parsed.msgType(), req.bizId(), req.msgId(), false);
  }

  private Result existing(String orderNo, BindOrderRequest req, long boundMsgId) {
    if (boundMsgId != req.msgId()) {
      throw OrderBindingException.unusable("pay order is already bound to another message");
    }
    OrderNos.Parsed p = OrderNos.parse(orderNo).orElseThrow();
    return new Result(orderNo, p.msgType(), req.bizId(), req.msgId(), true);
  }

  private Optional<Long> boundMsgId(String orderNo) {
    List<Long> r =
        jdbc.queryForList(
            "SELECT msg_id FROM pay_order_binding WHERE order_no = ?", Long.class, orderNo);
    return r.isEmpty() ? Optional.empty() : Optional.of(r.get(0));
  }

  private static void checkCommon(OrderNos.Parsed p, BindOrderRequest req) {
    if (!p.msgType().equals(req.msgType())) {
      throw OrderBindingException.mismatch("msg_type does not match the pay order type");
    }
    if (!Long.toString(p.id()).equals(req.bizId())) {
      throw OrderBindingException.mismatch("biz_id does not match the pay order");
    }
    if (req.currency() != null && !req.currency().isEmpty() && !CURRENCY.equals(req.currency())) {
      throw OrderBindingException.mismatch("unsupported currency");
    }
  }

  private static void checkRedPacket(OrderNos.Parsed p, BindOrderRequest req, RedPacketView v) {
    checkCommon(p, req);
    Optional<RedPacketKind> kind = kindOf(req.kind());
    if (kind.isEmpty() || kind.get() != v.kind()) {
      throw OrderBindingException.mismatch("kind does not match the pay order");
    }
    if (req.totalCount() != v.totalCount()) {
      throw OrderBindingException.mismatch("total_count does not match the pay order");
    }
    if (req.totalAmountCent() != v.totalAmount()) {
      throw OrderBindingException.mismatch("total_amount_cent does not match the pay order");
    }
    if (req.toUid() != 0) {
      throw OrderBindingException.mismatch("exclusive red packets are not supported");
    }
    if (!req.convId().equals(v.conversationId())) {
      throw OrderBindingException.mismatch("conv_id does not match the pay order");
    }
  }

  private static void checkTransfer(OrderNos.Parsed p, BindOrderRequest req, Transfer t) {
    checkCommon(p, req);
    if (req.kind() != null && !req.kind().isEmpty()) {
      throw OrderBindingException.mismatch("kind is only valid for red packets");
    }
    if (req.totalCount() != 1) {
      throw OrderBindingException.mismatch("total_count must be 1 for a transfer");
    }
    if (req.totalAmountCent() != t.amount()) {
      throw OrderBindingException.mismatch("total_amount_cent does not match the pay order");
    }
    if (req.toUid() != t.toUser()) {
      throw OrderBindingException.mismatch("to_uid does not match the pay order");
    }
    String direct =
        "s:" + Math.min(t.fromUser(), t.toUser()) + ":" + Math.max(t.fromUser(), t.toUser());
    if (!req.convId().equals(direct)) {
      throw OrderBindingException.mismatch(
          "a transfer can only be sent in its direct conversation");
    }
  }
}
