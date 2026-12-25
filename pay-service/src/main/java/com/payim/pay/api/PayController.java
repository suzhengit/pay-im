package com.payim.pay.api;

import com.payim.pay.account.FundingService;
import com.payim.pay.account.LedgerService;
import com.payim.pay.api.Dtos.BalanceResponse;
import com.payim.pay.api.Dtos.FundingRequest;
import com.payim.pay.api.Dtos.FundingResponse;
import com.payim.pay.api.Dtos.RefundRequest;
import com.payim.pay.api.Dtos.TransferRequest;
import com.payim.pay.api.Dtos.TransferResponse;
import com.payim.pay.auth.AuthFilter;
import com.payim.pay.transfer.RefundReason;
import com.payim.pay.transfer.TransferException;
import com.payim.pay.transfer.TransferService;
import jakarta.validation.Valid;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.PostMapping;
import org.springframework.web.bind.annotation.RequestAttribute;
import org.springframework.web.bind.annotation.RequestBody;
import org.springframework.web.bind.annotation.RequestHeader;
import org.springframework.web.bind.annotation.RequestMapping;
import org.springframework.web.bind.annotation.RestController;

/**
 * 账户、充值/提现、转账接口。所有 POST 必须带 Idempotency-Key。
 *
 * <p>userId 由 {@link AuthFilter} 从已验签的 JWT 写入请求属性,控制器不读取任何客户端自报的身份头。
 */
@RestController
@RequestMapping("/api/pay/v1")
public class PayController {

  private final LedgerService ledger;
  private final FundingService funding;
  private final TransferService transfers;

  public PayController(LedgerService ledger, FundingService funding, TransferService transfers) {
    this.ledger = ledger;
    this.funding = funding;
    this.transfers = transfers;
  }

  @GetMapping("/balance")
  public BalanceResponse balance(@RequestAttribute(AuthFilter.UID_ATTR) long userId) {
    return new BalanceResponse(userId, ledger.userBalance(userId));
  }

  @PostMapping("/recharges")
  public FundingResponse recharge(
      @RequestAttribute(AuthFilter.UID_ATTR) long userId,
      @RequestHeader(ApiHeaders.IDEMPOTENCY_KEY) String key,
      @Valid @RequestBody FundingRequest req) {
    return FundingResponse.of(funding.recharge(userId, key, req.channel(), req.amount()));
  }

  @PostMapping("/withdrawals")
  public FundingResponse withdraw(
      @RequestAttribute(AuthFilter.UID_ATTR) long userId,
      @RequestHeader(ApiHeaders.IDEMPOTENCY_KEY) String key,
      @Valid @RequestBody FundingRequest req) {
    return FundingResponse.of(funding.withdraw(userId, key, req.channel(), req.amount()));
  }

  @PostMapping("/transfers")
  public TransferResponse createTransfer(
      @RequestAttribute(AuthFilter.UID_ATTR) long userId,
      @RequestHeader(ApiHeaders.IDEMPOTENCY_KEY) String key,
      @Valid @RequestBody TransferRequest req) {
    return TransferResponse.of(transfers.create(userId, req.toUserId(), key, req.amount()));
  }

  @GetMapping("/transfers/{id}")
  public TransferResponse getTransfer(
      @RequestAttribute(AuthFilter.UID_ATTR) long userId, @PathVariable long id) {
    var t = transfers.get(id);
    if (t.fromUser() != userId && t.toUser() != userId) {
      // 与"不存在"返回同样的 404,不让非当事人通过 403/404 的差别探测转账单 id。
      throw new TransferException("NOT_FOUND", "transfer not found: " + id);
    }
    return TransferResponse.of(t);
  }

  /** 收款确认。幂等键必填(用于请求追踪);确认本身由状态机天然幂等。 */
  @PostMapping("/transfers/{id}/confirm")
  public TransferResponse confirm(
      @RequestAttribute(AuthFilter.UID_ATTR) long userId,
      @RequestHeader(ApiHeaders.IDEMPOTENCY_KEY) String key,
      @PathVariable long id) {
    return TransferResponse.of(transfers.confirm(id, userId));
  }

  /** 退回:reason=REJECTED(收款人拒收)或 CANCELLED(发送者撤销)。超时退回由定时任务触发,不对外开放。 */
  @PostMapping("/transfers/{id}/refund")
  public TransferResponse refund(
      @RequestAttribute(AuthFilter.UID_ATTR) long userId,
      @RequestHeader(ApiHeaders.IDEMPOTENCY_KEY) String key,
      @PathVariable long id,
      @Valid @RequestBody RefundRequest req) {
    RefundReason reason;
    try {
      reason = RefundReason.valueOf(req.reason());
    } catch (IllegalArgumentException e) {
      throw new TransferException("INVALID_REQUEST", "bad reason");
    }
    if (reason == RefundReason.EXPIRED) {
      throw new TransferException("INVALID_REQUEST", "EXPIRED is system only");
    }
    return TransferResponse.of(transfers.refund(id, userId, reason));
  }
}
