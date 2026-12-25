package com.payim.pay.redpacket;

/** 红包类型。与 DDL 中 red_packet.kind 对应:RANDOM 拼手气,FIXED 普通(每份等额)。 */
public enum RedPacketKind {
  RANDOM,
  FIXED
}
