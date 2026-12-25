import assert from 'node:assert/strict';
import { after, before, test } from 'node:test';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import protobuf from 'protobufjs';
import WebSocket from 'ws';
import { server, wss } from './server.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = protobuf.parse(fs.readFileSync(path.join(here, '../../proto/im.proto'), 'utf8')).root;
const Frame = root.lookupType('payim.v1.Frame');
const toObj = { longs: Number, enums: Number, defaults: true, oneofs: true };

let base;
before(async () => {
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  base = `127.0.0.1:${server.address().port}`;
});
after(() => {
  wss.clients.forEach((c) => c.terminate());
  server.closeAllConnections();
  server.close();
});

const post = (p, body, token, headers = {}) =>
  fetch(`http://${base}${p}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', ...(token ? { authorization: `Bearer ${token}` } : {}), ...headers },
    body: JSON.stringify(body),
  }).then(async (r) => ({ status: r.status, body: await r.json() }));
const get = (p, token) =>
  fetch(`http://${base}${p}`, { headers: { authorization: `Bearer ${token}` } }).then(async (r) => ({ status: r.status, body: await r.json() }));

function wsClient(token, did) {
  const ws = new WebSocket(`ws://${base}/ws`);
  const frames = [];
  const waiters = [];
  ws.on('message', (d) => {
    const f = Frame.toObject(Frame.decode(d), toObj);
    const i = waiters.findIndex((w) => w.pred(f));
    if (i >= 0) waiters.splice(i, 1)[0].resolve(f);
    else frames.push(f);
  });
  const next = (pred) => {
    const i = frames.findIndex(pred);
    if (i >= 0) return Promise.resolve(frames.splice(i, 1)[0]);
    return new Promise((resolve, reject) => {
      waiters.push({ pred, resolve });
      setTimeout(() => reject(new Error('timeout')), 3000);
    });
  };
  const send = (o) => ws.send(Frame.encode(Frame.fromObject(o)).finish());
  const ready = new Promise((r) => ws.on('open', r)).then(async () => {
    send({ reqId: 1, authReq: { token, deviceId: did, platform: 'web' } });
    return next((f) => f.body === 'authResp');
  });
  return { ws, send, next, ready };
}

test('红包全链路:登录 → 扣款 → WS 绑定发送 → 领取 → 事件消息 → 余额', async () => {
  const a = (await post('/api/auth/login', { username: 'alice', password: '123456', device_id: 'd1' })).body;
  const b = (await post('/api/auth/login', { username: 'bob', password: '123456', device_id: 'd2' })).body;
  const ca = wsClient(a.token, 'd1');
  const cb = wsClient(b.token, 'd2');
  assert.equal((await ca.ready).authResp.code, 0);
  assert.equal((await cb.ready).authResp.code, 0);

  const before = (await get('/api/pay/v1/balance', a.token)).body.balance;
  const rp = (await post('/api/redpackets', { to_uid: b.uid, total_amount_cent: 888, greeting: 'hi' }, a.token)).body;
  assert.equal((await get('/api/pay/v1/balance', a.token)).body.balance, before - 888);

  ca.send({ reqId: 2, sendMsgReq: { clientMsgId: 'c1', chatType: 1, toUid: b.uid, msgType: 20, content: { redPacket: { redPacketId: rp.red_packet_id, payOrderNo: rp.pay_order_no, totalAmountCent: 888, greeting: 'hi', totalCount: 1 } } } });
  const ack = await ca.next((f) => f.body === 'sendMsgAck');
  assert.equal(ack.sendMsgAck.code, 0);
  assert.equal(ack.sendMsgAck.seq, 1);
  const push = await cb.next((f) => f.body === 'pushMsg');
  assert.equal(push.pushMsg.msg.content.redPacket.redPacketId, rp.red_packet_id);

  // 同一支付单不能再绑定第二条消息
  ca.send({ reqId: 3, sendMsgReq: { clientMsgId: 'c2', chatType: 1, toUid: b.uid, msgType: 20, content: { redPacket: { redPacketId: rp.red_packet_id, payOrderNo: rp.pay_order_no, totalAmountCent: 888 } } } });
  assert.equal((await ca.next((f) => f.reqId === 3)).sendMsgAck.code, 4001);

  // 发送者不能领自己的红包;收件人领取成功且只能领一次
  assert.equal((await post(`/api/redpackets/${rp.red_packet_id}/claim`, {}, a.token)).status, 400);
  const claim = await post(`/api/redpackets/${rp.red_packet_id}/claim`, {}, b.token);
  assert.equal(claim.body.claimed_amount_cent, 888);
  assert.equal((await post(`/api/redpackets/${rp.red_packet_id}/claim`, {}, b.token)).status, 400);
  const ev = await ca.next((f) => f.body === 'pushMsg' && f.pushMsg.msg.msgType === 22);
  assert.equal(ev.pushMsg.msg.senderUid, 0);
  assert.equal(ev.pushMsg.msg.content.payEvent.event, 1);
  assert.equal(String(ev.pushMsg.msg.content.payEvent.refMsgId), String(ack.sendMsgAck.msgId));
  ca.ws.close();
  cb.ws.close();
});

test('文本消息幂等:相同 client_msg_id 返回 duplicated', async () => {
  const a = (await post('/api/auth/login', { username: 'alice', password: '123456', device_id: 'd1' })).body;
  const c = wsClient(a.token, 'd1');
  await c.ready;
  const req = { clientMsgId: 'dup-1', chatType: 1, toUid: 1002, msgType: 1, content: { text: { text: 'x' } } };
  c.send({ reqId: 5, sendMsgReq: req });
  const first = await c.next((f) => f.reqId === 5);
  c.send({ reqId: 6, sendMsgReq: req });
  const second = await c.next((f) => f.reqId === 6);
  assert.equal(second.sendMsgAck.duplicated, true);
  assert.equal(second.sendMsgAck.seq, first.sendMsgAck.seq);
  c.ws.close();
});

test('鉴权:坏 token、device 不一致被拒绝;HTTP 无 token 返回 401', async () => {
  const a = (await post('/api/auth/login', { username: 'alice', password: '123456', device_id: 'd1' })).body;
  assert.equal((await (async () => { const c = wsClient('bad.token.x', 'd1'); return c.ready; })()).authResp.code, 1001);
  assert.equal((await (async () => { const c = wsClient(a.token, 'other'); return c.ready; })()).authResp.code, 1001);
  assert.equal((await get('/api/friends', 'nope')).status, 401);
  assert.equal((await post('/api/auth/login', { username: 'alice', password: 'wrong', device_id: 'd' })).status, 401);
});
