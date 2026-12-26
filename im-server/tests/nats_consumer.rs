//! NATS JetStream 消费端集成测试,需要真实 `nats-server`(带 JetStream),默认 `#[ignore]`。
//!
//! 运行:
//! ```text
//! # 下载(macOS arm64 示例;其它平台见 https://github.com/nats-io/nats-server/releases)
//! curl -sL -o nats.tgz https://github.com/nats-io/nats-server/releases/download/v2.15.4/nats-server-v2.15.4-darwin-arm64.tar.gz && tar xzf nats.tgz
//! NATS_SERVER_BIN=$PWD/nats-server-v2.15.4-darwin-arm64/nats-server \
//!   cargo test --test nats_consumer -- --ignored --test-threads=1
//! ```
//! 未设置 `NATS_SERVER_BIN` 时使用 PATH 中的 `nats-server`。
//!
//! 也可以对已经在跑的真实 NATS(如容器 `nats:2.10-alpine -js`)运行:设置 `NATS_TEST_URL=nats://127.0.0.1:14222`。
//! 此时每个用例开始前会**删除该服务器上的全部 JetStream 流**(各用例的流主题互相重叠,必须独占),
//! 所以只能指向专用的测试服务器。需要宕机重启服务端的两个用例在此模式下跳过。

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use im_server::core::payment_events::PaymentEventConsumer;
use im_server::core::testing::{ManualClock, RecordingPusher};
use im_server::core::types::{AppendOutcome, ReadAdvance, Uid, UserConv};
use im_server::core::{CoreConfig, CoreError, CoreResult, ImCore, MemoryStore, MessageStore};
use im_server::metrics::Metrics;
use im_server::nats_consumer::{self, NatsConfig, NatsConsumerHandle};
use im_server::proto::Message;

const T0: i64 = 1_800_000_000_000;

/// 前 `fail_first` 次 append 返回存储错误(模拟落库失败/连接断开)。
struct FlakyStore {
    inner: MemoryStore,
    fail_first: Mutex<usize>,
}

#[async_trait]
impl MessageStore for FlakyStore {
    async fn append(&self, msg: Message) -> CoreResult<AppendOutcome> {
        {
            let mut n = self.fail_first.lock().unwrap();
            if *n > 0 {
                *n -= 1;
                return Err(CoreError::Storage("injected".into()));
            }
        }
        self.inner.append(msg).await
    }
    async fn range_after(&self, c: &str, a: u64, l: u32) -> CoreResult<Vec<Message>> {
        self.inner.range_after(c, a, l).await
    }
    async fn latest(&self, c: &str, l: u32) -> CoreResult<Vec<Message>> {
        self.inner.latest(c, l).await
    }
    async fn max_seq(&self, c: &str) -> CoreResult<u64> {
        self.inner.max_seq(c).await
    }
    async fn advance_read(&self, u: Uid, c: &str, r: u64) -> CoreResult<ReadAdvance> {
        self.inner.advance_read(u, c, r).await
    }
    async fn get_read(&self, u: Uid, c: &str) -> CoreResult<u64> {
        self.inner.get_read(u, c).await
    }
    async fn advance_device_ack(&self, u: Uid, d: &str, c: &str, s: u64) -> CoreResult<u64> {
        self.inner.advance_device_ack(u, d, c, s).await
    }
    async fn get_device_ack(&self, u: Uid, d: &str, c: &str) -> CoreResult<u64> {
        self.inner.get_device_ack(u, d, c).await
    }
    async fn add_group_member(&self, g: u64, u: Uid) -> CoreResult<()> {
        self.inner.add_group_member(g, u).await
    }
    async fn remove_group_member(&self, g: u64, u: Uid) -> CoreResult<()> {
        self.inner.remove_group_member(g, u).await
    }
    async fn group_members(&self, g: u64) -> CoreResult<Vec<Uid>> {
        self.inner.group_members(g).await
    }
    async fn is_group_member(&self, g: u64, u: Uid) -> CoreResult<bool> {
        self.inner.is_group_member(g, u).await
    }
    async fn user_convs(&self, u: Uid) -> CoreResult<Vec<UserConv>> {
        self.inner.user_convs(u).await
    }
}

struct Server {
    child: Option<Child>,
    port: u16,
    dir: PathBuf,
    /// `NATS_TEST_URL` 指定的外部服务器;非 None 时不启动进程。
    external: Option<String>,
}

fn external_url() -> Option<String> {
    std::env::var("NATS_TEST_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

impl Server {
    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    async fn start(port: u16, dir: PathBuf) -> Server {
        if let Some(url) = external_url() {
            let client = async_nats::connect(&url).await.expect("NATS_TEST_URL");
            let js = async_nats::jetstream::new(client);
            let mut names = js.stream_names();
            let mut all = vec![];
            while let Some(n) = futures_util::StreamExt::next(&mut names).await {
                all.push(n.unwrap());
            }
            for n in all {
                js.delete_stream(n).await.unwrap();
            }
            return Server {
                child: None,
                port,
                dir,
                external: Some(url),
            };
        }
        let bin = std::env::var("NATS_SERVER_BIN").unwrap_or_else(|_| "nats-server".into());
        let child = Command::new(bin)
            .args(["-js", "-a", "127.0.0.1", "-p", &port.to_string(), "-sd"])
            .arg(&dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("cannot start nats-server (set NATS_SERVER_BIN)");
        let deadline = Instant::now() + Duration::from_secs(10);
        while tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err()
        {
            assert!(Instant::now() < deadline, "nats-server did not start");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Server {
            child: Some(child),
            port,
            dir,
            external: None,
        }
    }

    fn url(&self) -> String {
        if let Some(u) = &self.external {
            return u.clone();
        }
        format!("nats://127.0.0.1:{}", self.port)
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    async fn restart(&mut self) {
        self.stop();
        let mut s = Server::start(self.port, self.dir.clone()).await;
        self.child = s.child.take();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Env {
    store: Arc<FlakyStore>,
    handler: Arc<PaymentEventConsumer>,
    metrics: Arc<Metrics>,
}

fn env(fail_first: usize) -> Env {
    let store = Arc::new(FlakyStore {
        inner: MemoryStore::new(),
        fail_first: Mutex::new(fail_first),
    });
    let core = Arc::new(ImCore::new(
        store.clone(),
        Arc::new(RecordingPusher::new()),
        Arc::new(ManualClock::new(T0)),
        CoreConfig::default(),
    ));
    Env {
        store,
        handler: Arc::new(PaymentEventConsumer::new(core)),
        metrics: Arc::new(Metrics::new()),
    }
}

fn fast_cfg(url: &str, stream: &str) -> NatsConfig {
    let mut c = NatsConfig::new(url);
    c.stream = stream.into();
    c.nak_base = Duration::from_millis(50);
    c.nak_max = Duration::from_millis(200);
    c.reconnect_base = Duration::from_millis(100);
    c.reconnect_max = Duration::from_millis(500);
    c
}

fn transfer_done(event_id: &str, id: u64, from: u64, to: u64) -> Vec<u8> {
    format!(
        r#"{{"event_id":"{event_id}","event_type":"transfer.completed","msg_type":"TRANSFER_EVENT",
        "biz_id":"{id}","event":"CLAIMED","actor_uid":{to},"amount_cent":1000,
        "event_time_ms":{T0},"from_uid":{from},"to_uid":{to},"aggregate_version":2}}"#
    )
    .into_bytes()
}

fn counter(m: &Metrics, result: &str) -> u64 {
    m.pay_events_total.with_label_values(&[result]).get()
}

async fn until<F: FnMut() -> bool>(what: &str, mut f: F) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < deadline, "timeout waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn stored(e: &Env, conv: &str) -> usize {
    e.store.latest(conv, 100).await.unwrap().len()
}

/// 流由消费端启动时创建;测试里发布方可能早于它,因此重试直到流存在。
async fn publish(url: &str, subject: &str, msg_id: &str, payload: Vec<u8>) {
    let client = async_nats::connect(url).await.unwrap();
    let js = async_nats::jetstream::new(client);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut h = async_nats::HeaderMap::new();
        h.insert("Nats-Msg-Id", msg_id);
        let r = match js
            .publish_with_headers(subject.to_string(), h, payload.clone().into())
            .await
        {
            Ok(ack) => ack.await,
            Err(e) => panic!("publish: {e}"),
        };
        match r {
            Ok(_) => return,
            Err(e) => {
                assert!(Instant::now() < deadline, "publish ack: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

fn start(cfg: NatsConfig, e: &Env) -> NatsConsumerHandle {
    nats_consumer::spawn(cfg, e.handler.clone(), e.metrics.clone())
}

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("im-nats-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[tokio::test]
#[ignore = "needs a real nats-server, see file header"]
async fn duplicate_delivery_is_deduplicated() {
    let srv = Server::start(Server::free_port(), tmpdir("dup")).await;
    let e = env(0);
    let h = start(fast_cfg(&srv.url(), "T_DUP"), &e);
    // 不同 Nats-Msg-Id => 流不会去重,模拟窗口外重投/事件重新生成 event_id
    publish(
        &srv.url(),
        "pay.events.transfer.completed",
        "a",
        transfer_done("e1", 7, 1, 2),
    )
    .await;
    publish(
        &srv.url(),
        "pay.events.transfer.completed",
        "b",
        transfer_done("e1-again", 7, 1, 2),
    )
    .await;
    until("2 outcomes", || {
        counter(&e.metrics, "success") + counter(&e.metrics, "duplicate") == 2
    })
    .await;
    assert_eq!(counter(&e.metrics, "success"), 1);
    assert_eq!(counter(&e.metrics, "duplicate"), 1);
    assert_eq!(stored(&e, "s:1:2").await, 1);
    h.shutdown().await;
}

#[tokio::test]
#[ignore = "needs a real nats-server, see file header"]
async fn transient_failure_is_redelivered_until_applied() {
    let srv = Server::start(Server::free_port(), tmpdir("retry")).await;
    let e = env(2); // 前两次落库失败
    let h = start(fast_cfg(&srv.url(), "T_RETRY"), &e);
    publish(
        &srv.url(),
        "pay.events.transfer.completed",
        "a",
        transfer_done("e1", 8, 1, 2),
    )
    .await;
    until("applied", || counter(&e.metrics, "success") == 1).await;
    assert_eq!(counter(&e.metrics, "failure"), 2);
    assert_eq!(counter(&e.metrics, "dead_letter"), 0);
    assert_eq!(stored(&e, "s:1:2").await, 1);
    h.shutdown().await;
}

#[tokio::test]
#[ignore = "needs a real nats-server, see file header"]
async fn poison_and_exhausted_events_go_to_dead_letter() {
    let srv = Server::start(Server::free_port(), tmpdir("dead")).await;
    let e = env(1000); // 存储一直失败
    let mut cfg = fast_cfg(&srv.url(), "T_DEAD");
    cfg.max_deliver = 3;
    let h = start(cfg, &e);
    publish(
        &srv.url(),
        "pay.events.transfer.completed",
        "p",
        b"not json".to_vec(),
    )
    .await;
    publish(
        &srv.url(),
        "pay.events.transfer.completed",
        "a",
        transfer_done("e1", 9, 1, 2),
    )
    .await;
    until("2 dead letters", || counter(&e.metrics, "dead_letter") == 2).await;
    // 1 次(非法载荷) + 3 次(存储失败 x max_deliver)
    assert_eq!(counter(&e.metrics, "failure"), 4);
    assert_eq!(counter(&e.metrics, "success"), 0);

    let client = async_nats::connect(&srv.url()).await.unwrap();
    let js = async_nats::jetstream::new(client);
    let stream = js.get_stream("T_DEAD").await.unwrap();
    let last = stream
        .get_last_raw_message_by_subject("pay.dead.events")
        .await
        .unwrap();
    let reason = last.headers.get("Pay-Dead-Reason").unwrap().to_string();
    assert!(reason.contains("max_deliver exceeded"), "{reason}");
    assert_eq!(last.headers.get("Pay-Deliveries").unwrap().as_str(), "3");
    h.shutdown().await;
}

#[tokio::test]
#[ignore = "needs a real nats-server, see file header"]
async fn consumer_resumes_after_server_and_consumer_restart() {
    if external_url().is_some() {
        eprintln!("NATS_TEST_URL mode: cannot restart the server, skipping");
        return;
    }
    let mut srv = Server::start(Server::free_port(), tmpdir("restart")).await;
    let e = env(0);
    let h = start(fast_cfg(&srv.url(), "T_RESTART"), &e);
    publish(
        &srv.url(),
        "pay.events.transfer.completed",
        "a",
        transfer_done("e1", 1, 1, 2),
    )
    .await;
    until("first", || counter(&e.metrics, "success") == 1).await;

    // 1) nats-server 宕机重启:客户端自动重连,继续消费
    srv.restart().await;
    publish(
        &srv.url(),
        "pay.events.transfer.completed",
        "b",
        transfer_done("e2", 2, 1, 2),
    )
    .await;
    until("after server restart", || {
        counter(&e.metrics, "success") == 2
    })
    .await;

    // 2) 消费者停止期间堆积的消息,重启后由 durable 消费者续上,且不重放已确认的
    h.shutdown().await;
    publish(
        &srv.url(),
        "pay.events.transfer.completed",
        "c",
        transfer_done("e3", 3, 1, 2),
    )
    .await;
    let h2 = start(fast_cfg(&srv.url(), "T_RESTART"), &e);
    until("after consumer restart", || {
        counter(&e.metrics, "success") == 3
    })
    .await;
    assert_eq!(counter(&e.metrics, "duplicate"), 0);
    assert_eq!(stored(&e, "s:1:2").await, 3);
    h2.shutdown().await;
}

#[tokio::test]
#[ignore = "needs a real nats-server, see file header"]
async fn starts_before_server_is_up_and_connects_with_backoff() {
    if external_url().is_some() {
        eprintln!("NATS_TEST_URL mode: server is always up, skipping");
        return;
    }
    let port = Server::free_port();
    let e = env(0);
    let url = format!("nats://127.0.0.1:{port}");
    let h = start(fast_cfg(&url, "T_LATE"), &e); // 此时服务端尚未启动,spawn 不阻塞
    tokio::time::sleep(Duration::from_millis(600)).await;
    let srv = Server::start(port, tmpdir("late")).await;
    publish(
        &srv.url(),
        "pay.events.transfer.completed",
        "a",
        transfer_done("e1", 4, 1, 2),
    )
    .await;
    until("applied", || counter(&e.metrics, "success") == 1).await;
    h.shutdown().await;
}

#[tokio::test]
#[ignore = "needs a real nats-server, see file header"]
async fn adds_dead_letter_subject_to_stream_created_by_publisher() {
    let srv = Server::start(Server::free_port(), tmpdir("prestream")).await;
    // 模拟 pay-service 先建流,只含事件主题
    let client = async_nats::connect(&srv.url()).await.unwrap();
    let js = async_nats::jetstream::new(client);
    js.create_stream(async_nats::jetstream::stream::Config {
        name: "T_PRE".into(),
        subjects: vec!["pay.events.>".into()],
        ..Default::default()
    })
    .await
    .unwrap();
    let e = env(0);
    let h = start(fast_cfg(&srv.url(), "T_PRE"), &e);
    publish(
        &srv.url(),
        "pay.events.transfer.completed",
        "p",
        b"bad".to_vec(),
    )
    .await;
    until("dead letter", || counter(&e.metrics, "dead_letter") == 1).await;
    h.shutdown().await;
}

/// 回归(混沌场景 7C):NATS 不响应(宕机/断线)时,收到停止信号后必须在宽限期内退出,
/// 不能卡在连接、建流或 flush 上等到被 SIGKILL。用一个只回 INFO/PONG、不回答任何 JetStream 请求的假服务端模拟。
#[tokio::test]
async fn shutdown_does_not_hang_when_nats_is_unresponsive() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let info = "INFO {\"server_id\":\"x\",\"version\":\"2.10.0\",\"proto\":1,\"host\":\"127.0.0.1\",\"port\":4222,\"max_payload\":1048576,\"headers\":true,\"jetstream\":true}\r\n";
                let _ = s.write_all(info.as_bytes()).await;
                let mut buf = vec![0u8; 4096];
                loop {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            if String::from_utf8_lossy(&buf[..n]).contains("PING") {
                                let _ = s.write_all(b"PONG\r\n").await;
                            }
                        }
                    }
                }
            });
        }
    });
    let e = env(0);
    let h = start(fast_cfg(&format!("nats://127.0.0.1:{port}"), "T_HANG"), &e);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let t = Instant::now();
    h.shutdown().await;
    assert!(
        t.elapsed() < Duration::from_secs(4),
        "shutdown took {:?}",
        t.elapsed()
    );
}
