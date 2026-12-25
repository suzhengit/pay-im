package com.payim.pay.account;

import java.util.List;

/**
 * 一次记账请求(一张凭证)。
 *
 * @param idemKey 全局唯一幂等键,由业务单号派生(如 {@code rp:claim:{packet}:{user}}),重试必须用同一个键
 * @param bizType 业务类型,如 RP_CREATE / RP_CLAIM / TRF_CREATE
 * @param bizId 业务单号
 * @param entries 分录,借方合计必须等于贷方合计,至少两条
 */
public record PostingRequest(
    String idemKey, String bizType, long bizId, List<LedgerEntry> entries, String memo) {

  public PostingRequest(String idemKey, String bizType, long bizId, List<LedgerEntry> entries) {
    this(idemKey, bizType, bizId, entries, null);
  }
}
