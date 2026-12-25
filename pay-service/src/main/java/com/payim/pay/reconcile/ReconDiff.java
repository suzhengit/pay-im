package com.payim.pay.reconcile;

/** 一条差错。diffAmount = actual - expected。 */
public record ReconDiff(
    DiffType type,
    String refType,
    String refId,
    Long expected,
    Long actual,
    String detail,
    String status) {

  public ReconDiff(
      DiffType type, String refType, String refId, Long expected, Long actual, String detail) {
    this(type, refType, refId, expected, actual, detail, "OPEN");
  }

  public Long diffAmount() {
    return expected == null || actual == null ? null : actual - expected;
  }

  String key() {
    return type + "|" + refType + "|" + refId;
  }
}
