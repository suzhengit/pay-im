import { useEffect, useRef, useState, type FormEvent } from 'react';
import type { ChatMessage, Friend } from '../types';
import { MsgType, PayEvent } from '../proto';
import { hhmm, yuan } from '../format';
import Avatar from './Avatar';
import RedPacketDialog from './RedPacketDialog';

interface Props {
  me: number;
  peer: Friend | null;
  messages: ChatMessage[];
  claimed: Record<string, number>;
  balance: number | null;
  disabled: boolean;
  onSend: (text: string) => void;
  onSendPacket: (amountCent: number, greeting: string) => Promise<void>;
  onClaim: (id: string) => void;
}

export default function ChatWindow({ me, peer, messages, claimed, balance, disabled, onSend, onSendPacket, onClaim }: Props) {
  const [text, setText] = useState('');
  const [dialog, setDialog] = useState(false);
  const bottom = useRef<HTMLDivElement>(null);

  useEffect(() => {
    bottom.current?.scrollIntoView({ block: 'end' });
  }, [messages.length, peer?.uid]);

  if (!peer) return <main className="chat empty">选择一位好友开始聊天</main>;

  const nameOf = (uid: number) => (uid === me ? '你' : peer.uid === uid ? peer.nickname : `用户${uid}`);

  const submit = (e: FormEvent) => {
    e.preventDefault();
    const t = text.trim();
    if (!t) return;
    onSend(t);
    setText('');
  };

  return (
    <main className="chat">
      <header className="chat-head">
        <Avatar uid={peer.uid} name={peer.nickname} size={36} />
        <strong>{peer.nickname}</strong>
        <span className="muted">{peer.bot ? '机器人:发含“红包”的消息会收到红包' : peer.online ? '在线' : '离线'}</span>
      </header>
      <div className="msgs" data-testid="messages">
        {messages.map((m) => {
          if (m.msgType === MsgType.RED_PACKET_EVENT) {
            const ev = m.payEvent!;
            if (ev.event !== PayEvent.CLAIMED) return null;
            return (
              <div className="sys" key={m.key}>
                {nameOf(ev.actorUid)}领取了{ev.actorUid === me ? peer.nickname : '你'}的红包 ¥{yuan(ev.amountCent)}
              </div>
            );
          }
          const mine = m.senderUid === me;
          return (
            <div className={`row ${mine ? 'mine' : ''}`} key={m.key}>
              {!mine && <Avatar uid={m.senderUid} name={peer.nickname} size={34} />}
              <div className="bubble-wrap">
                {m.msgType === MsgType.RED_PACKET && m.redPacket ? (
                  <PacketCard
                    mine={mine}
                    info={m.redPacket}
                    claimedCent={claimed[m.redPacket.redPacketId]}
                    onClaim={() => onClaim(m.redPacket!.redPacketId)}
                  />
                ) : (
                  <div className={`bubble ${m.failed ? 'failed' : ''} ${m.seq === 0 && !m.failed ? 'sending' : ''}`}>{m.text}</div>
                )}
                <div className="time">{m.failed ? '发送失败' : m.seq === 0 ? '发送中…' : hhmm(m.timeMs)}</div>
              </div>
            </div>
          );
        })}
        <div ref={bottom} />
      </div>
      <form className="composer" onSubmit={submit}>
        <button type="button" className="red-btn" disabled={disabled} onClick={() => setDialog(true)} title="发红包">
          红包
        </button>
        <input value={text} onChange={(e) => setText(e.target.value)} placeholder={disabled ? '连接中…' : '输入消息,回车发送'} disabled={disabled} />
        <button className="primary" disabled={disabled || !text.trim()}>
          发送
        </button>
      </form>
      {dialog && <RedPacketDialog peerName={peer.nickname} balance={balance} onClose={() => setDialog(false)} onSubmit={onSendPacket} />}
    </main>
  );
}

function PacketCard({ mine, info, claimedCent, onClaim }: { mine: boolean; info: NonNullable<ChatMessage['redPacket']>; claimedCent?: number; onClaim: () => void }) {
  const done = claimedCent !== undefined;
  const clickable = !mine && !done;
  return (
    <div
      className={`packet ${done ? 'done' : ''} ${clickable ? 'clickable' : ''}`}
      onClick={clickable ? onClaim : undefined}
      role={clickable ? 'button' : undefined}
      data-testid="packet"
    >
      <div className="packet-top">
        <span className="packet-icon">¥</span>
        <div>
          <div className="packet-greeting">{info.greeting}</div>
          <div className="packet-state">{done ? `已领取 ¥${yuan(claimedCent)}` : mine ? '等待对方领取' : '点击领取'}</div>
        </div>
      </div>
      <div className="packet-foot">PayIM 红包</div>
    </div>
  );
}
