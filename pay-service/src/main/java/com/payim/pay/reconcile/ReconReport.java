package com.payim.pay.reconcile;

import java.time.Instant;
import java.time.LocalDate;
import java.util.List;

/** 一次对账批次的结果。status 为 CLEAN / HAS_DIFF。 */
public record ReconReport(
    long batchId,
    LocalDate bizDate,
    String status,
    String triggerType,
    Instant startedAt,
    Instant finishedAt,
    List<ReconDiff> diffs) {

  public int diffCount() {
    return diffs.size();
  }
}
