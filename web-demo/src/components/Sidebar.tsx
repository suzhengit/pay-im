import type { ChatMessage, Friend, Session } from '../types';
import { MsgType } from '../proto';
import { convIdOf, yuan } from '../format';
import Avatar from './Avatar';

const statusText = { connecting: '连接中', online: '已连接', offline: '已断开,重连中', kicked: '已被踢下线' } as const;

function preview(m?: ChatMessage) {
  if (!m) return '暂无消息';
  if (m.msgType === MsgType.RED_PACKET) return '[红包]';
  if (m.msgType === MsgType.RED_PACKET_EVENT) return '[红包状态更新]';
  return m.text ?? '';
}

interface Props {
  session: Session;
  friends: Friend[];
  activeUid: number | null;
  unread: Record<string, number>;
  messages: Record<string, ChatMessage[]>;
  balance: number | null;
  status: keyof typeof statusText;
  onSelect: (uid: number) => void;
  onTopUp: () => void;
  onLogout: () => void;
}

export default function Sidebar({ session, friends, activeUid, unread, messages, balance, status, onSelect, onTopUp, onLogout }: Props) {
  return (
    <aside className="sidebar">
      <div className="me">
        <Avatar uid={session.uid} name={session.nickname} />
        <div className="me-info">
          <strong>{session.nickname}</strong>
          <span className={`status ${status}`}>
            <i /> {statusText[status]}
          </span>
        </div>
        <button className="link" onClick={onLogout}>
          退出
        </button>
      </div>
      <div className="wallet">
        <span>钱包余额</span>
        <strong data-testid="balance">{balance === null ? '--' : `¥${yuan(balance)}`}</strong>
        <button className="ghost" onClick={onTopUp}>
          充值 ¥1000
        </button>
      </div>
      <div className="section-title">好友</div>
      <ul className="friends">
        {friends.map((f) => {
          const list = messages[convIdOf(session.uid, f.uid)] ?? [];
          const n = unread[convIdOf(session.uid, f.uid)] ?? 0;
          return (
            <li key={f.uid} className={f.uid === activeUid ? 'active' : ''} onClick={() => onSelect(f.uid)}>
              <Avatar uid={f.uid} name={f.nickname} />
              <div className="friend-main">
                <div className="friend-name">
                  {f.nickname}
                  <i className={`dot ${f.online ? 'on' : ''}`} />
                </div>
                <div className="friend-last">{preview(list.filter((m) => m.msgType !== MsgType.RED_PACKET_EVENT).at(-1))}</div>
              </div>
              {n > 0 && <span className="badge">{n}</span>}
            </li>
          );
        })}
      </ul>
    </aside>
  );
}
