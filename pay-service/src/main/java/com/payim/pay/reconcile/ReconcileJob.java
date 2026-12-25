package com.payim.pay.reconcile;

import java.time.Clock;
import java.time.LocalDate;
import java.time.ZoneId;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.scheduling.annotation.Scheduled;

/** 定时入口:每天凌晨对"昨日"对账。只报告,不修正。 */
public class ReconcileJob {
  private static final Logger log = LoggerFactory.getLogger(ReconcileJob.class);
  private final ReconciliationService service;
  private final Clock clock;
  private final ZoneId zone;

  public ReconcileJob(ReconciliationService service, Clock clock, ZoneId zone) {
    this.service = service;
    this.clock = clock;
    this.zone = zone;
  }

  @Scheduled(
      cron = "${payim.reconcile.cron:0 30 2 * * *}",
      zone = "${payim.reconcile.zone:Asia/Shanghai}")
  public void runDaily() {
    LocalDate bizDate = LocalDate.now(clock.withZone(zone)).minusDays(1);
    try {
      ReconReport r = service.run(bizDate, "SCHEDULED");
      log.info("daily reconciliation {}: {} diffs", bizDate, r.diffCount());
    } catch (RuntimeException e) {
      log.error("daily reconciliation {} failed", bizDate, e);
    }
  }
}
