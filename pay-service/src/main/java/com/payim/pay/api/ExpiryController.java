package com.payim.pay.api;

import com.payim.pay.redpacket.RedPacketService;
import com.payim.pay.transfer.TransferService;
import java.util.Map;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.web.bind.annotation.PostMapping;
import org.springframework.web.bind.annotation.RequestMapping;
import org.springframework.web.bind.annotation.RequestParam;
import org.springframework.web.bind.annotation.RestController;

/**
 * 过期退回的手动触发入口(运维/联调用),与定时任务做同样的事:退回已到期的红包和待确认转账。
 *
 * <p>路径在 {@code /internal/**} 下,{@code AuthFilter} 只认 {@code X-Internal-Key}。幂等,可重复调用。
 */
@RestController
@RequestMapping("/internal/v1/expire")
public class ExpiryController {
  private static final int MAX_LIMIT = 1000;

  private final TransferService transfers;
  private final ObjectProvider<RedPacketService> redPackets;

  public ExpiryController(TransferService transfers, ObjectProvider<RedPacketService> redPackets) {
    this.transfers = transfers;
    this.redPackets = redPackets;
  }

  /** 返回本次处理的红包数和转账数。 */
  @PostMapping("/run")
  public Map<String, Integer> run(@RequestParam(defaultValue = "100") int limit) {
    int n = Math.max(1, Math.min(limit, MAX_LIMIT));
    RedPacketService rp = redPackets.getIfAvailable();
    return Map.of(
        "redPacketsExpired",
        rp == null ? 0 : rp.expireDue(n),
        "transfersRefunded",
        transfers.refundExpired(n));
  }
}
