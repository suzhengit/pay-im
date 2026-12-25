import { ChatType, MsgType, decodeFrame, encodeFrame, type AnyFrame } from './proto';
import type { ChatMessage, RedPacketInfo } from './types';

type Handlers = {
  onMessage: (m: ChatMessage) => void;
  onStatus: (s: 'connecting' | 'online' | 'offline' | 'kicked') => void;
};

interface Pending {
  resolve: (f: AnyFrame) => void;
  timer: ReturnType<typeof setTimeout>;
}

// 真实 im-server 用 VITE_WS_URL=ws://127.0.0.1:8080/ws 直连;默认走 Vite 代理到 mock。
const wsUrl = () => {
  const env = import.meta.env.VITE_WS_URL as string | undefined;
  if (env) return env;
  return `${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`;
};

export function toChatMessage(m: AnyFrame): ChatMessage {
  const c = m.content ?? {};
  const rp = c.redPacket;
  const ev = c.payEvent;
  return {
    key: `${m.convId}:${m.seq}`,
    clientMsgId: m.clientMsgId,
    msgId: m.msgId,
    convId: m.convId,
    seq: m.seq,
    senderUid: m.senderUid,
    msgType: m.msgType,
    text: c.text?.text,
    redPacket: rp && {
      redPacketId: rp.redPacketId,
      payOrderNo: rp.payOrderNo,
      greeting: rp.greeting,
      totalAmountCent: rp.totalAmountCent,
      expireAtMs: rp.expireAtMs,
    } satisfies RedPacketInfo,
    payEvent: ev && {
      bizId: ev.bizId,
      event: ev.event,
      actorUid: ev.actorUid,
      amountCent: ev.amountCent,
      refMsgId: ev.refMsgId,
    },
    timeMs: m.serverTimeMs,
  };
}

/** 极简 IM 客户端:鉴权、心跳、发送(带 Ack)、离线同步、指数退避重连。 */
export class ImClient {
  private ws?: WebSocket;
  private reqId = 0;
  private pending = new Map<number, Pending>();
  private hb?: ReturnType<typeof setInterval>;
  private retry = 0;
  private closed = false;
  private cursors = new Map<string, number>(); // convId -> 本地最大连续 seq

  constructor(
    private token: string,
    private deviceId: string,
    private h: Handlers,
  ) {}

  connect() {
    if (this.closed) return;
    this.h.onStatus('connecting');
    const ws = new WebSocket(wsUrl());
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    ws.onopen = async () => {
      try {
        const r = await this.request({ authReq: { token: this.token, deviceId: this.deviceId, platform: 'web', appVersion: 'demo-0.1', lastSeq: Object.fromEntries(this.cursors) } });
        const a = r.authResp;
        if (!a || a.code !== 0) throw new Error(a?.message ?? 'auth failed');
        this.retry = 0;
        this.h.onStatus('online');
        this.startHeartbeat((a.heartbeatIntervalS || 25) * 1000);
        this.sync();
      } catch {
        ws.close();
      }
    };
    ws.onmessage = (e) => this.onFrame(decodeFrame(e.data as ArrayBuffer));
    ws.onclose = () => {
      clearInterval(this.hb);
      this.pending.forEach((p) => clearTimeout(p.timer));
      this.pending.clear();
      if (this.closed) return;
      this.h.onStatus('offline');
      const delay = Math.min(30000, 1000 * 2 ** this.retry++) * (0.8 + Math.random() * 0.4);
      setTimeout(() => this.connect(), delay);
    };
  }

  close() {
    this.closed = true;
    clearInterval(this.hb);
    this.ws?.close();
  }

  private startHeartbeat(ms: number) {
    clearInterval(this.hb);
    this.hb = setInterval(() => this.raw({ reqId: ++this.reqId, ping: { clientTimeMs: Date.now() } }), ms);
  }

  private raw(frame: AnyFrame) {
    if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(encodeFrame(frame));
  }

  private request(body: AnyFrame, timeoutMs = 5000): Promise<AnyFrame> {
    const reqId = ++this.reqId;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(reqId);
        reject(new Error('timeout'));
      }, timeoutMs);
      this.pending.set(reqId, { resolve, timer });
      this.raw({ reqId, ...body });
    });
  }

  private onFrame(f: AnyFrame) {
    const p = this.pending.get(f.reqId);
    if (p && f.reqId) {
      clearTimeout(p.timer);
      this.pending.delete(f.reqId);
      p.resolve(f);
    }
    if (f.body === 'pushMsg') this.ingest(f.pushMsg.msg);
    else if (f.body === 'syncResp') f.syncResp.convs.forEach((c: AnyFrame) => c.msgs.forEach((m: AnyFrame) => this.ingest(m)));
    else if (f.body === 'kick') {
      this.closed = true;
      this.h.onStatus('kicked');
      this.ws?.close();
    }
  }

  private ingest(m: AnyFrame) {
    const local = this.cursors.get(m.convId) ?? 0;
    if (m.seq <= local) return; // 重复,按 (conv_id, seq) 去重
    this.cursors.set(m.convId, Math.max(local, m.seq));
    this.h.onMessage(toChatMessage(m));
    this.raw({ reqId: ++this.reqId, pushAck: { convId: m.convId, seq: m.seq } });
  }

  private async sync() {
    const cursors = [...this.cursors].map(([convId, localSeq]) => ({ convId, localSeq }));
    this.raw({ reqId: ++this.reqId, syncReq: { cursors, limitPerConv: 100 } });
  }

  /** 发送并等待 SendMsgAck,返回 ack;超时/失败抛错。 */
  async send(toUid: number, msgType: number, content: AnyFrame, clientMsgId: string) {
    const r = await this.request({ sendMsgReq: { clientMsgId, chatType: ChatType.SINGLE, toUid, msgType, content } });
    const ack = r.sendMsgAck;
    if (!ack || ack.code !== 0) throw new Error(ack?.message || '发送失败');
    return ack as { msgId: number; convId: string; seq: number; serverTimeMs: number };
  }

  sendText(toUid: number, text: string, clientMsgId: string) {
    return this.send(toUid, MsgType.TEXT, { text: { text, atUids: [] } }, clientMsgId);
  }

  sendRedPacket(toUid: number, rp: { red_packet_id: string; pay_order_no: string; greeting: string; total_amount_cent: number; expire_at_ms: number }, clientMsgId: string) {
    return this.send(
      toUid,
      MsgType.RED_PACKET,
      {
        redPacket: {
          redPacketId: rp.red_packet_id,
          payOrderNo: rp.pay_order_no,
          kind: 1,
          greeting: rp.greeting,
          totalCount: 1,
          totalAmountCent: rp.total_amount_cent,
          currency: 'CNY',
          expireAtMs: rp.expire_at_ms,
        },
      },
      clientMsgId,
    );
  }
}
