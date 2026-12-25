// PayIM 演示模式 mock 后端。
// 模拟当前后端缺失的接口:注册/登录/好友、红包 HTTP 接口,以及一个讲 payim.v1 Protobuf 帧的 WebSocket 网关
// (鉴权/心跳/发消息/同步),使演示客户端无需真实后端也能跑通完整链路。
// 设置 PAY_SERVICE_URL 后,/api/pay/v1/* 会转发到真实 pay-service。
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import protobuf from 'protobufjs';
import { WebSocketServer } from 'ws';

const here = path.dirname(fileURLToPath(import.meta.url));
const PORT = Number(process.env.MOCK_PORT ?? 8787);
const SECRET = process.env.MOCK_JWT_SECRET ?? 'payim-demo-secret-change-me-32bytes!!';
const PAY_SERVICE_URL = process.env.PAY_SERVICE_URL ?? '';
const TOKEN_TTL_S = 2 * 3600;

// ---------- Protobuf(与 proto/im.proto 同一份定义) ----------
const root = protobuf.parse(fs.readFileSync(path.join(here, '../../proto/im.proto'), 'utf8')).root;
const Frame = root.lookupType('payim.v1.Frame');
const E = (name) => root.lookupEnum(`payim.v1.${name}`).values;
const MsgType = E('MsgType');
const ErrorCode = E('ErrorCode');
const ChatType = E('ChatType');
const PayEvent = root.lookupEnum('payim.v1.PayEventContent.Event').values;
const toObj = { longs: Number, enums: Number, defaults: true, oneofs: true };
const encode = (obj) => Frame.encode(Frame.fromObject(obj)).finish();
const decode = (buf) => Frame.toObject(Frame.decode(buf), toObj);

// ---------- JWT (HS256, 与 im-server 的 IM_JWT_DEV_HS256_SECRET 兼容) ----------
const b64u = (b) => Buffer.from(b).toString('base64url');
export function signJwt(claims, secret = SECRET) {
  const head = b64u(JSON.stringify({ alg: 'HS256', typ: 'JWT' }));
  const body = b64u(JSON.stringify(claims));
  const sig = crypto.createHmac('sha256', secret).update(`${head}.${body}`).digest('base64url');
  return `${head}.${body}.${sig}`;
}
export function verifyJwt(token, secret = SECRET) {
  const [h, b, s] = String(token ?? '').split('.');
  if (!h || !b || !s) return null;
  const expect = crypto.createHmac('sha256', secret).update(`${h}.${b}`).digest();
  const got = Buffer.from(s, 'base64url');
  if (got.length !== expect.length || !crypto.timingSafeEqual(got, expect)) return null;
  const claims = JSON.parse(Buffer.from(b, 'base64url').toString());
  if (!claims.exp || claims.exp * 1000 < Date.now()) return null;
  return claims;
}

// ---------- 内存数据 ----------
const users = new Map();
const addUser = (u) => users.set(u.uid, { balance: 100000, bot: false, ...u });
addUser({ uid: 1001, username: 'alice', password: '123456', nickname: 'Alice' });
addUser({ uid: 1002, username: 'bob', password: '123456', nickname: 'Bob' });
addUser({ uid: 1003, username: 'carol', password: '', nickname: 'Carol(演示机器人)', bot: true, balance: 500000 });
let nextUid = 2000;

const convs = new Map(); // convId -> { seq, msgs[] }
const conns = new Map(); // uid -> Set<ws>
const dedup = new Map(); // `${uid}:${clientMsgId}` -> ack
const packets = new Map(); // red_packet_id -> packet
const recharges = new Map(); // idempotency key -> response
let msgIdSeq = 7_000_000_000;
let idSeq = 1;

const convIdOf = (a, b) => `s:${Math.min(a, b)}:${Math.max(a, b)}`;
const convMembers = (id) => id.split(':').slice(1).map(Number);
const nowMs = () => Date.now();

// ---------- 红包(模拟支付层红包接口) ----------
function createPacket(senderUid, { toUid, amountCent, greeting }) {
  const sender = users.get(senderUid);
  if (!users.has(toUid) || toUid === senderUid) return { error: 'INVALID_REQUEST', message: '收件人无效' };
  if (!Number.isInteger(amountCent) || amountCent < 1 || amountCent > 20000_00)
    return { error: 'INVALID_REQUEST', message: '金额需在 0.01 ~ 20000 元' };
  if (sender.balance < amountCent) return { error: 'INSUFFICIENT_BALANCE', message: '余额不足' };
  sender.balance -= amountCent; // 冻结/扣款
  const id = `rp_${Date.now().toString(36)}${idSeq++}`;
  const p = {
    red_packet_id: id,
    pay_order_no: `PO${Date.now()}${idSeq}`,
    sender_uid: senderUid,
    to_uid: toUid,
    kind: 1,
    greeting: greeting || '恭喜发财,大吉大利',
    total_count: 1,
    total_amount_cent: amountCent,
    currency: 'CNY',
    expire_at_ms: nowMs() + 24 * 3600 * 1000,
    status: 'PAID', // PAID(待绑定消息) -> ACTIVE(已绑定) -> FINISHED
    msg_id: 0,
    claimed_amount_cent: 0,
  };
  packets.set(id, p);
  return { packet: p };
}

function claimPacket(uid, id) {
  const p = packets.get(id);
  if (!p) return { error: 'NOT_FOUND', message: '红包不存在' };
  if (p.to_uid !== uid) return { error: 'FORBIDDEN', message: '你不是该红包的接收人' };
  if (p.status === 'FINISHED') return { error: 'ALREADY_CLAIMED', message: '红包已被领取' };
  if (p.status !== 'ACTIVE') return { error: 'INVALID_STATE', message: '红包尚未发出' };
  if (p.expire_at_ms < nowMs()) return { error: 'EXPIRED', message: '红包已过期' };
  p.status = 'FINISHED';
  p.claimed_amount_cent = p.total_amount_cent;
  users.get(uid).balance += p.total_amount_cent;
  const convId = convIdOf(p.sender_uid, p.to_uid);
  // 支付层状态变化 -> 事件消息(sender_uid=0),与协议文档 8.3 一致
  for (const event of [PayEvent.CLAIMED, PayEvent.FINISHED]) {
    appendAndPush(convId, {
      senderUid: 0,
      toUid: p.sender_uid,
      msgType: MsgType.RED_PACKET_EVENT,
      content: {
        payEvent: {
          bizId: p.red_packet_id,
          event,
          actorUid: uid,
          amountCent: event === PayEvent.CLAIMED ? p.total_amount_cent : 0,
          refMsgId: p.msg_id,
          eventTimeMs: nowMs(),
        },
      },
    });
  }
  return { packet: p };
}

// ---------- 消息 ----------
function appendAndPush(convId, partial, clientMsgId = '') {
  const conv = convs.get(convId) ?? { seq: 0, msgs: [] };
  convs.set(convId, conv);
  const msg = {
    msgId: ++msgIdSeq,
    clientMsgId,
    convId,
    chatType: ChatType.SINGLE,
    seq: ++conv.seq,
    senderUid: 0,
    toUid: 0,
    groupId: 0,
    serverTimeMs: nowMs(),
    ...partial,
  };
  conv.msgs.push(msg);
  for (const uid of convMembers(convId)) {
    for (const ws of conns.get(uid) ?? []) send(ws, { reqId: 0, pushMsg: { msg } });
  }
  return msg;
}

function send(ws, obj) {
  if (ws.readyState === 1) ws.send(encode(obj));
}

function handleSend(ws, uid, reqId, req) {
  const ack = (code, message = '', extra = {}) =>
    send(ws, { reqId, sendMsgAck: { code, message, clientMsgId: req.clientMsgId, ...extra } });
  const key = `${uid}:${req.clientMsgId}`;
  if (!req.clientMsgId) return ack(ErrorCode.INVALID_ARGUMENT, 'client_msg_id 必填');
  if (dedup.has(key)) return ack(0, '', { ...dedup.get(key), duplicated: true });
  if (req.chatType !== ChatType.SINGLE || !users.has(req.toUid) || req.toUid === uid)
    return ack(ErrorCode.INVALID_ARGUMENT, '演示模式仅支持单聊');
  const content = req.content ?? {};
  const branch = { [MsgType.TEXT]: 'text', [MsgType.RED_PACKET]: 'redPacket' }[req.msgType];
  if (!branch || !content[branch]) return ack(ErrorCode.INVALID_ARGUMENT, '消息类型与内容不一致');

  let packet;
  if (req.msgType === MsgType.RED_PACKET) {
    // 对应协议 8.1 第 3 步:IM 层向支付层校验 pay_order_no 并原子绑定
    const rp = content.redPacket;
    packet = packets.get(rp.redPacketId);
    if (!packet || packet.pay_order_no !== rp.payOrderNo || packet.sender_uid !== uid || packet.status !== 'PAID')
      return ack(ErrorCode.PAY_ORDER_INVALID, '支付单不存在/未支付/已被使用');
    if (packet.total_amount_cent !== rp.totalAmountCent || packet.to_uid !== req.toUid)
      return ack(ErrorCode.PAY_ORDER_MISMATCH, '红包内容与支付单不一致');
  }
  const convId = convIdOf(uid, req.toUid);
  const msg = appendAndPush(
    convId,
    { senderUid: uid, toUid: req.toUid, msgType: req.msgType, content },
    req.clientMsgId,
  );
  if (packet) {
    packet.status = 'ACTIVE';
    packet.msg_id = msg.msgId;
  }
  const a = { msgId: msg.msgId, convId, seq: msg.seq, serverTimeMs: msg.serverTimeMs };
  dedup.set(key, a);
  ack(0, '', a);
  maybeBotReact(msg);
}

// 机器人 Carol:回声文本、含"红包"则回发红包、收到红包后自动领取
function maybeBotReact(msg) {
  const bot = users.get(msg.toUid);
  if (!bot?.bot) return;
  const userUid = msg.senderUid;
  setTimeout(() => {
    if (msg.msgType === MsgType.RED_PACKET) {
      const id = msg.content.redPacket.redPacketId;
      claimPacket(bot.uid, id);
      botSay(bot.uid, userUid, '谢谢老板!红包已收下 🧧');
    } else if (msg.content.text?.text?.includes('红包')) {
      const r = createPacket(bot.uid, { toUid: userUid, amountCent: 8888, greeting: '来自 Carol 的见面红包' });
      if (r.packet) {
        const p = r.packet;
        const m = appendAndPush(convIdOf(bot.uid, userUid), {
          senderUid: bot.uid,
          toUid: userUid,
          msgType: MsgType.RED_PACKET,
          content: {
            redPacket: {
              redPacketId: p.red_packet_id,
              payOrderNo: p.pay_order_no,
              kind: 1,
              greeting: p.greeting,
              totalCount: 1,
              totalAmountCent: p.total_amount_cent,
              currency: 'CNY',
              expireAtMs: p.expire_at_ms,
            },
          },
        });
        p.status = 'ACTIVE';
        p.msg_id = m.msgId;
      }
    } else {
      botSay(bot.uid, userUid, `收到:${msg.content.text.text}(发送含“红包”的消息试试)`);
    }
  }, 700);
}
const botSay = (from, to, text) =>
  appendAndPush(convIdOf(from, to), { senderUid: from, toUid: to, msgType: MsgType.TEXT, content: { text: { text, atUids: [] } } });

function handleSync(ws, uid, reqId, req) {
  const wanted = new Map(req.cursors.map((c) => [c.convId, c.localSeq]));
  const limit = Math.min(req.limitPerConv || 100, 500);
  const out = [];
  for (const [id, conv] of convs) {
    if (!convMembers(id).includes(uid)) continue;
    if (req.cursors.length && !wanted.has(id)) continue;
    const after = wanted.get(id) ?? 0;
    const msgs = conv.msgs.filter((m) => m.seq > after);
    out.push({
      convId: id,
      msgs: msgs.slice(0, limit),
      maxSeq: conv.seq,
      hasMore: msgs.length > limit,
      gapReset: false,
    });
  }
  send(ws, { reqId, syncResp: { convs: out, hasMoreConvs: false } });
}

// ---------- WebSocket ----------
const wss = new WebSocketServer({ noServer: true });
wss.on('connection', (ws) => {
  let uid = 0;
  const authTimer = setTimeout(() => ws.close(4001, 'auth timeout'), 5000);
  ws.on('message', (data, isBinary) => {
    if (!isBinary) return ws.close(2002, 'binary only');
    let f;
    try {
      f = decode(data);
    } catch {
      return send(ws, { reqId: 0, error: { code: ErrorCode.INVALID_ARGUMENT, message: 'bad frame' } });
    }
    if (f.body === 'ping') return send(ws, { reqId: f.reqId, pong: { clientTimeMs: f.ping.clientTimeMs, serverTimeMs: nowMs() } });
    if (f.body === 'authReq') {
      const claims = verifyJwt(f.authReq.token);
      const fail = (code, message, close) => {
        send(ws, { reqId: f.reqId, authResp: { code, message } });
        ws.close(close, message);
      };
      if (!claims || claims.aud !== 'payim-im') return fail(ErrorCode.AUTH_FAILED, 'invalid token', 4002);
      if (claims.did !== f.authReq.deviceId) return fail(ErrorCode.AUTH_FAILED, 'device mismatch', 4002);
      uid = Number(claims.sub);
      clearTimeout(authTimer);
      if (!conns.has(uid)) conns.set(uid, new Set());
      conns.get(uid).add(ws);
      return send(ws, {
        reqId: f.reqId,
        authResp: {
          code: 0,
          uid,
          serverTimeMs: nowMs(),
          heartbeatIntervalS: 25,
          sessionId: crypto.randomUUID(),
          tokenExpireAtMs: claims.exp * 1000,
        },
      });
    }
    if (!uid) return ws.close(4002, 'unauthenticated');
    if (f.body === 'sendMsgReq') return handleSend(ws, uid, f.reqId, f.sendMsgReq);
    if (f.body === 'syncReq') return handleSync(ws, uid, f.reqId, f.syncReq);
    // PushAck / ReadReceipt 等演示模式不处理
  });
  ws.on('close', () => {
    clearTimeout(authTimer);
    conns.get(uid)?.delete(ws);
  });
});

// ---------- HTTP ----------
const json = (res, status, body) => {
  res.writeHead(status, { 'content-type': 'application/json', 'access-control-allow-origin': '*' });
  res.end(JSON.stringify(body));
};
const readBody = (req) =>
  new Promise((resolve) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      try {
        resolve(JSON.parse(Buffer.concat(chunks).toString() || '{}'));
      } catch {
        resolve(null);
      }
    });
  });
const issue = (user, deviceId) => {
  const iat = Math.floor(nowMs() / 1000);
  const exp = iat + TOKEN_TTL_S;
  const token = signJwt({ sub: String(user.uid), iat, exp, jti: crypto.randomUUID(), aud: 'payim-im', did: deviceId });
  return { token, uid: user.uid, nickname: user.nickname, expire_at_ms: exp * 1000 };
};
const packetView = (p) => ({
  red_packet_id: p.red_packet_id,
  pay_order_no: p.pay_order_no,
  sender_uid: p.sender_uid,
  to_uid: p.to_uid,
  greeting: p.greeting,
  total_amount_cent: p.total_amount_cent,
  total_count: p.total_count,
  currency: p.currency,
  expire_at_ms: p.expire_at_ms,
  status: p.status,
  claimed_amount_cent: p.claimed_amount_cent,
});

async function proxyToPay(req, res, uid, url) {
  const body = ['GET', 'HEAD'].includes(req.method) ? undefined : JSON.stringify(await readBody(req));
  try {
    const r = await fetch(PAY_SERVICE_URL + url.pathname + url.search, {
      method: req.method,
      body,
      headers: {
        'content-type': 'application/json',
        authorization: req.headers.authorization,
        'x-user-id': String(uid), // pay-service 切到 JWT 鉴权前的兼容头
        ...(req.headers['idempotency-key'] ? { 'idempotency-key': req.headers['idempotency-key'] } : {}),
      },
    });
    res.writeHead(r.status, { 'content-type': r.headers.get('content-type') ?? 'application/json' });
    res.end(Buffer.from(await r.arrayBuffer()));
  } catch (e) {
    json(res, 502, { code: 'PAY_SERVICE_UNREACHABLE', message: String(e.message) });
  }
}

export const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://x');
  const p = url.pathname;
  if (req.method === 'OPTIONS') {
    res.writeHead(204, {
      'access-control-allow-origin': '*',
      'access-control-allow-headers': 'authorization,content-type,idempotency-key',
      'access-control-allow-methods': 'GET,POST,OPTIONS',
    });
    return res.end();
  }
  if (p === '/health') return json(res, 200, { ok: true, mode: 'mock', pay: PAY_SERVICE_URL || 'mock' });

  // 无需登录
  if (req.method === 'POST' && (p === '/api/auth/login' || p === '/api/auth/register')) {
    const b = await readBody(req);
    if (!b?.username || !b.device_id) return json(res, 400, { code: 'INVALID_REQUEST', message: '缺少用户名或 device_id' });
    const found = [...users.values()].find((u) => u.username === b.username);
    if (p.endsWith('register')) {
      if (found) return json(res, 409, { code: 'USERNAME_TAKEN', message: '用户名已存在' });
      if (!/^[a-z0-9_]{3,16}$/.test(b.username) || String(b.password ?? '').length < 6)
        return json(res, 400, { code: 'INVALID_REQUEST', message: '用户名 3-16 位小写字母数字,密码至少 6 位' });
      const u = { uid: nextUid++, username: b.username, password: b.password, nickname: b.nickname || b.username };
      addUser(u);
      return json(res, 200, issue(users.get(u.uid), b.device_id));
    }
    if (!found || found.bot || found.password !== b.password)
      return json(res, 401, { code: 'AUTH_FAILED', message: '用户名或密码错误' });
    return json(res, 200, issue(found, b.device_id));
  }

  // 需要 Bearer JWT
  const m = /^Bearer (.+)$/.exec(req.headers.authorization ?? '');
  const claims = m && verifyJwt(m[1]);
  if (!claims) return json(res, 401, { code: 'UNAUTHORIZED', message: 'token 无效或已过期' });
  const uid = Number(claims.sub);
  const me = users.get(uid);
  if (!me) return json(res, 401, { code: 'UNAUTHORIZED', message: '用户不存在' });

  if (req.method === 'GET' && p === '/api/me') return json(res, 200, { uid, nickname: me.nickname });
  if (req.method === 'GET' && p === '/api/friends') {
    const list = [...users.values()]
      .filter((u) => u.uid !== uid)
      .map((u) => ({ uid: u.uid, nickname: u.nickname, bot: u.bot, online: u.bot || (conns.get(u.uid)?.size ?? 0) > 0 }));
    return json(res, 200, list);
  }

  // 支付:配置了 PAY_SERVICE_URL 则转发真实 pay-service,否则本地模拟
  if (p.startsWith('/api/pay/v1/')) {
    if (PAY_SERVICE_URL) return proxyToPay(req, res, uid, url);
    if (req.method === 'GET' && p === '/api/pay/v1/balance') return json(res, 200, { userId: uid, balance: me.balance });
    if (req.method === 'POST' && p === '/api/pay/v1/recharges') {
      const key = req.headers['idempotency-key'];
      if (!key) return json(res, 400, { code: 'INVALID_REQUEST', message: '缺少 Idempotency-Key' });
      const b = await readBody(req);
      if (!b || !Number.isInteger(b.amount) || b.amount <= 0) return json(res, 400, { code: 'INVALID_REQUEST', message: '金额无效' });
      const k = `${uid}:${key}`;
      if (!recharges.has(k)) {
        me.balance += b.amount;
        recharges.set(k, { orderId: idSeq++, channel: b.channel ?? 'MOCK', channelTxn: `MOCK${Date.now()}`, kind: 'RECHARGE', amount: b.amount, status: 'SUCCESS' });
      }
      return json(res, 200, recharges.get(k));
    }
    return json(res, 404, { code: 'NOT_FOUND', message: '演示模式未模拟该支付接口' });
  }

  // 红包(pay-service 暂无 HTTP 接口,全部模拟)
  if (req.method === 'POST' && p === '/api/redpackets') {
    const b = await readBody(req);
    const r = createPacket(uid, { toUid: Number(b?.to_uid), amountCent: b?.total_amount_cent, greeting: String(b?.greeting ?? '').slice(0, 40) });
    return r.error ? json(res, 400, { code: r.error, message: r.message }) : json(res, 200, packetView(r.packet));
  }
  const rp = /^\/api\/redpackets\/([\w-]+)(\/claim)?$/.exec(p);
  if (rp) {
    if (req.method === 'POST' && rp[2]) {
      const r = claimPacket(uid, rp[1]);
      return r.error ? json(res, 400, { code: r.error, message: r.message }) : json(res, 200, packetView(r.packet));
    }
    if (req.method === 'GET' && !rp[2]) {
      const pk = packets.get(rp[1]);
      if (!pk || (pk.sender_uid !== uid && pk.to_uid !== uid)) return json(res, 404, { code: 'NOT_FOUND', message: '红包不存在' });
      return json(res, 200, packetView(pk));
    }
  }
  json(res, 404, { code: 'NOT_FOUND', message: `${req.method} ${p}` });
});

server.on('upgrade', (req, socket, head) => {
  if (new URL(req.url, 'http://x').pathname !== '/ws') return socket.destroy();
  wss.handleUpgrade(req, socket, head, (ws) => wss.emit('connection', ws, req));
});

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  server.listen(PORT, '127.0.0.1', () => {
    console.log(`[mock] http://127.0.0.1:${PORT}  ws://127.0.0.1:${PORT}/ws  pay=${PAY_SERVICE_URL || 'mock'}`);
    console.log('[mock] 演示账号:alice / bob,密码 123456;carol 为机器人');
  });
}
export { PORT, wss };
