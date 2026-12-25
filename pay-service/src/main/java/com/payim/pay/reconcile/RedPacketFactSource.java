package com.payim.pay.reconcile;

import java.util.List;

/** 红包对账数据来源。红包持久化实现(PostgreSQL)就绪后提供一个读取 red_packet / red_packet_slot 的实现即可, 未提供时使用空实现(跳过红包核对)。 */
public interface RedPacketFactSource {
  List<RedPacketFact> list();

  /** 为 true 时,不在 list() 中但中间户有余额的红包中间户按 ORPHAN_ESCROW 报告。 */
  default boolean authoritative() {
    return true;
  }
}
