//! `PgStore`(IM_STORE=postgres)的真实 Postgres 集成测试。
//!
//! 需要环境变量 `IM_TEST_PG_URL`(如 `postgres://pay:pay@localhost:15432/payim`);未设置时每个用例直接跳过,
//! 不影响默认 `cargo test`。每个用例使用独立的新建数据库并执行 `migrations/`。

mod common;

use std::sync::Arc;

use im_server::core::types::{group_conv_id, single_conv_id, AppendOutcome};
use im_server::core::{MessageStore, PgStore, SocialStore};
use im_server::proto::msg_content::Content;
use im_server::proto::{ChatType, Message, MsgContent, MsgType, TextContent};
use sqlx::{Connection, PgConnection, Row};

macro_rules! pg {
    () => {
        match common::pg_store().await {
            Some(v) => v,
            None => {
                eprintln!("IM_TEST_PG_URL not set, skipping");
                return;
            }
        }
    };
}

fn msg(id: u64, conv: &str, sender: u64, to: u64, client: &str) -> Message {
    Message {
        msg_id: id,
        client_msg_id: client.into(),
        conv_id: conv.into(),
        chat_type: if conv.starts_with("g:") {
            ChatType::Group as i32
        } else {
            ChatType::Single as i32
        },
        sender_uid: sender,
        to_uid: if conv.starts_with("g:") { 0 } else { to },
        group_id: conv
            .strip_prefix("g:")
            .map(|g| g.parse().unwrap())
            .unwrap_or(0),
        msg_type: MsgType::Text as i32,
        content: Some(MsgContent {
            content: Some(Content::Text(TextContent {
                text: format!("hello {client}"),
                at_uids: vec![],
            })),
        }),
        server_time_ms: 1_800_000_000_000 + id as i64,
        ..Default::default()
    }
}

#[tokio::test]
async fn migrations_apply_and_are_idempotent() {
    let (store, url) = pg!();
    store.migrate().await.expect("second run is a no-op");
    let mut c = PgConnection::connect(&url).await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name FROM information_schema.tables WHERE table_schema = 'im' ORDER BY 1",
    )
    .fetch_all(&mut c)
    .await
    .unwrap();
    assert_eq!(
        tables,
        vec![
            "chat_group",
            "conversation",
            "device_ack",
            "friend",
            "group_member",
            "message",
            "user_conv"
        ]
    );
    let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE success")
        .fetch_one(&mut c)
        .await
        .unwrap();
    assert_eq!(applied, 2);
}

#[tokio::test]
async fn append_roundtrip_dedup_and_indexes() {
    let (store, _) = pg!();
    let conv = single_conv_id(1, 2);
    let AppendOutcome::Inserted(m1) = store.append(msg(10, &conv, 1, 2, "c1")).await.unwrap()
    else {
        panic!("expected insert")
    };
    assert_eq!(m1.seq, 1);
    // 同一去重键:返回首次消息,不新增
    let AppendOutcome::Duplicate(d) = store.append(msg(11, &conv, 1, 2, "c1")).await.unwrap()
    else {
        panic!("expected duplicate")
    };
    assert_eq!((d.seq, d.msg_id), (1, 10));
    assert_eq!(store.max_seq(&conv).await.unwrap(), 1);
    // 往返字段无损
    let got = store.range_after(&conv, 0, 10).await.unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].content, m1.content);
    assert_eq!(got[0].server_time_ms, 1_800_000_000_010);
    assert_eq!(got[0].to_uid, 2);
    // 单聊双方会话索引;发送者已读推进到该消息,对端未读
    let c1 = store.user_convs(1).await.unwrap();
    let c2 = store.user_convs(2).await.unwrap();
    assert_eq!((c1[0].max_seq, c1[0].read_seq), (1, 1));
    assert_eq!((c2[0].max_seq, c2[0].read_seq), (1, 0));
    // 不同发送者可以用同一 client_msg_id
    let AppendOutcome::Inserted(m2) = store.append(msg(12, &conv, 2, 1, "c1")).await.unwrap()
    else {
        panic!()
    };
    assert_eq!(m2.seq, 2);
    // find_by_client_msg_id
    let f = store.find_by_client_msg_id(1, "c1").await.unwrap().unwrap();
    assert_eq!(f.msg_id, 10);
    assert!(store
        .find_by_client_msg_id(1, "nope")
        .await
        .unwrap()
        .is_none());
}

/// 同一 client_msg_id 并发打到两个不同会话:唯一约束 23505 兜底,只有一条落库,其余返回首次结果。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_client_msg_id_across_conversations_races_to_one_row() {
    let (store, url) = pg!();
    let mut hs = vec![];
    for i in 0..16u64 {
        let s = store.clone();
        hs.push(tokio::spawn(async move {
            let to = 100 + i;
            s.append(msg(1000 + i, &single_conv_id(1, to), 1, to, "same-key"))
                .await
        }));
    }
    let mut inserted = 0;
    let mut dup = 0;
    for h in hs {
        match h.await.unwrap().expect("append must not error") {
            AppendOutcome::Inserted(_) => inserted += 1,
            AppendOutcome::Duplicate(_) => dup += 1,
        }
    }
    assert_eq!((inserted, dup), (1, 15));
    let mut c = PgConnection::connect(&url).await.unwrap();
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM im.message WHERE sender_uid = 1 AND client_msg_id = 'same-key'",
    )
    .fetch_one(&mut c)
    .await
    .unwrap();
    assert_eq!(n, 1);
}

/// 多会话、多任务并发写:每个会话 seq 连续无空洞、无重复;conversation.max_seq 与实际一致。
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn seq_is_monotonic_and_gapless_under_concurrency() {
    let (store, url) = pg!();
    let convs: Vec<String> = (0..4u64).map(|i| single_conv_id(1, 10 + i)).collect();
    let mut hs = vec![];
    for t in 0..32u64 {
        let s = store.clone();
        let convs = convs.clone();
        hs.push(tokio::spawn(async move {
            for i in 0..25u64 {
                let k = ((t + i) % 4) as usize;
                let conv = &convs[k];
                let sender = if (t + i) % 2 == 0 { 1 } else { 10 + k as u64 };
                let to = if sender == 1 { 10 + k as u64 } else { 1 };
                let id = 10_000 + t * 100 + i;
                s.append(msg(id, conv, sender, to, &format!("t{t}-{i}")))
                    .await
                    .unwrap();
            }
        }));
    }
    for h in hs {
        h.await.unwrap();
    }
    let mut total = 0;
    for conv in &convs {
        let msgs = store.range_after(conv, 0, 10_000).await.unwrap();
        total += msgs.len();
        assert!(
            msgs.iter().enumerate().all(|(i, m)| m.seq == i as u64 + 1),
            "gap in {conv}"
        );
        assert_eq!(store.max_seq(conv).await.unwrap(), msgs.len() as u64);
    }
    assert_eq!(total, 800);
    let mut c = PgConnection::connect(&url).await.unwrap();
    let bad: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM im.conversation c WHERE c.max_seq <> \
         (SELECT count(*) FROM im.message m WHERE m.conv_id = c.conv_id)",
    )
    .fetch_one(&mut c)
    .await
    .unwrap();
    assert_eq!(bad, 0);
}

/// 一条消息的 msg_id 与已有的冲突(唯一约束):整个事务回滚,seq 不被消耗。
#[tokio::test]
async fn failed_append_rolls_back_and_does_not_burn_seq() {
    let (store, _) = pg!();
    let conv = single_conv_id(1, 2);
    store.append(msg(77, &conv, 1, 2, "a")).await.unwrap();
    let err = store.append(msg(77, &conv, 1, 2, "b")).await; // msg_id 重复,client_msg_id 不同
    assert!(err.is_err());
    assert_eq!(store.max_seq(&conv).await.unwrap(), 1);
    let AppendOutcome::Inserted(m) = store.append(msg(78, &conv, 1, 2, "c")).await.unwrap() else {
        panic!()
    };
    assert_eq!(m.seq, 2);
}

#[tokio::test]
async fn offline_pull_pagination_latest_and_system_sender() {
    let (store, _) = pg!();
    let conv = single_conv_id(1, 2);
    for i in 1..=25u64 {
        store
            .append(msg(500 + i, &conv, 1, 2, &format!("m{i}")))
            .await
            .unwrap();
    }
    // 系统消息 sender 0:不建立发送者索引
    let mut sys = msg(600, &conv, 0, 2, "sys");
    sys.sender_uid = 0;
    store.append(sys).await.unwrap();
    let mut after = 0;
    let mut pages = 0;
    let mut all = vec![];
    loop {
        let page = store.range_after(&conv, after, 10).await.unwrap();
        if page.is_empty() {
            break;
        }
        pages += 1;
        after = page.last().unwrap().seq;
        all.extend(page);
    }
    assert_eq!((pages, all.len()), (3, 26));
    assert!(all.windows(2).all(|w| w[1].seq == w[0].seq + 1));
    let latest = store.latest(&conv, 5).await.unwrap();
    assert_eq!(
        latest.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![22, 23, 24, 25, 26]
    );
    assert!(store.range_after("s:7:8", 0, 10).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_and_device_ack_cursors_are_monotonic_under_races() {
    let (store, _) = pg!();
    let conv = single_conv_id(1, 2);
    for i in 1..=20u64 {
        store
            .append(msg(800 + i, &conv, 2, 1, &format!("m{i}")))
            .await
            .unwrap();
    }
    let mut hs = vec![];
    for t in 1..=20u64 {
        let s = store.clone();
        let conv = conv.clone();
        hs.push(tokio::spawn(async move {
            let r = s.advance_read(1, &conv, t).await.unwrap();
            let a = s.advance_device_ack(1, "d1", &conv, t).await.unwrap();
            (r, a)
        }));
    }
    let mut advanced = 0;
    for h in hs {
        let (r, a) = h.await.unwrap();
        assert!(r.current >= 1 && a >= 1);
        if r.advanced {
            advanced += 1;
        }
    }
    assert!(advanced >= 1);
    assert_eq!(store.get_read(1, &conv).await.unwrap(), 20);
    assert_eq!(store.get_device_ack(1, "d1", &conv).await.unwrap(), 20);
    // 回退无效
    let back = store.advance_read(1, &conv, 5).await.unwrap();
    assert!(!back.advanced);
    assert_eq!(back.current, 20);
    assert_eq!(
        store.advance_device_ack(1, "d1", &conv, 3).await.unwrap(),
        20
    );
    assert_eq!(store.get_device_ack(1, "d2", &conv).await.unwrap(), 0);
}

#[tokio::test]
async fn group_members_and_social_tables() {
    let (store, _) = pg!();
    let social: Arc<dyn SocialStore> = store.clone();
    // 好友:双向,幂等
    assert!(social.add_friend(1, 2, 111).await.unwrap());
    assert!(!social.add_friend(1, 2, 112).await.unwrap());
    assert!(!social.add_friend(2, 1, 113).await.unwrap());
    assert_eq!(social.friends(1).await.unwrap(), vec![2]);
    assert_eq!(social.friends(2).await.unwrap(), vec![1]);
    // 并发加同一对好友:恰好一次 new
    let mut hs = vec![];
    for _ in 0..16 {
        let s = social.clone();
        hs.push(tokio::spawn(async move { s.add_friend(5, 6, 1).await }));
    }
    let mut news = 0;
    for h in hs {
        if h.await.unwrap().expect("no deadlock/error") {
            news += 1;
        }
    }
    assert_eq!(news, 1);
    // 双方同时互相加好友(方向相反):不能死锁或报错,且恰好一次 new=true
    for round in 0..20u64 {
        let (a, b) = (1000 + round * 2, 1001 + round * 2);
        let mut hs = vec![];
        for i in 0..8 {
            let s = social.clone();
            let (x, y) = if i % 2 == 0 { (a, b) } else { (b, a) };
            hs.push(tokio::spawn(async move { s.add_friend(x, y, 1).await }));
        }
        let mut news = 0;
        for h in hs {
            if h.await
                .unwrap()
                .expect("opposite-direction add_friend must not fail")
            {
                news += 1;
            }
        }
        assert_eq!(news, 1, "exactly one caller creates the friendship");
        assert_eq!(social.friends(a).await.unwrap(), vec![b]);
        assert_eq!(social.friends(b).await.unwrap(), vec![a]);
    }
    // 自己加自己被 CHECK 拒绝
    assert!(social.add_friend(9, 9, 1).await.is_err());

    // 群
    let g = social.create_group(1, "team", true, 222).await.unwrap();
    let g2 = social.create_group(2, "other", false, 223).await.unwrap();
    assert_eq!(g2.group_id, g.group_id + 1);
    assert_eq!(
        social.group_info(g.group_id).await.unwrap().unwrap().name,
        "team"
    );
    assert!(social.group_info(9999).await.unwrap().is_none());
    let infos = social
        .group_infos(&[g.group_id, g2.group_id, 9999])
        .await
        .unwrap();
    assert_eq!(infos.len(), 2);

    store.add_group_member(g.group_id, 1).await.unwrap();
    store.add_group_member(g.group_id, 1).await.unwrap(); // 幂等
    store.add_group_member(g.group_id, 3).await.unwrap();
    assert_eq!(store.group_members(g.group_id).await.unwrap(), vec![1, 3]);
    assert!(store.is_group_member(g.group_id, 3).await.unwrap());
    // 入群前的历史视为已读
    let gconv = group_conv_id(g.group_id);
    store.append(msg(900, &gconv, 1, 0, "g1")).await.unwrap();
    store.append(msg(901, &gconv, 3, 0, "g2")).await.unwrap();
    store.add_group_member(g.group_id, 4).await.unwrap();
    let c4 = store.user_convs(4).await.unwrap();
    assert_eq!((c4[0].max_seq, c4[0].read_seq), (2, 2));
    let c1 = store.user_convs(1).await.unwrap();
    let g1 = c1.iter().find(|c| c.conv_id == gconv).unwrap();
    assert_eq!((g1.max_seq, g1.read_seq), (2, 1)); // 自己发的 seq1 已读,seq2 未读
    store.remove_group_member(g.group_id, 3).await.unwrap();
    assert!(!store.is_group_member(g.group_id, 3).await.unwrap());
    assert!(store.user_convs(3).await.unwrap().is_empty());
}

#[tokio::test]
async fn store_survives_reconnect_like_a_restart() {
    let (store, url) = pg!();
    let conv = single_conv_id(1, 2);
    store.append(msg(1, &conv, 1, 2, "a")).await.unwrap();
    drop(store);
    let again = PgStore::connect(&url, 4).await.unwrap();
    again.migrate().await.unwrap();
    assert_eq!(again.max_seq(&conv).await.unwrap(), 1);
    let AppendOutcome::Inserted(m) = again.append(msg(2, &conv, 1, 2, "b")).await.unwrap() else {
        panic!()
    };
    assert_eq!(m.seq, 2);
    let mut c = PgConnection::connect(&url).await.unwrap();
    let row = sqlx::query("SELECT count(*) AS n FROM im.message")
        .fetch_one(&mut c)
        .await
        .unwrap();
    assert_eq!(row.get::<i64, _>("n"), 2);
}
