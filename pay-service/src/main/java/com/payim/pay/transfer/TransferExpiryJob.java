package com.payim.pay.transfer;

import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.scheduling.annotation.Scheduled;
import org.springframework.stereotype.Component;

/** 过期转账退回定时任务。此前 {@code refundExpired} 没有任何调用方,待确认转账过期后资金一直留在托管户。 */
@Component
@ConditionalOnProperty(
    name = "payim.transfer.expiry.enabled",
    havingValue = "true",
    matchIfMissing = true)
public class TransferExpiryJob {
  private static final Logger log = LoggerFactory.getLogger(TransferExpiryJob.class);
  private static final int BATCH = 100;
  private final TransferService transfers;

  public TransferExpiryJob(TransferService transfers) {
    this.transfers = transfers;
  }

  @Scheduled(fixedDelayString = "${payim.transfer.expiry.interval-ms:30000}")
  public void run() {
    try {
      while (transfers.refundExpired(BATCH) >= BATCH) {
        // 还有积压,继续下一批
      }
    } catch (RuntimeException e) {
      log.error("transfer expiry run failed", e);
    }
  }
}
