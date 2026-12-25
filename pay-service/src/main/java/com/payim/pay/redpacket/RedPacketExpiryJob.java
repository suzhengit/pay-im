package com.payim.pay.redpacket;

import org.springframework.scheduling.annotation.Scheduled;

/** 过期退回定时任务。扫描 expire_at 已到的 OPEN 红包,逐个 OPEN -> EXPIRED 并退回剩余金额;幂等,可重复执行。 */
public class RedPacketExpiryJob {
  private final RedPacketService service;
  private final int batchSize;

  public RedPacketExpiryJob(RedPacketService service, int batchSize) {
    this.service = service;
    this.batchSize = batchSize;
  }

  @Scheduled(fixedDelayString = "${payim.redpacket.expiry-interval-ms:30000}")
  public void run() {
    while (service.expireDue(batchSize) >= batchSize) {
      // 一批满了就继续,直到扫空
    }
  }
}
