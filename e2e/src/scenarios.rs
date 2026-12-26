//! 补充场景(群红包、拼手气/普通/专属、转账、过期退回、对账差错、消息面)。
//! 由 main.rs 在基础链路之后调用;共用 Client / Http / Report。

use std::process::Command;

use futures_util::future::join_all;
use im_server::proto::pay_event_content::Event as PEvent;
use im_server::proto::sync_req::ConvCursor;
use im_server::proto::{
    Message, PayEventContent, ReadReceiptReq, RecallReq, SyncReq, TransferContent,
};

use super::*;

const T5: Duration = Duration::from_secs(5);
const T15: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------- 辅助

impl Http {
    async fn pay_k(&self, method: &str, uid: u64, path: &str, key: &str, body: Option<Value>) -> (u16, Value) {
        let url = format!("{}/api/pay/v1{path}", self.cfg.pay);
        let mut r = if method == "GET" { self.c.get(url) } else { self.c.post(url) };
        r = r.bearer_auth(token(&self.cfg.secret, uid, "payim-pay")).header("Idempotency-Key", key);
        if let Some(b) = body {
            r = r.json(&b);
        }
        let resp = r.send().await.unwrap();
        let s = resp.status().as_u16();
        (s, resp.json().await.unwrap_or(Value::Null))
    }

    async fn im(&self, method: &str, uid: u64, path: &str, body: Option<Value>) -> (u16, Value) {
        let url = format!("{}{path}", self.cfg.im_http);
        let mut r = match method {
            "GET" => self.c.get(url),
            "DELETE" => self.c.delete(url),
            _ => self.c.post(url),
        };
        r = r.bearer_auth(token(&self.cfg.secret, uid, "payim-im"));
        if let Some(b) = body {
            r = r.json(&b);
        }
        let resp = r.send().await.unwrap();
        let s = resp.status().as_u16();
        (s, resp.json().await.unwrap_or(Value::Null))
    }

    /// pay-service 内部接口(带 X-Internal-Key 的 POST)。
    async fn pay_internal(&self, path: &str) -> (u16, Value) {
        let resp = self
            .c
            .post(format!("{}{path}", self.cfg.pay))
            .header("X-Internal-Key", &self.cfg.pay_key)
            .send()
            .await
            .unwrap();
        let s = resp.status().as_u16();
        (s, resp.json().await.unwrap_or(Value::Null))
    }

    async fn fund(&self, uid: u64, amount: i64) {
        let (s, b) = self.pay("POST", uid, "/recharges", Some(json!({"channel": "SIM", "amount": amount}))).await;
        assert_eq!(s, 200, "recharge {b}");
    }

    /// 日终对账,返回 (HTTP 状态, 报表 JSON)。每次用不同的 bizDate,避免同日重跑的限制。
    async fn recon(&self, date: &str) -> (u16, Value) {
        self.pay_internal(&format!("/internal/reconcile/run?bizDate={date}")).await
    }

    async fn expire_run(&self) -> (u16, Value) {
        self.pay_internal("/internal/v1/expire/run").await
    }
}

/// 在 PostgreSQL 容器里执行 SQL(pay schema),返回 stdout。失败直接 panic。
fn psql(sql: &str) -> String {
    let container = env("E2E_PG_CONTAINER", "payim-e2e-postgres-1");
    let out = Command::new("docker")
        .args(["exec", "-i", &container, "psql", "-U", "payim", "-d", "payim", "-v", "ON_ERROR_STOP=1", "-At", "-c"])
        .arg(format!("SET search_path=pay; {sql}"))
        .output()
        .expect("run docker exec psql");
    assert!(out.status.success(), "psql failed: {sql}\n{}", String::from_utf8_lossy(&out.stderr));
    // 多条语句时 -c 只输出最后一条的结果;SET 的 "SET" 行不会出现在 -At 输出里
    // psql 会把 SET 的命令标签 "SET" 作为第一行输出,去掉
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().skip_while(|l| *l == "SET").collect::<Vec<_>>().join("\n").trim().to_string()
}

fn psql_i64(sql: &str) -> i64 {
    let s = psql(sql);
    s.lines().last().unwrap_or("").trim().parse().unwrap_or_else(|_| panic!("not a number: {s:?} for {sql}"))
}

enum Tgt {
    Single(u64),
    Group(u64),
}

fn rp_msg(cid: &str, t: Tgt, rp: &Value, kind: Kind, count: u32, amount: i64, exclusive: u64) -> SendMsgReq {
    let (chat_type, to_uid, group_id) = match t {
        Tgt::Single(u) => (ChatType::Single, u, 0),
        Tgt::Group(g) => (ChatType::Group, 0, g),
    };
    SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: chat_type as i32,
        to_uid,
        group_id,
        msg_type: MsgType::RedPacket as i32,
        content: Some(MsgContent {
            content: Some(Content::RedPacket(RedPacketContent {
                red_packet_id: rp["id"].to_string(),
                pay_order_no: rp["payOrderNo"].as_str().unwrap().into(),
                kind: kind as i32,
                greeting: "e2e".into(),
                total_count: count,
                total_amount_cent: amount,
                currency: "CNY".into(),
                exclusive_uid: exclusive,
                ..Default::default()
            })),
        }),
        ..Default::default()
    }
}

fn tf_msg(cid: &str, t: Tgt, tf: &Value, to: u64, amount: i64) -> SendMsgReq {
    let (chat_type, to_uid, group_id) = match t {
        Tgt::Single(u) => (ChatType::Single, u, 0),
        Tgt::Group(g) => (ChatType::Group, 0, g),
    };
    SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: chat_type as i32,
        to_uid,
        group_id,
        msg_type: MsgType::Transfer as i32,
        content: Some(MsgContent {
            content: Some(Content::Transfer(TransferContent {
                transfer_id: tf["id"].to_string(),
                pay_order_no: tf["payOrderNo"].as_str().unwrap().into(),
                amount_cent: amount,
                currency: "CNY".into(),
                remark: "e2e".into(),
                to_uid: to,
                ..Default::default()
            })),
        }),
        ..Default::default()
    }
}

fn group_text(cid: &str, gid: u64, text: &str) -> SendMsgReq {
    SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: ChatType::Group as i32,
        group_id: gid,
        msg_type: MsgType::Text as i32,
        content: Some(MsgContent { content: Some(Content::Text(TextContent { text: text.into(), at_uids: vec![] })) }),
        ..Default::default()
    }
}

fn pay_event(m: &Message) -> Option<&PayEventContent> {
    match m.content.as_ref()?.content.as_ref()? {
        Content::PayEvent(p) => Some(p),
        _ => None,
    }
}

/// 是否是 (msg_type, biz_id, event) 的支付事件消息。
fn is_ev(m: &Message, mt: MsgType, biz: &Value, ev: PEvent) -> bool {
    m.msg_type == mt as i32
        && pay_event(m).is_some_and(|p| p.biz_id == biz.to_string() && p.event == ev as i32)
}

fn count_ev(cl: &Client, mt: MsgType, biz: &Value, ev: PEvent) -> usize {
    cl.pushes.iter().filter(|m| is_ev(m, mt, biz, ev)).count()
}

fn is_rp_msg(m: &Message) -> bool {
    m.msg_type == MsgType::RedPacket as i32
}

async fn sync_conv(cl: &mut Client, cursors: Vec<(&str, u64)>) -> im_server::proto::SyncResp {
    let req = SyncReq {
        cursors: cursors.into_iter().map(|(c, s)| ConvCursor { conv_id: c.into(), local_seq: s }).collect(),
        limit_per_conv: 0,
    };
    match cl.request(Body::SyncReq(req)).await {
        Body::SyncResp(s) => s,
        other => panic!("expected SyncResp, got {other:?}"),
    }
}

async fn recall(cl: &mut Client, conv: &str, msg_id: u64) -> im_server::proto::RecallAck {
    match cl.request(Body::RecallReq(RecallReq { conv_id: conv.into(), msg_id })).await {
        Body::RecallAck(a) => a,
        other => panic!("expected RecallAck, got {other:?}"),
    }
}

async fn read(cl: &mut Client, conv: &str, seq: u64) -> im_server::proto::ReadReceiptAck {
    match cl.request(Body::ReadReq(ReadReceiptReq { conv_id: conv.into(), read_seq: seq })).await {
        Body::ReadAck(a) => a,
        other => panic!("expected ReadAck, got {other:?}"),
    }
}

async fn unread(h: &Http, uid: u64, conv: &str) -> Option<u64> {
    let (_, b) = h.im("GET", uid, "/v1/conversations", None).await;
    b["conversations"].as_array()?.iter().find(|c| c["conv_id"] == conv).and_then(|c| c["unread"].as_u64())
}

fn diffs_of(rep: &Value, ty: &str) -> Vec<Value> {
    rep["diffs"].as_array().map(|a| a.iter().filter(|d| d["diffType"] == ty).cloned().collect()).unwrap_or_default()
}

fn is_ok(a: &im_server::proto::SendMsgAck) -> bool {
    a.code == ErrorCode::Ok as i32
}

// ---------------------------------------------------------------- 入口

pub async fn run(h: &Http, r: &mut Report) {
    let suffix = (now_ns() / 1000 % 1_000_000) as u64;
    let base = 20_000_000 + suffix * 100;
    println!("\n==== 补充场景 base uid = {base} ====");
    group_red_packets(h, r, base).await;
    single_red_packets(h, r, base + 20).await;
    transfers(h, r, base + 30).await;
    expiry(h, r, base + 40).await;
    messaging(h, r, base + 60).await;
    reconcile_faults(h, r, base + 80).await;
}

// ---------------------------------------------------------------- (1) 群红包

async fn group_red_packets(h: &Http, r: &mut Report, base: u64) {
    println!("\n-- (1) 群红包 --");
    let s = base;
    let members: Vec<u64> = (1..=6).map(|i| base + i).collect();
    let outsider = base + 7;
    h.fund(s, 100_000).await;
    let (st, g) = h.im("POST", s, "/v1/groups", Some(json!({"name": "e2e-group", "member_uids": members}))).await;
    let gid = g["group_id"].as_u64().unwrap_or(0);
    let conv = g["conv_id"].as_str().unwrap_or("").to_string();
    r.check("创建群 200,成员 = 发送者 + 6 人", st == 200 && g["members"].as_array().map_or(0, |a| a.len()) == 7, (&st, &g));
    let (_, g2) = h.im("POST", s, "/v1/groups", Some(json!({"name": "e2e-other", "member_uids": [members[0]]}))).await;
    let gid2 = g2["group_id"].as_u64().unwrap();

    let mut cs = Client::connect(&h.cfg, s).await;
    let mut cms = Vec::new();
    for m in &members {
        cms.push(Client::connect(&h.cfg, *m).await);
    }

    // 非群成员不能往这个群发红包
    h.fund(outsider, 5_000).await;
    let (st, b) = h.pay("POST", outsider, "/red-packets", Some(json!({"conversationId": conv, "kind": "RANDOM", "totalAmount": 1000, "count": 2}))).await;
    r.check("非群成员往群里创建红包被拒(403)", st == 403, (&st, &b));
    // 参数校验
    let (st, b) = h.pay("POST", s, "/red-packets", Some(json!({"conversationId": conv, "kind": "RANDOM", "totalAmount": 3, "count": 5}))).await;
    r.check("总额小于个数(每份不足 1 分)被拒(4xx)", (400..500).contains(&st), (&st, &b));
    let (st, b) = h.pay("POST", s, "/red-packets", Some(json!({"conversationId": conv, "kind": "EXCLUSIVE", "totalAmount": 1000, "count": 1}))).await;
    r.check("专属红包(EXCLUSIVE)不存在:创建被拒 400", st == 400, (&st, &b));

    // 拼手气群红包 100.00 元 x 5 份
    let total = 10_000i64;
    let s_before = h.balance(s).await;
    let (st, rp) = h.pay("POST", s, "/red-packets", Some(json!({"conversationId": conv, "kind": "RANDOM", "totalAmount": total, "count": 5}))).await;
    r.check("S 创建拼手气群红包 200,冻结 10000 分", st == 200 && rp["kind"] == "RANDOM" && s_before - h.balance(s).await == total, (&st, &rp));
    let rid = rp["id"].clone();

    // IM 绑定的各类拒绝(这些失败不会占用绑定)
    let a = cs.send_msg(rp_msg("g1-bad-kind", Tgt::Group(gid), &rp, Kind::Fixed, 5, total, 0)).await;
    r.check("绑定:类型与红包不一致(FIXED vs RANDOM)被拒 4002", a.code == ErrorCode::PayOrderMismatch as i32, &a);
    let a = cs.send_msg(rp_msg("g1-bad-cnt", Tgt::Group(gid), &rp, Kind::Random, 3, total, 0)).await;
    r.check("绑定:个数不一致被拒 4002", a.code == ErrorCode::PayOrderMismatch as i32, &a);
    let a = cs.send_msg(rp_msg("g1-bad-amt", Tgt::Group(gid), &rp, Kind::Random, 5, total + 1, 0)).await;
    r.check("绑定:金额不一致被拒 4002", a.code == ErrorCode::PayOrderMismatch as i32, &a);
    let a = cs.send_msg(rp_msg("g1-bad-conv", Tgt::Group(gid2), &rp, Kind::Random, 5, total, 0)).await;
    r.check("绑定:发到别的群(会话不一致)被拒 4002", a.code == ErrorCode::PayOrderMismatch as i32, &a);
    let a = cs.send_msg(rp_msg("g1-excl", Tgt::Group(gid), &rp, Kind::Random, 5, total, members[0])).await;
    r.check("专属红包(exclusive_uid 非 0)被拒 4002", a.code == ErrorCode::PayOrderMismatch as i32, &a);
    let a = cms[0].send_msg(rp_msg("g1-steal", Tgt::Group(gid), &rp, Kind::Random, 5, total, 0)).await;
    r.check("绑定:非红包创建人发这个红包被拒 4001", a.code == ErrorCode::PayOrderInvalid as i32, &a);

    // 正式发送
    let ack = cs.send_msg(rp_msg("g1-ok", Tgt::Group(gid), &rp, Kind::Random, 5, total, 0)).await;
    r.check("S 在群里发红包消息被接受(bind 成功)", is_ok(&ack) && ack.conv_id == conv, &ack);
    let mut got = 0;
    for cl in cms.iter_mut() {
        if cl.wait_push(T5, |m| is_rp_msg(m) && m.msg_id == ack.msg_id).await.is_some() {
            got += 1;
        }
    }
    r.check("6 个群成员都收到红包消息推送", got == 6, got);
    let again = cs.send_msg(rp_msg("g1-ok", Tgt::Group(gid), &rp, Kind::Random, 5, total, 0)).await;
    r.check("同一 client_msg_id 重发:返回首次结果(duplicated)且不再绑定", is_ok(&again) && again.duplicated && again.msg_id == ack.msg_id, &again);
    let rc = recall(&mut cs, &conv, ack.msg_id).await;
    r.check("红包消息不可撤回 RECALL_FORBIDDEN(3002)", rc.code == ErrorCode::RecallForbidden as i32, &rc);

    // 6 个成员 + 1 个非成员并发抢 5 份
    let before: Vec<i64> = join_all(members.iter().map(|m| h.balance(*m))).await;
    let claim_path = format!("/red-packets/{rid}/claim");
    let mut futs = Vec::new();
    for m in members.iter().chain(std::iter::once(&outsider)) {
        futs.push(h.pay("POST", *m, &claim_path, None));
    }
    let res = join_all(futs).await;
    let (out_res, mem_res) = (res.last().unwrap(), &res[..6]);
    r.check("非群成员并发抢被拒(403)", out_res.0 == 403, out_res);
    let wins: Vec<&(u16, Value)> = mem_res.iter().filter(|x| x.0 == 200).collect();
    let losers = mem_res.iter().filter(|x| x.0 != 200).count();
    r.check("6 个成员抢 5 份:恰好 5 人成功、1 人被拒(无超发)", wins.len() == 5 && losers == 1 && mem_res.iter().filter(|x| x.0 != 200).all(|x| x.0 == 409), mem_res);
    let sum: i64 = wins.iter().map(|x| x.1["amount"].as_i64().unwrap()).sum();
    r.check("5 份金额之和 = 红包总额 10000 且每份 >= 1 分", sum == total && wins.iter().all(|x| x.1["amount"].as_i64().unwrap() >= 1), sum);
    let after: Vec<i64> = join_all(members.iter().map(|m| h.balance(*m))).await;
    let gained: i64 = before.iter().zip(&after).map(|(b, a)| a - b).sum();
    r.check("总额守恒:成员余额增量合计 = 10000,发送者 -10000", gained == total && s_before - h.balance(s).await == total, (gained, s_before));
    r.check("中间户余额归零(PostgreSQL 直查)", psql_i64(&format!("SELECT balance FROM account WHERE owner_type='RP_ESCROW' AND owner_id={rid}")) == 0, "");
    let (_, d) = h.pay("GET", s, &format!("/red-packets/{rid}"), None).await;
    r.check("红包状态 FINISHED、剩余 0 份 0 分", d["status"] == "FINISHED" && d["remainingCount"] == 0 && d["remainingAmount"] == 0, &d);
    let (_, cl) = h.pay("GET", s, &format!("/red-packets/{rid}/claims"), None).await;
    let csum: i64 = cl["claims"].as_array().unwrap().iter().map(|c| c["amount"].as_i64().unwrap()).sum();
    r.check("领取记录 5 条,合计 10000", cl["claims"].as_array().unwrap().len() == 5 && csum == total, &cl);
    let (st, _) = h.pay("GET", outsider, &format!("/red-packets/{rid}"), None).await;
    r.check("非成员查红包详情 404", st == 404, st);

    // 领完后再抢
    let loser = members.iter().zip(mem_res).find(|(_, x)| x.0 != 200).map(|(m, _)| *m).unwrap();
    let (st, b) = h.pay("POST", loser, &format!("/red-packets/{rid}/claim"), None).await;
    r.check("领完后,没抢到的成员再抢被拒(409)", st == 409, (&st, &b));
    let (st, b) = h.pay("POST", s, &format!("/red-packets/{rid}/claim"), None).await;
    r.check("领完后,发送者(群成员)再抢被拒(409)", st == 409, (&st, &b));
    let winner = members.iter().zip(mem_res).find(|(_, x)| x.0 == 200).map(|(m, _)| *m).unwrap();
    let wb = h.balance(winner).await;
    let (st, b) = h.pay("POST", winner, &format!("/red-packets/{rid}/claim"), None).await;
    r.check("领完后,已领成员重复抢:不再入账(幂等或拒绝)", ((st == 200 && b["firstTime"] == false) || st == 409) && h.balance(winner).await == wb, (&st, &b));

    // 事件:5 条 CLAIMED + 1 条 FINISHED 进群会话(经 outbox + NATS)
    let fin = cs.wait_push(T15, |m| is_ev(m, MsgType::RedPacketEvent, &rid, PEvent::Finished)).await;
    cs.drain(Duration::from_millis(1500)).await;
    let claimed = count_ev(&cs, MsgType::RedPacketEvent, &rid, PEvent::Claimed);
    r.check("群会话收到 FINISHED 事件 1 条、CLAIMED 事件 5 条(无重复)", fin.is_some() && claimed == 5, (fin.is_some(), claimed));
    let fin2 = cms[0].wait_push(T5, |m| is_ev(m, MsgType::RedPacketEvent, &rid, PEvent::Finished)).await;
    r.check("普通群成员也收到 FINISHED 事件", fin2.is_some(), "");

    // 普通(等额)群红包 30.00 元 x 3
    let sb = h.balance(s).await;
    let (_, rp2) = h.pay("POST", s, "/red-packets", Some(json!({"conversationId": conv, "kind": "FIXED", "totalAmount": 3000, "count": 3}))).await;
    let a = cs.send_msg(rp_msg("g2-ok", Tgt::Group(gid), &rp2, Kind::Fixed, 3, 3000, 0)).await;
    r.check("普通(FIXED)群红包创建并发送成功", is_ok(&a) && rp2["kind"] == "FIXED", (&a, &rp2));
    let mut amts = Vec::new();
    for m in &members[..3] {
        let (st, c) = h.pay("POST", *m, &format!("/red-packets/{}/claim", rp2["id"]), None).await;
        amts.push((st, c["amount"].as_i64().unwrap_or(-1)));
    }
    r.check("普通红包 3 人各得 1000 分", amts.iter().all(|x| x.0 == 200 && x.1 == 1000), &amts);
    let (st, _) = h.pay("POST", members[3], &format!("/red-packets/{}/claim", rp2["id"]), None).await;
    r.check("普通红包第 4 人被拒(409)", st == 409, st);
    r.check("发送者余额 -3000", sb - h.balance(s).await == 3000, sb);

    // 退群后不能再抢:成员资格每次实时查询
    let (_, rp3) = h.pay("POST", s, "/red-packets", Some(json!({"conversationId": conv, "kind": "FIXED", "totalAmount": 2000, "count": 2}))).await;
    let (st, _) = h.im("DELETE", s, &format!("/v1/groups/{gid}/members/{}", members[5]), None).await;
    let (st2, b) = h.pay("POST", members[5], &format!("/red-packets/{}/claim", rp3["id"]), None).await;
    r.check("被移出群的成员领取被拒(实时成员关系)", st == 200 && st2 == 403, (&st, &st2, &b));
    let (st, _) = h.pay("POST", members[4], &format!("/red-packets/{}/claim", rp3["id"]), None).await;
    r.check("仍在群里的成员可以领", st == 200, st);
}

// ---------------------------------------------------------------- (2) 单聊红包:拼手气 / 普通 / 专属

async fn single_red_packets(h: &Http, r: &mut Report, base: u64) {
    println!("\n-- (2) 单聊红包(拼手气 / 普通 / 专属) --");
    let (a, b, c) = (base, base + 1, base + 2);
    let conv = format!("s:{}:{}", a.min(b), a.max(b));
    h.fund(a, 50_000).await;
    let mut ca = Client::connect(&h.cfg, a).await;
    let mut cb = Client::connect(&h.cfg, b).await;

    let (st, bd) = h.pay("POST", a, "/red-packets", Some(json!({"conversationId": conv, "kind": "FIXED", "totalAmount": 1000, "count": 2}))).await;
    r.check("单聊红包个数 > 1 被拒 400", st == 400, (&st, &bd));
    let (st, bd) = h.pay("POST", c, "/red-packets", Some(json!({"conversationId": conv, "kind": "FIXED", "totalAmount": 1000, "count": 1}))).await;
    r.check("非该单聊成员创建红包被拒 403", st == 403, (&st, &bd));

    // 单聊拼手气:1 份,金额 = 总额
    let b0 = h.balance(b).await;
    let (_, rp) = h.pay("POST", a, "/red-packets", Some(json!({"conversationId": conv, "kind": "RANDOM", "totalAmount": 777, "count": 1}))).await;
    let ack = ca.send_msg(rp_msg("s-rnd", Tgt::Single(b), &rp, Kind::Random, 1, 777, 0)).await;
    r.check("单聊拼手气红包发送成功", is_ok(&ack) && cb.wait_push(T5, |m| is_rp_msg(m)).await.is_some(), &ack);
    let (st, bd) = h.pay("POST", a, &format!("/red-packets/{}/claim", rp["id"]), None).await;
    r.check("单聊里发送者不能抢自己的红包(403)", st == 403, (&st, &bd));
    let (st, bd) = h.pay("POST", c, &format!("/red-packets/{}/claim", rp["id"]), None).await;
    r.check("第三人抢单聊红包被拒(403)", st == 403, (&st, &bd));
    let (st, bd) = h.pay("POST", b, &format!("/red-packets/{}/claim", rp["id"]), None).await;
    r.check("对方抢到 777 分", st == 200 && bd["amount"] == 777 && h.balance(b).await - b0 == 777, (&st, &bd));
    let ev = ca.wait_push(T15, |m| is_ev(m, MsgType::RedPacketEvent, &rp["id"], PEvent::Claimed)).await;
    r.check("发送者收到被领取事件(金额 777,领取人 = B)", ev.as_ref().and_then(pay_event).is_some_and(|p| p.amount_cent == 777 && p.actor_uid == b), &ev.map(|m| m.msg_id));

    // 专属红包:没有这个类型;用"单聊 + 1 份"表达指定对方,并确认 exclusive_uid / kind=3 被拒
    let (_, rp2) = h.pay("POST", a, "/red-packets", Some(json!({"conversationId": conv, "kind": "FIXED", "totalAmount": 500, "count": 1}))).await;
    let ack = ca.send_msg(rp_msg("s-excl", Tgt::Single(b), &rp2, Kind::Fixed, 1, 500, b)).await;
    r.check("专属红包(exclusive_uid=B)被拒 4002;专属红包类型未实现", ack.code == ErrorCode::PayOrderMismatch as i32, &ack);
    let mut raw = rp_msg("s-kind3", Tgt::Single(b), &rp2, Kind::Fixed, 1, 500, 0);
    if let Some(Content::RedPacket(x)) = raw.content.as_mut().and_then(|c| c.content.as_mut()) {
        x.kind = 3; // 旧 EXCLUSIVE 编号,已 reserved
    }
    let ack = ca.send_msg(raw).await;
    r.check("旧 EXCLUSIVE(kind=3)被拒 4002", ack.code == ErrorCode::PayOrderMismatch as i32, &ack);
    let ack = ca.send_msg(rp_msg("s-fix", Tgt::Single(b), &rp2, Kind::Fixed, 1, 500, 0)).await;
    r.check("单聊普通红包发送成功", is_ok(&ack), &ack);
    let (st, bd) = h.pay("POST", b, &format!("/red-packets/{}/claim", rp2["id"]), None).await;
    r.check("对方抢到 500 分", st == 200 && bd["amount"] == 500, (&st, &bd));
    let (st, bd) = h.pay("POST", b, &format!("/red-packets/{}/claim", rp2["id"]), None).await;
    r.check("重复抢:幂等不再入账(firstTime=false)或 409", (st == 200 && bd["firstTime"] == false) || st == 409, (&st, &bd));
}

// ---------------------------------------------------------------- (3) 转账端到端

async fn transfers(h: &Http, r: &mut Report, base: u64) {
    println!("\n-- (3) 转账 --");
    let (a, b, c) = (base, base + 1, base + 2);
    let conv = format!("s:{}:{}", a.min(b), a.max(b));
    h.fund(a, 50_000).await;
    let mut ca = Client::connect(&h.cfg, a).await;
    let mut cb = Client::connect(&h.cfg, b).await;
    let a0 = h.balance(a).await;

    let key = format!("tf-idem-{}", now_ns());
    let (st, t) = h.pay_k("POST", a, "/transfers", &key, Some(json!({"toUserId": b, "amount": 5000}))).await;
    r.check("A 向 B 发起转账 200,状态 PENDING_CONFIRM,带 payOrderNo=TF<id>", st == 200 && t["status"] == "PENDING_CONFIRM" && t["payOrderNo"] == format!("TF{}", t["id"]), (&st, &t));
    r.check("待确认:A 余额 -5000,B 余额不变(资金在转账中间户)", a0 - h.balance(a).await == 5000 && h.balance(b).await == 0, a0);
    let (st, t2) = h.pay_k("POST", a, "/transfers", &key, Some(json!({"toUserId": b, "amount": 5000}))).await;
    r.check("重复请求(同幂等键)返回同一笔,不重复扣款", st == 200 && t2["id"] == t["id"] && a0 - h.balance(a).await == 5000, (&st, &t2));
    let (st, t3) = h.pay_k("POST", a, "/transfers", &key, Some(json!({"toUserId": b, "amount": 6000}))).await;
    r.check("同幂等键不同金额被拒 409", st == 409, (&st, &t3));
    let bal = h.balance(a).await;
    let (st, t4) = h.pay("POST", a, "/transfers", Some(json!({"toUserId": b, "amount": bal + 1}))).await;
    r.check("余额不足被拒 422,余额不变", st == 422 && h.balance(a).await == bal, (&st, &t4));
    let (st, _) = h.pay("POST", a, "/transfers", Some(json!({"toUserId": a, "amount": 100}))).await;
    r.check("给自己转账被拒 4xx", (400..500).contains(&st), st);
    let (st, _) = h.pay("POST", a, "/transfers", Some(json!({"toUserId": b, "amount": 0}))).await;
    r.check("金额 0 被拒 400", st == 400, st);
    let (s1, _) = h.pay("GET", c, &format!("/transfers/{}", t["id"]), None).await;
    let (s2, _) = h.pay("GET", b, &format!("/transfers/{}", t["id"]), None).await;
    r.check("第三人查转账 404,收款人可查 200", s1 == 404 && s2 == 200, (s1, s2));

    // IM 转账消息:绑定
    let bad = ca.send_msg(tf_msg("tf-bad-amt", Tgt::Single(b), &t, b, 4999)).await;
    r.check("IM 转账消息金额不一致被拒 4002", bad.code == ErrorCode::PayOrderMismatch as i32, &bad);
    let bad = ca.send_msg(tf_msg("tf-bad-to", Tgt::Single(b), &t, c, 5000)).await;
    r.check("IM 转账消息收款人不一致被拒 4002", bad.code == ErrorCode::PayOrderMismatch as i32, &bad);
    let g = h.im("POST", a, "/v1/groups", Some(json!({"name": "tf-g", "member_uids": [b]}))).await.1;
    let bad = ca.send_msg(tf_msg("tf-grp", Tgt::Group(g["group_id"].as_u64().unwrap()), &t, b, 5000)).await;
    r.check("转账消息不能发到群里(INVALID_ARGUMENT)", bad.code == ErrorCode::InvalidArgument as i32, &bad);
    let bad = cb.send_msg(tf_msg("tf-steal", Tgt::Single(a), &t, b, 5000)).await;
    r.check("非转账创建人(收款人)发这笔转账消息被拒 4001", bad.code == ErrorCode::PayOrderInvalid as i32, &bad);
    let ack = ca.send_msg(tf_msg("tf-ok", Tgt::Single(b), &t, b, 5000)).await;
    r.check("IM 转账消息被接受(bind 成功)", is_ok(&ack) && ack.conv_id == conv, &ack);
    let p = cb.wait_push(T5, |m| m.msg_type == MsgType::Transfer as i32).await;
    r.check("B 收到转账消息推送", p.as_ref().map(|m| m.msg_id) == Some(ack.msg_id), &p.map(|m| m.msg_id));
    let dup = ca.send_msg(tf_msg("tf-ok", Tgt::Single(b), &t, b, 5000)).await;
    r.check("同 client_msg_id 重发:返回首次结果(幂等)", dup.duplicated && dup.msg_id == ack.msg_id, &dup);
    let other = ca.send_msg(tf_msg("tf-ok2", Tgt::Single(b), &t, b, 5000)).await;
    r.check("同一笔转账再绑第二条消息被拒 4001", other.code == ErrorCode::PayOrderInvalid as i32, &other);
    let rc = recall(&mut ca, &conv, ack.msg_id).await;
    r.check("转账消息不可撤回 RECALL_FORBIDDEN", rc.code == ErrorCode::RecallForbidden as i32, &rc);

    // 确认到账
    let (st, e1) = h.pay("POST", a, &format!("/transfers/{}/confirm", t["id"]), None).await;
    r.check("发送者不能确认收款 403", st == 403, (&st, &e1));
    let (st, e2) = h.pay("POST", c, &format!("/transfers/{}/confirm", t["id"]), None).await;
    r.check("第三人确认被拒 403", st == 403, (&st, &e2));
    let (st, cf) = h.pay("POST", b, &format!("/transfers/{}/confirm", t["id"]), None).await;
    r.check("收款人确认:COMPLETED,B 余额 +5000", st == 200 && cf["status"] == "COMPLETED" && h.balance(b).await == 5000, (&st, &cf));
    let (st, cf2) = h.pay("POST", b, &format!("/transfers/{}/confirm", t["id"]), None).await;
    r.check("重复确认幂等:仍 COMPLETED,不重复入账", st == 200 && cf2["status"] == "COMPLETED" && h.balance(b).await == 5000, (&st, &cf2));
    let (st, rf) = h.pay("POST", b, &format!("/transfers/{}/refund", t["id"]), Some(json!({"reason": "REJECTED"}))).await;
    r.check("已完成的转账不能再拒收 409,余额不变", st == 409 && h.balance(b).await == 5000, (&st, &rf));
    let ea = ca.wait_push(T15, |m| is_ev(m, MsgType::TransferEvent, &t["id"], PEvent::Claimed)).await;
    let eb = cb.wait_push(T15, |m| is_ev(m, MsgType::TransferEvent, &t["id"], PEvent::Claimed)).await;
    ca.drain(Duration::from_millis(1200)).await;
    r.check("双方收到转账到账事件(TRANSFER_EVENT/CLAIMED,金额 5000),重复确认无重复事件", ea.as_ref().and_then(pay_event).is_some_and(|p| p.amount_cent == 5000 && p.actor_uid == b) && eb.is_some() && count_ev(&ca, MsgType::TransferEvent, &t["id"], PEvent::Claimed) == 0, (&ea.map(|m| m.msg_id), &eb.map(|m| m.msg_id)));

    // 拒绝 / 退回
    let a1 = h.balance(a).await;
    let (_, t2) = h.pay("POST", a, "/transfers", Some(json!({"toUserId": b, "amount": 2000}))).await;
    let ack2 = ca.send_msg(tf_msg("tf2-ok", Tgt::Single(b), &t2, b, 2000)).await;
    let (st, x) = h.pay("POST", a, &format!("/transfers/{}/refund", t2["id"]), Some(json!({"reason": "REJECTED"}))).await;
    r.check("发送者不能以 REJECTED 退回 403", st == 403, (&st, &x));
    let (st, x) = h.pay("POST", b, &format!("/transfers/{}/refund", t2["id"]), Some(json!({"reason": "EXPIRED"}))).await;
    r.check("API 不允许 EXPIRED 退回(仅系统)400", st == 400, (&st, &x));
    let (st, x) = h.pay("POST", b, &format!("/transfers/{}/refund", t2["id"]), Some(json!({"reason": "REJECTED"}))).await;
    r.check("收款人拒收:REFUNDED/REJECTED,资金退回 A", st == 200 && x["status"] == "REFUNDED" && x["refundReason"] == "REJECTED" && h.balance(a).await == a1 - 2000 + 2000, (&st, &x));
    let (st, x) = h.pay("POST", b, &format!("/transfers/{}/confirm", t2["id"]), None).await;
    r.check("已退回的转账不能再确认 409", st == 409, (&st, &x));
    let (st, x) = h.pay("POST", b, &format!("/transfers/{}/refund", t2["id"]), Some(json!({"reason": "REJECTED"}))).await;
    r.check("重复拒收幂等 200,不重复退款", st == 200 && h.balance(a).await == a1, (&st, &x));
    let ev = ca.wait_push(T15, |m| is_ev(m, MsgType::TransferEvent, &t2["id"], PEvent::Rejected)).await;
    let evb = cb.wait_push(T15, |m| is_ev(m, MsgType::TransferEvent, &t2["id"], PEvent::Rejected)).await;
    r.check("双方收到拒收事件(TRANSFER_EVENT/REJECTED)", ev.is_some() && evb.is_some(), (ev.is_some(), evb.is_some()));
    let _ = ack2;
    let late = ca.send_msg(tf_msg("tf2-late", Tgt::Single(b), &t2, b, 2000)).await;
    r.check("已退回的转账再绑 IM 消息被拒 4001", late.code == ErrorCode::PayOrderInvalid as i32, &late);

    // 发送者撤销
    let a2 = h.balance(a).await;
    let (_, t3) = h.pay("POST", a, "/transfers", Some(json!({"toUserId": b, "amount": 1500}))).await;
    let (st, x) = h.pay("POST", b, &format!("/transfers/{}/refund", t3["id"]), Some(json!({"reason": "CANCELLED"}))).await;
    r.check("收款人不能以 CANCELLED 退回 403", st == 403, (&st, &x));
    let (st, x) = h.pay("POST", a, &format!("/transfers/{}/refund", t3["id"]), Some(json!({"reason": "CANCELLED"}))).await;
    r.check("发送者撤销:REFUNDED/CANCELLED,资金退回", st == 200 && x["refundReason"] == "CANCELLED" && h.balance(a).await == a2, (&st, &x));
    let ev = cb.wait_push(T15, |m| is_ev(m, MsgType::TransferEvent, &t3["id"], PEvent::Refunded)).await;
    r.check("撤销事件(TRANSFER_EVENT/REFUNDED)到达对端", ev.is_some(), "");

    let (st, rep) = h.recon("2019-02-01").await;
    r.check("转账场景后对账 CLEAN", st == 200 && rep["status"] == "CLEAN", &rep);
}

// ---------------------------------------------------------------- (4) 过期退回

async fn expiry(h: &Http, r: &mut Report, base: u64) {
    println!("\n-- (4) 红包 / 转账过期退回 --");
    let s = base;
    let (m1, m2) = (base + 1, base + 2);
    h.fund(s, 100_000).await;
    let (_, g) = h.im("POST", s, "/v1/groups", Some(json!({"name": "exp", "member_uids": [m1, m2]}))).await;
    let (gid, conv) = (g["group_id"].as_u64().unwrap(), g["conv_id"].as_str().unwrap().to_string());
    let mut cs = Client::connect(&h.cfg, s).await;
    let mut c1 = Client::connect(&h.cfg, m1).await;
    let mut c2 = Client::connect(&h.cfg, m2).await;

    let (st, _) = h.c.post(format!("{}/internal/v1/expire/run", h.cfg.pay)).send().await.map(|x| (x.status().as_u16(), ())).unwrap();
    r.check("手动触发接口无内部密钥 403", st == 403, st);

    let s0 = h.balance(s).await;
    let (_, rp) = h.pay("POST", s, "/red-packets", Some(json!({"conversationId": conv, "kind": "FIXED", "totalAmount": 3000, "count": 3}))).await;
    let (_, alive) = h.pay("POST", s, "/red-packets", Some(json!({"conversationId": conv, "kind": "FIXED", "totalAmount": 2000, "count": 2}))).await;
    for (cid, p, n, amt) in [("e-rp", &rp, 3u32, 3000i64), ("e-alive", &alive, 2, 2000)] {
        let a = cs.send_msg(rp_msg(cid, Tgt::Group(gid), p, Kind::Fixed, n, amt, 0)).await;
        assert!(is_ok(&a), "{a:?}");
    }
    let (st, c) = h.pay("POST", m1, &format!("/red-packets/{}/claim", rp["id"]), None).await;
    r.check("过期前 m1 领到 1000", st == 200 && c["amount"] == 1000, (&st, &c));
    r.check("两个红包共冻结 5000(发送者 -5000)", s0 - h.balance(s).await == 5000, s0);

    // 把第一个红包的过期时间改到过去,再手动触发
    psql(&format!("UPDATE red_packet SET expire_at = now() - interval '1 hour' WHERE id = {}", rp["id"]));
    let s1 = h.balance(s).await;
    let (st, run) = h.expire_run().await;
    r.check("触发过期任务 200(返回处理条数)", st == 200 && run["redPacketsExpired"].is_number() && run["transfersRefunded"].is_number(), (&st, &run));
    let (_, d) = h.pay("GET", s, &format!("/red-packets/{}", rp["id"]), None).await;
    r.check("过期红包状态 EXPIRED", d["status"] == "EXPIRED", &d);
    r.check("剩余 2000 退回发送者(+2000),已领的 1000 不退", h.balance(s).await - s1 == 2000, (s1, h.balance(s).await));
    r.check("过期红包中间户归零", psql_i64(&format!("SELECT balance FROM account WHERE owner_type='RP_ESCROW' AND owner_id={}", rp["id"])) == 0, "");
    let m2b = h.balance(m2).await;
    let (st, x) = h.pay("POST", m2, &format!("/red-packets/{}/claim", rp["id"]), None).await;
    r.check("过期后再抢被拒 409,余额不变", st == 409 && h.balance(m2).await == m2b, (&st, &x));
    let (st, x) = h.pay("POST", m2, &format!("/red-packets/{}/claim", alive["id"]), None).await;
    r.check("未过期的红包不受影响,仍可领", st == 200 && x["amount"] == 1000, (&st, &x));
    let (_, d2) = h.pay("GET", s, &format!("/red-packets/{}", alive["id"]), None).await;
    r.check("未过期红包状态仍 OPEN(剩 1 份)", d2["status"] == "OPEN" && d2["remainingCount"] == 1, &d2);

    let sb = h.balance(s).await;
    h.expire_run().await;
    r.check("重复触发幂等:不重复退款", h.balance(s).await == sb, (sb, h.balance(s).await));
    let e_s = cs.wait_push(T15, |m| is_ev(m, MsgType::RedPacketEvent, &rp["id"], PEvent::Expired)).await;
    let e_1 = c1.wait_push(T15, |m| is_ev(m, MsgType::RedPacketEvent, &rp["id"], PEvent::Expired)).await;
    let e_2 = c2.wait_push(T15, |m| is_ev(m, MsgType::RedPacketEvent, &rp["id"], PEvent::Expired)).await;
    r.check("群里所有人收到过期事件(RED_PACKET_EVENT/EXPIRED,金额 2000,经 outbox+NATS)", e_s.as_ref().and_then(pay_event).is_some_and(|p| p.amount_cent == 2000 && p.actor_uid == s) && e_1.is_some() && e_2.is_some(), (e_s.is_some(), e_1.is_some(), e_2.is_some()));
    cs.drain(Duration::from_millis(1200)).await;
    r.check("过期事件只有一条(重复触发无重复消息)", count_ev(&cs, MsgType::RedPacketEvent, &rp["id"], PEvent::Expired) == 0, "");

    // 转账过期
    let (a, b) = (base + 10, base + 11);
    h.fund(a, 20_000).await;
    let mut ca = Client::connect(&h.cfg, a).await;
    let mut cb = Client::connect(&h.cfg, b).await;
    let a0 = h.balance(a).await;
    let (_, t) = h.pay("POST", a, "/transfers", Some(json!({"toUserId": b, "amount": 4000}))).await;
    let (_, keep) = h.pay("POST", a, "/transfers", Some(json!({"toUserId": b, "amount": 1000}))).await;
    psql(&format!("UPDATE transfer SET expire_at = now() - interval '1 hour' WHERE id = {}", t["id"]));
    let (st, x) = h.pay("POST", b, &format!("/transfers/{}/confirm", t["id"]), None).await;
    r.check("过期后收款人确认被拒 409(未触发退回前)", st == 409, (&st, &x));
    h.expire_run().await;
    let (_, tt) = h.pay("GET", a, &format!("/transfers/{}", t["id"]), None).await;
    r.check("过期转账 REFUNDED/EXPIRED", tt["status"] == "REFUNDED" && tt["refundReason"] == "EXPIRED", &tt);
    r.check("资金退回:A 只剩未过期那笔 1000 在途", a0 - h.balance(a).await == 1000, (a0, h.balance(a).await));
    r.check("收款人没有收到钱", h.balance(b).await == 0, "");
    let (_, kk) = h.pay("GET", a, &format!("/transfers/{}", keep["id"]), None).await;
    r.check("未过期转账不受影响(PENDING_CONFIRM)", kk["status"] == "PENDING_CONFIRM", &kk);
    let ab = h.balance(a).await;
    h.expire_run().await;
    r.check("重复触发幂等:不重复退款", h.balance(a).await == ab, "");
    let ea = ca.wait_push(T15, |m| is_ev(m, MsgType::TransferEvent, &t["id"], PEvent::Refunded)).await;
    let eb = cb.wait_push(T15, |m| is_ev(m, MsgType::TransferEvent, &t["id"], PEvent::Refunded)).await;
    r.check("双方收到过期退回事件(TRANSFER_EVENT/REFUNDED,金额 4000)", ea.as_ref().and_then(pay_event).is_some_and(|p| p.amount_cent == 4000) && eb.is_some(), (ea.is_some(), eb.is_some()));

    let (st, rep) = h.recon("2019-02-02").await;
    r.check("过期退回后对账 CLEAN", st == 200 && rep["status"] == "CLEAN", &rep);
}

// ---------------------------------------------------------------- (6) 消息面

async fn messaging(h: &Http, r: &mut Report, base: u64) {
    println!("\n-- (6) 消息面 --");
    let (o, m1, m2, m3, x) = (base, base + 1, base + 2, base + 3, base + 4);
    let (_, g) = h.im("POST", o, "/v1/groups", Some(json!({"name": "chat", "member_uids": [m1, m2, m3]}))).await;
    let (gid, conv) = (g["group_id"].as_u64().unwrap(), g["conv_id"].as_str().unwrap().to_string());
    let mut o_web = Client::connect_as(&h.cfg, o, "web", Default::default()).await;
    let mut o_pc = Client::connect_as(&h.cfg, o, "pc", Default::default()).await;
    let mut c1 = Client::connect(&h.cfg, m1).await;
    let mut c2 = Client::connect(&h.cfg, m2).await;
    let mut cx = Client::connect(&h.cfg, x).await;
    let is_text = |s: &'static str| move |m: &Message| matches!(m.content.as_ref().and_then(|c| c.content.as_ref()), Some(Content::Text(t)) if t.text == s);

    let a1 = o_web.send_msg(group_text("m-g1", gid, "hi group")).await;
    r.check("群聊:O 发文本,seq=1,会话 id 正确", is_ok(&a1) && a1.seq == 1 && a1.conv_id == conv, &a1);
    let p1 = c1.wait_push(T5, is_text("hi group")).await;
    let p2 = c2.wait_push(T5, is_text("hi group")).await;
    let ppc = o_pc.wait_push(T5, is_text("hi group")).await;
    r.check("群成员 m1/m2 收到推送,发送者的另一端(pc)也收到(多端同步)", p1.is_some() && p2.is_some() && ppc.is_some(), (p1.is_some(), p2.is_some(), ppc.is_some()));
    o_web.drain(Duration::from_millis(600)).await;
    r.check("发送设备自己不会收到重复推送(走 SendMsgAck)", o_web.pushes.is_empty(), o_web.pushes.len());
    let ax = cx.send_msg(group_text("m-x", gid, "let me in")).await;
    r.check("非群成员发群消息被拒 NOT_IN_CONVERSATION(2003)", ax.code == ErrorCode::NotInConversation as i32, &ax);
    let sx = sync_conv(&mut cx, vec![(&conv, 0)]).await;
    r.check("非群成员 sync 该群得不到消息", sx.convs.is_empty(), &sx);

    // 重复 client_msg_id
    let dup = o_web.send_msg(group_text("m-g1", gid, "different body")).await;
    r.check("重复 client_msg_id:返回首次结果(duplicated,同 msg_id/seq)", dup.duplicated && dup.msg_id == a1.msg_id && dup.seq == 1, &dup);
    c1.drain(Duration::from_millis(800)).await;
    r.check("重复发送不再向群成员重复推送", c1.pushes.is_empty(), c1.pushes.len());
    // 并发重复:两个端同时用同一个 client_msg_id
    let (d1, d2) = tokio::join!(o_web.send_msg(group_text("m-conc", gid, "c")), o_pc.send_msg(group_text("m-conc", gid, "c")));
    r.check("并发重复(两端同 client_msg_id):只落一条,seq 相同", is_ok(&d1) && is_ok(&d2) && d1.seq == d2.seq && d1.msg_id == d2.msg_id, (&d1, &d2));

    // 离线后上线同步:m3 一直没连接
    let mut last = d1.seq;
    for i in 0..3 {
        let a = o_web.send_msg(group_text(&format!("m-off{i}"), gid, &format!("off{i}"))).await;
        last = a.seq;
    }
    r.check("离线期间累计到 seq=5", last == 5, last);
    let uc = unread(h, m3, &conv).await;
    r.check("离线用户的会话列表显示未读 5", uc == Some(5), uc);
    let mut c3 = Client::connect_as(&h.cfg, m3, "web", [(conv.clone(), 0u64)].into()).await;
    let hint = c3.wait_event(T5, |b| matches!(b, Body::SeqNotify(n) if n.conv_id == conv && n.max_seq == 5)).await;
    r.check("上线(带 last_seq)收到 SeqNotify(max_seq=5)", hint.is_some(), "");
    let sy = sync_conv(&mut c3, vec![(&conv, 0)]).await;
    let seqs: Vec<u64> = sy.convs.first().map(|c| c.msgs.iter().map(|m| m.seq).collect()).unwrap_or_default();
    r.check("SyncReq 从 0 同步:seq 1..5 连续、升序", seqs == vec![1, 2, 3, 4, 5], &seqs);
    let sy2 = sync_conv(&mut c3, vec![(&conv, 3)]).await;
    let seqs2: Vec<u64> = sy2.convs.first().map(|c| c.msgs.iter().map(|m| m.seq).collect()).unwrap_or_default();
    r.check("增量同步(游标 3):只返回 4、5", seqs2 == vec![4, 5], &seqs2);
    let sy3 = sync_conv(&mut c3, vec![]).await;
    r.check("空游标 sync:返回有未读的会话", sy3.convs.iter().any(|c| c.conv_id == conv && c.max_seq == 5), &sy3.convs.len());

    // 已读
    let mut c3_pc = Client::connect_as(&h.cfg, m3, "pc", Default::default()).await;
    let rd = read(&mut c3, &conv, 5).await;
    r.check("已读回执:read_seq=5", rd.code == ErrorCode::Ok as i32 && rd.read_seq == 5, &rd);
    let push = c3_pc.wait_event(T5, |b| matches!(b, Body::ReadPush(p) if p.conv_id == conv && p.reader_uid == m3 && p.read_seq == 5)).await;
    r.check("同账号另一端(pc)收到已读同步(清未读)", push.is_some(), "");
    r.check("会话列表未读清零", unread(h, m3, &conv).await == Some(0), unread(h, m3, &conv).await);
    let back = read(&mut c3, &conv, 2).await;
    r.check("已读游标只增不减(回退请求仍返回 5)", back.read_seq == 5, &back);
    let over = read(&mut c3, &conv, 999).await;
    r.check("已读超出 max_seq 被截断为 5", over.read_seq == 5, &over);
    c1.drain(Duration::from_millis(600)).await;
    r.check("群聊已读不向其他成员广播", !c1.events.iter().any(|b| matches!(b, Body::ReadPush(_))), c1.events.len());
    // 单聊已读 -> 对端看到
    let single = format!("s:{}:{}", o.min(m1), o.max(m1));
    let sa = c1.send_msg(SendMsgReq { client_msg_id: "m-s1".into(), chat_type: ChatType::Single as i32, to_uid: o, msg_type: MsgType::Text as i32, content: Some(MsgContent { content: Some(Content::Text(TextContent { text: "psst".into(), at_uids: vec![] })) }), ..Default::default() }).await;
    o_web.wait_push(T5, is_text("psst")).await;
    let rd = read(&mut o_web, &single, sa.seq).await;
    let rp = c1.wait_event(T5, |b| matches!(b, Body::ReadPush(p) if p.conv_id == single && p.reader_uid == o)).await;
    r.check("单聊:O 读了 m1 的消息,m1 收到已读回执(展示已读)", rd.read_seq == sa.seq && rp.is_some(), (&rd, rp.is_some()));

    // 撤回
    let ar = o_web.send_msg(group_text("m-recall", gid, "oops")).await;
    c1.wait_push(T5, is_text("oops")).await;
    c2.wait_push(T5, is_text("oops")).await;
    o_pc.wait_push(T5, is_text("oops")).await;
    let bad = recall(&mut c1, &conv, ar.msg_id).await;
    r.check("非发送者撤回被拒 RECALL_FORBIDDEN(3002)", bad.code == ErrorCode::RecallForbidden as i32, &bad);
    let nf = recall(&mut o_web, &conv, 12345).await;
    r.check("撤回不存在的消息 MSG_NOT_FOUND(3003)", nf.code == ErrorCode::MsgNotFound as i32, &nf);
    let nm = recall(&mut cx, &conv, ar.msg_id).await;
    r.check("非群成员撤回被拒 NOT_IN_CONVERSATION", nm.code == ErrorCode::NotInConversation as i32, &nm);
    let ok = recall(&mut o_web, &conv, ar.msg_id).await;
    r.check("发送者 2 分钟内撤回成功", ok.code == ErrorCode::Ok as i32, &ok);
    let pred = |b: &Body| matches!(b, Body::RecallPush(p) if p.msg_id == ar.msg_id && p.seq == ar.seq && p.operator_uid == o);
    let e1 = c1.wait_event(T5, pred).await;
    let e2 = c2.wait_event(T5, pred).await;
    let epc = o_pc.wait_event(T5, pred).await;
    r.check("群成员与发送者另一端收到 RecallPush(原 seq、操作者)", e1.is_some() && e2.is_some() && epc.is_some(), (e1.is_some(), e2.is_some(), epc.is_some()));
    let ok2 = recall(&mut o_web, &conv, ar.msg_id).await;
    c1.drain(Duration::from_millis(600)).await;
    r.check("重复撤回幂等 OK,不再重复推送", ok2.code == ErrorCode::Ok as i32 && !c1.events.iter().any(|b| pred(b)), &ok2);
    let sy = sync_conv(&mut c3, vec![(&conv, 5)]).await;
    let rm = sy.convs.first().and_then(|c| c.msgs.first()).cloned();
    r.check("离线补同步:被撤回消息保留 seq 占位,recalled=true 且内容清空", rm.as_ref().is_some_and(|m| m.recalled && m.seq == ar.seq && m.content.as_ref().is_none_or(|c| c.content.is_none())), &rm);
    let dup = o_web.send_msg(group_text("m-recall", gid, "oops")).await;
    r.check("撤回后同 client_msg_id 重发仍返回首次结果(不会复活)", dup.duplicated && dup.msg_id == ar.msg_id, &dup);

    // 多端:同平台再连接会踢掉旧连接
    let mut c1b = Client::connect(&h.cfg, m1).await;
    let kick = c1.wait_event(T5, |b| matches!(b, Body::Kick(k) if k.code == ErrorCode::Kicked as i32)).await;
    r.check("同账号同平台重复登录:旧连接收到 Kick(KICKED)", kick.is_some(), "");
    let a = o_pc.send_msg(group_text("m-pc", gid, "from pc")).await;
    let wp = o_web.wait_push(T5, is_text("from pc")).await;
    let np = c1b.wait_push(T5, is_text("from pc")).await;
    r.check("多端:pc 端发送,web 端收到、新连接的 m1 收到", is_ok(&a) && wp.is_some() && np.is_some(), (&a, wp.is_some(), np.is_some()));
    let mut o_mobile = Client::connect_as(&h.cfg, o, "ios", Default::default()).await;
    c2.send_msg(group_text("m-from-m2", gid, "to all ends")).await;
    let t_web = o_web.wait_push(T5, is_text("to all ends")).await;
    let t_pc = o_pc.wait_push(T5, is_text("to all ends")).await;
    let t_mob = o_mobile.wait_push(T5, is_text("to all ends")).await;
    r.check("三端同时在线(web/pc/ios)都收到群消息", t_web.is_some() && t_pc.is_some() && t_mob.is_some(), (t_web.is_some(), t_pc.is_some(), t_mob.is_some()));
}

// ---------------------------------------------------------------- (5) 对账差错

async fn reconcile_faults(h: &Http, r: &mut Report, base: u64) {
    println!("\n-- (5) 对账差错(真实 PostgreSQL 里临时篡改再恢复) --");
    let (u, v) = (base, base + 1);
    let conv = format!("s:{}:{}", u.min(v), u.max(v));
    h.fund(u, 30_000).await;
    // 一个已领完的单聊红包(FINISHED)和一个未领的(OPEN)
    let (_, done) = h.pay("POST", u, "/red-packets", Some(json!({"conversationId": conv, "kind": "FIXED", "totalAmount": 1000, "count": 1}))).await;
    h.pay("POST", v, &format!("/red-packets/{}/claim", done["id"]), None).await;
    let (_, open) = h.pay("POST", u, "/red-packets", Some(json!({"conversationId": conv, "kind": "FIXED", "totalAmount": 2000, "count": 1}))).await;

    let (st, rep) = h.recon("2019-03-01").await;
    r.check("基线对账 CLEAN、0 差错", st == 200 && rep["status"] == "CLEAN" && rep["diffCount"] == 0, &rep);

    // a) 篡改账户余额 +777
    let acc = psql_i64(&format!("SELECT id FROM account WHERE owner_type='USER' AND owner_id={u}"));
    psql(&format!("UPDATE account SET balance = balance + 777 WHERE id = {acc}"));
    let (_, rep) = h.recon("2019-03-02").await;
    let d = diffs_of(&rep, "BALANCE_MISMATCH");
    let hit = d.iter().find(|x| x["refId"] == acc.to_string());
    r.check("余额被改 +777:报 BALANCE_MISMATCH,账户 id 与差额 +777 正确", rep["status"] == "HAS_DIFF" && hit.is_some_and(|x| x["diffAmount"] == 777 && x["refType"] == "account"), &rep["diffs"]);
    r.check("同时报全账本 GLOBAL_IMBALANCE(试算不平)", !diffs_of(&rep, "GLOBAL_IMBALANCE").is_empty(), &rep["diffs"]);
    psql(&format!("UPDATE account SET balance = balance - 777 WHERE id = {acc}"));
    let (_, rep) = h.recon("2019-03-03").await;
    r.check("恢复后再对账 CLEAN", rep["status"] == "CLEAN" && rep["diffCount"] == 0, &rep);

    // b) 删一条分录(需临时关掉只增不改触发器)
    let ent = psql(&format!("SELECT id || '|' || journal_id || '|' || amount || '|' || direction FROM journal_entry WHERE account_id = {acc} ORDER BY id LIMIT 1"));
    let parts: Vec<&str> = ent.split('|').collect();
    let (eid, jid, amt) = (parts[0].to_string(), parts[1].to_string(), parts[2].parse::<i64>().unwrap());
    psql("DROP TABLE IF EXISTS e2e_entry_bak");
    psql(&format!("CREATE TABLE e2e_entry_bak AS SELECT * FROM journal_entry WHERE id = {eid}"));
    psql(&format!("ALTER TABLE journal_entry DISABLE TRIGGER entry_immutable; DELETE FROM journal_entry WHERE id = {eid}; ALTER TABLE journal_entry ENABLE TRIGGER entry_immutable"));
    let (_, rep) = h.recon("2019-03-04").await;
    let ub = diffs_of(&rep, "UNBALANCED_JOURNAL");
    let bm = diffs_of(&rep, "BALANCE_MISMATCH");
    r.check("删一条分录:报 UNBALANCED_JOURNAL,凭证 id 正确", rep["status"] == "HAS_DIFF" && ub.iter().any(|x| x["refId"] == jid.as_str()), &rep["diffs"]);
    r.check("删一条分录:报该账户 BALANCE_MISMATCH,差额 = 被删金额", bm.iter().any(|x| x["refId"] == acc.to_string() && x["diffAmount"].as_i64().map(i64::abs) == Some(amt)), &rep["diffs"]);
    psql(&format!("INSERT INTO journal_entry OVERRIDING SYSTEM VALUE SELECT * FROM e2e_entry_bak WHERE id = {eid}; DROP TABLE e2e_entry_bak"));
    let (_, rep) = h.recon("2019-03-05").await;
    r.check("补回分录后再对账 CLEAN", rep["status"] == "CLEAN" && rep["diffCount"] == 0, &rep);

    // c) 终态红包的中间户残留 +50
    let esc = psql_i64(&format!("SELECT escrow_account FROM red_packet WHERE id = {}", done["id"]));
    psql(&format!("UPDATE account SET balance = balance + 50 WHERE id = {esc}"));
    let (_, rep) = h.recon("2019-03-06").await;
    let res = diffs_of(&rep, "ESCROW_RESIDUAL");
    r.check("已领完红包中间户多 50:报 ESCROW_RESIDUAL,红包 id、差额 +50", res.iter().any(|x| x["refType"] == "red_packet" && x["refId"] == done["id"].to_string() && x["diffAmount"] == 50), &rep["diffs"]);
    psql(&format!("UPDATE account SET balance = balance - 50 WHERE id = {esc}"));

    // d) 未领红包:剩余金额被改 -> PACKET_AMOUNT_MISMATCH + ESCROW_MISMATCH
    psql(&format!("UPDATE red_packet SET remaining_amount = 1999 WHERE id = {}", open["id"]));
    let (_, rep) = h.recon("2019-03-07").await;
    let pm = diffs_of(&rep, "PACKET_AMOUNT_MISMATCH");
    let em = diffs_of(&rep, "ESCROW_MISMATCH");
    r.check("OPEN 红包剩余被改:报 PACKET_AMOUNT_MISMATCH(总额 2000 vs 1999)", pm.iter().any(|x| x["refId"] == open["id"].to_string() && x["diffAmount"] == -1), &rep["diffs"]);
    r.check("OPEN 红包剩余被改:报 ESCROW_MISMATCH(中间户 2000 vs 应有 1999)", em.iter().any(|x| x["refId"] == open["id"].to_string()), &rep["diffs"]);
    psql(&format!("UPDATE red_packet SET remaining_amount = 2000 WHERE id = {}", open["id"]));

    let (st, rep) = h.recon("2019-03-08").await;
    r.check("全部恢复后最终对账 CLEAN(整套场景的账务干净)", st == 200 && rep["status"] == "CLEAN" && rep["diffCount"] == 0, &rep);
    let (st, csv) = {
        let resp = h.c.get(format!("{}/internal/reconcile/batches/{}/report.csv", h.cfg.pay, rep["batchId"])).header("X-Internal-Key", &h.cfg.pay_key).send().await.unwrap();
        (resp.status().as_u16(), resp.text().await.unwrap_or_default())
    };
    r.check("CSV 报表可下载,表头正确", st == 200 && csv.starts_with("batch_id,biz_date,diff_type"), &csv);
}
