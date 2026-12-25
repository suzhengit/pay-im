export interface Session {
  token: string;
  uid: number;
  nickname: string;
  expireAtMs: number;
}

export interface Friend {
  uid: number;
  nickname: string;
  bot: boolean;
  online: boolean;
}

export interface RedPacketInfo {
  redPacketId: string;
  payOrderNo: string;
  greeting: string;
  totalAmountCent: number;
  expireAtMs: number;
}

export interface PayEventInfo {
  bizId: string;
  event: number;
  actorUid: number;
  amountCent: number;
  refMsgId: string;
}

export interface ChatMessage {
  key: string; // convId:seq 或 pending:clientMsgId
  clientMsgId: string;
  msgId: number;
  convId: string;
  seq: number; // 0 = 发送中
  senderUid: number;
  msgType: number;
  text?: string;
  redPacket?: RedPacketInfo;
  payEvent?: PayEventInfo;
  timeMs: number;
  failed?: boolean;
}

export interface PacketView {
  red_packet_id: string;
  pay_order_no: string;
  greeting: string;
  total_amount_cent: number;
  expire_at_ms: number;
  status: string;
  claimed_amount_cent: number;
}
