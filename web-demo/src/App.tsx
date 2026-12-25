import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import * as api from './api';
import { ImClient } from './im';
import { MsgType, PayEvent } from './proto';
import type { ChatMessage, Friend, Session } from './types';
import { convIdOf } from './format';
import Login from './components/Login';
import Sidebar from './components/Sidebar';
import ChatWindow from './components/ChatWindow';

type Status = 'connecting' | 'online' | 'offline' | 'kicked';

const loadSession = (): Session | null => {
  try {
    const s = JSON.parse(sessionStorage.getItem('payim.session') ?? 'null') as Session | null;
    return s && s.expireAtMs > Date.now() ? s : null;
  } catch {
    return null;
  }
};

export default function App() {
  const [session, setSession] = useState<Session | null>(loadSession);
  if (session) api.setToken(session.token);

  const logout = useCallback(() => {
    sessionStorage.removeItem('payim.session');
    api.setToken('');
    setSession(null);
  }, []);

  if (!session) {
    return (
      <Login
        onDone={(s) => {
          sessionStorage.setItem('payim.session', JSON.stringify(s));
          api.setToken(s.token);
          setSession(s);
        }}
      />
    );
  }
  return <Main session={session} onLogout={logout} />;
}

function Main({ session, onLogout }: { session: Session; onLogout: () => void }) {
  const [friends, setFriends] = useState<Friend[]>([]);
  const [activeUid, setActiveUid] = useState<number | null>(null);
  const [messages, setMessages] = useState<Record<string, ChatMessage[]>>({});
  const [unread, setUnread] = useState<Record<string, number>>({});
  const [balance, setBalance] = useState<number | null>(null);
  const [status, setStatus] = useState<Status>('connecting');
  const [toast, setToast] = useState('');
  const client = useRef<ImClient | null>(null);
  const activeRef = useRef<number | null>(null);
  activeRef.current = activeUid;

  const notify = useCallback((t: string) => {
    setToast(t);
    setTimeout(() => setToast(''), 2600);
  }, []);

  const refreshBalance = useCallback(() => {
    api.getBalance().then(setBalance).catch(() => setBalance(null));
  }, []);

  useEffect(() => {
    api.getFriends().then((f) => {
      setFriends(f);
      setActiveUid((cur) => cur ?? f[0]?.uid ?? null);
    }).catch((e) => (e instanceof api.ApiError && e.status === 401 ? onLogout() : notify(e.message)));
    refreshBalance();
  }, [onLogout, notify, refreshBalance]);

  const ingest = useCallback(
    (m: ChatMessage) => {
      setMessages((prev) => {
        const list = (prev[m.convId] ?? []).filter((x) => x.key !== m.key && !(x.seq === 0 && x.clientMsgId === m.clientMsgId));
        list.push(m);
        list.sort((a, b) => (a.seq || Infinity) - (b.seq || Infinity));
        return { ...prev, [m.convId]: list };
      });
      const peer = m.convId.split(':').slice(1).map(Number).find((u) => u !== session.uid);
      if (m.senderUid !== session.uid && peer !== activeRef.current && m.msgType !== MsgType.RED_PACKET_EVENT) {
        setUnread((u) => ({ ...u, [m.convId]: (u[m.convId] ?? 0) + 1 }));
      }
      if (m.msgType === MsgType.RED_PACKET_EVENT && m.payEvent?.event === PayEvent.CLAIMED) refreshBalance();
    },
    [session.uid, refreshBalance],
  );

  useEffect(() => {
    const c = new ImClient(session.token, api.deviceId(), { onMessage: ingest, onStatus: setStatus });
    client.current = c;
    c.connect();
    return () => c.close();
  }, [session.token, ingest]);

  const select = (uid: number) => {
    setActiveUid(uid);
    setUnread((u) => ({ ...u, [convIdOf(session.uid, uid)]: 0 }));
  };

  const active = friends.find((f) => f.uid === activeUid) ?? null;
  const convId = active ? convIdOf(session.uid, active.uid) : '';
  const list = useMemo(() => messages[convId] ?? [], [messages, convId]);

  // 红包状态完全来自事件流:bizId -> 领取金额
  const claimed = useMemo(() => {
    const map: Record<string, number> = {};
    Object.values(messages).flat().forEach((m) => {
      if (m.payEvent?.event === PayEvent.CLAIMED) map[m.payEvent.bizId] = m.payEvent.amountCent;
    });
    return map;
  }, [messages]);

  const addPending = (m: ChatMessage) =>
    setMessages((prev) => ({ ...prev, [m.convId]: [...(prev[m.convId] ?? []), m] }));
  const markFailed = (cmid: string, cid: string) =>
    setMessages((prev) => ({ ...prev, [cid]: (prev[cid] ?? []).map((x) => (x.clientMsgId === cmid && x.seq === 0 ? { ...x, failed: true } : x)) }));

  const sendText = async (text: string) => {
    if (!active) return;
    const cmid = crypto.randomUUID();
    addPending({ key: `pending:${cmid}`, clientMsgId: cmid, msgId: 0, convId, seq: 0, senderUid: session.uid, msgType: MsgType.TEXT, text, timeMs: Date.now() });
    try {
      await client.current!.sendText(active.uid, text, cmid);
    } catch (e) {
      markFailed(cmid, convId);
      notify((e as Error).message);
    }
  };

  const sendRedPacket = async (amountCent: number, greeting: string) => {
    if (!active) return;
    // 协议 8.1:先调支付层创建红包(扣款),再经 WS 发送红包消息
    const rp = await api.createRedPacket(active.uid, amountCent, greeting);
    refreshBalance();
    const cmid = crypto.randomUUID();
    try {
      await client.current!.sendRedPacket(active.uid, rp, cmid);
    } catch (e) {
      notify(`红包消息发送失败:${(e as Error).message}`);
    }
  };

  const claim = async (id: string) => {
    try {
      const r = await api.claimRedPacket(id);
      notify(`已领取 ¥${(r.claimed_amount_cent / 100).toFixed(2)}`);
      refreshBalance();
    } catch (e) {
      notify((e as Error).message);
    }
  };

  const topUp = async () => {
    try {
      await api.recharge(100000);
      refreshBalance();
      notify('已充值 ¥1000.00');
    } catch (e) {
      notify((e as Error).message);
    }
  };

  return (
    <div className="app">
      <Sidebar
        session={session}
        friends={friends}
        activeUid={activeUid}
        unread={unread}
        messages={messages}
        balance={balance}
        status={status}
        onSelect={select}
        onTopUp={topUp}
        onLogout={onLogout}
      />
      <ChatWindow
        me={session.uid}
        peer={active}
        messages={list}
        claimed={claimed}
        onSend={sendText}
        onSendPacket={sendRedPacket}
        onClaim={claim}
        balance={balance}
        disabled={status !== 'online'}
      />
      {toast && <div className="toast">{toast}</div>}
    </div>
  );
}
