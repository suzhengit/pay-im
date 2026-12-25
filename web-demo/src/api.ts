import type { Friend, PacketView, Session } from './types';

export class ApiError extends Error {
  constructor(
    public status: number,
    public code: string,
    message: string,
  ) {
    super(message);
  }
}

let token = '';
export const setToken = (t: string) => {
  token = t;
};

async function call<T>(method: string, path: string, body?: unknown, headers: Record<string, string> = {}): Promise<T> {
  const res = await fetch(path, {
    method,
    headers: {
      'content-type': 'application/json',
      ...(token ? { authorization: `Bearer ${token}` } : {}),
      ...headers,
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new ApiError(res.status, data.code ?? 'ERROR', data.message ?? `HTTP ${res.status}`);
  return data as T;
}

export function deviceId(): string {
  let id = localStorage.getItem('payim.device_id');
  if (!id) {
    id = crypto.randomUUID();
    localStorage.setItem('payim.device_id', id);
  }
  return id;
}

interface AuthResult {
  token: string;
  uid: number;
  nickname: string;
  expire_at_ms: number;
}

export async function authenticate(mode: 'login' | 'register', username: string, password: string): Promise<Session> {
  const r = await call<AuthResult>('POST', `/api/auth/${mode}`, { username, password, device_id: deviceId() });
  return { token: r.token, uid: r.uid, nickname: r.nickname, expireAtMs: r.expire_at_ms };
}

// 【mock】好友列表
export const getFriends = () => call<Friend[]>('GET', '/api/friends');

// 【真实 pay-service 路径】余额、充值
export const getBalance = () => call<{ userId: number; balance: number }>('GET', '/api/pay/v1/balance').then((r) => r.balance);
export const recharge = (amountCent: number) =>
  call('POST', '/api/pay/v1/recharges', { channel: 'MOCK', amount: amountCent }, { 'Idempotency-Key': crypto.randomUUID() });

// 【mock】红包接口(pay-service 尚未实现)
export const createRedPacket = (toUid: number, totalAmountCent: number, greeting: string) =>
  call<PacketView>('POST', '/api/redpackets', { to_uid: toUid, total_amount_cent: totalAmountCent, greeting });
export const claimRedPacket = (id: string) => call<PacketView>('POST', `/api/redpackets/${id}/claim`);
