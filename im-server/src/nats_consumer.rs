//! 支付事件的 NATS JetStream 消费端。设计与主题约定见 docs/consistency.md §8。
//!
//! 语义:
//! - durable 拉取消费者 + 显式 ack,至少一次投递;幂等由 [`PaymentEventConsumer`] 的业务键去重保证。
//! - `handle` 成功(新写入或重复)→ ack;永久错误(载荷非法/无法定位会话)→ 转死信主题后 ack;
//!   暂时性错误 → nak 并按退避延迟重投,达到 `max_deliver` 次仍失败 → 转死信主题后 ack。
//! - 连接/建流失败带指数退避重连,不阻塞网关启动;`cancel` 后处理完手头一条消息再退出(未 ack 的由服务端重投)。

use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::{
    self,
    consumer::{pull, AckPolicy, DeliverPolicy},
    message::AckKind,
    stream,
};
use futures_util::StreamExt;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::core::payment_events::{ConsumeError, HandleOutcome, PaymentEventConsumer};
use crate::metrics::Metrics;

#[derive(Debug, Clone)]
pub struct NatsConfig {
    pub url: String,
    pub stream: String,
    /// 流绑定的主题(含死信主题,使死信同样持久化)。
    pub stream_subjects: Vec<String>,
    pub consumer: String,
    pub filter_subject: String,
    pub dead_subject: String,
    pub max_deliver: i64,
    pub ack_wait: Duration,
    pub nak_base: Duration,
    pub nak_max: Duration,
    pub reconnect_base: Duration,
    pub reconnect_max: Duration,
}

impl NatsConfig {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            stream: "PAY_EVENTS".into(),
            stream_subjects: vec!["pay.events.>".into(), "pay.dead.>".into()],
            consumer: "im-server-payment".into(),
            filter_subject: "pay.events.>".into(),
            dead_subject: "pay.dead.events".into(),
            max_deliver: 10,
            ack_wait: Duration::from_secs(30),
            nak_base: Duration::from_secs(1),
            nak_max: Duration::from_secs(60),
            reconnect_base: Duration::from_secs(1),
            reconnect_max: Duration::from_secs(30),
        }
    }
}

/// 第 `delivered` 次投递失败后的重投延迟:`min(base·2^(delivered-1), max)`。
pub fn backoff(base: Duration, max: Duration, delivered: i64) -> Duration {
    let exp = (delivered.max(1) - 1).min(20) as u32;
    base.saturating_mul(1u32 << exp).min(max)
}

/// 收到停止信号后,等待消费会话收尾的最长时间。
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

pub struct NatsConsumerHandle {
    cancel: CancellationToken,
    join: JoinHandle<()>,
}

impl NatsConsumerHandle {
    /// 停止拉取,等待在途消息处理完毕。
    pub async fn shutdown(self) {
        self.cancel.cancel();
        let _ = self.join.await;
    }
}

/// 在后台启动消费循环,立即返回。
pub fn spawn(
    cfg: NatsConfig,
    handler: Arc<PaymentEventConsumer>,
    metrics: Arc<Metrics>,
) -> NatsConsumerHandle {
    let cancel = CancellationToken::new();
    let c = cancel.clone();
    let join = tokio::spawn(async move { run(cfg, handler, metrics, c).await });
    NatsConsumerHandle { cancel, join }
}

async fn run(
    cfg: NatsConfig,
    handler: Arc<PaymentEventConsumer>,
    metrics: Arc<Metrics>,
    cancel: CancellationToken,
) {
    let mut delay = cfg.reconnect_base;
    loop {
        let sess = session(&cfg, &handler, &metrics, &cancel);
        tokio::pin!(sess);
        let res = tokio::select! {
            r = &mut sess => r,
            _ = cancel.cancelled() => {
                // 正常情况下 session 自己会在 select 里看到取消并返回。NATS 不可用时它可能卡在
                // 连接/建流/flush 上(请求会一直等重连),不能因此拖住进程退出(见 docs/chaos-report.md 场景 7C)。
                match tokio::time::timeout(SHUTDOWN_GRACE, &mut sess).await {
                    Ok(r) => r,
                    Err(_) => {
                        tracing::warn!("nats payment consumer did not stop within grace period, abandoning");
                        return;
                    }
                }
            }
        };
        match res {
            Ok(()) => {
                tracing::info!("nats payment consumer stopped");
                return;
            }
            Err(e) => {
                tracing::warn!(error = %e, retry_in_ms = delay.as_millis() as u64, "nats payment consumer failed, will reconnect");
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(delay) => {}
                }
                delay = (delay * 2).min(cfg.reconnect_max);
            }
        }
    }
}

type BoxErr = Box<dyn std::error::Error + Send + Sync>;

/// 一次完整会话:连接 → 建流/消费者 → 消费直到取消(Ok)或出错(Err,由外层退避重连)。
async fn session(
    cfg: &NatsConfig,
    handler: &PaymentEventConsumer,
    metrics: &Metrics,
    cancel: &CancellationToken,
) -> Result<(), BoxErr> {
    let client = tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        c = async_nats::ConnectOptions::new()
            .connection_timeout(Duration::from_secs(5))
            .connect(&cfg.url) => c?,
    };
    let js = jetstream::new(client.clone());
    let stream = js
        .get_or_create_stream(stream::Config {
            name: cfg.stream.clone(),
            subjects: cfg.stream_subjects.clone(),
            storage: stream::StorageType::File,
            duplicate_window: Duration::from_secs(120),
            ..Default::default()
        })
        .await?;
    // 流可能由发布端先建(只含事件主题):补上死信主题,否则死信发布会因无流而失败。
    let mut scfg = stream.cached_info().config.clone();
    let missing: Vec<String> = cfg
        .stream_subjects
        .iter()
        .filter(|s| !scfg.subjects.contains(s))
        .cloned()
        .collect();
    if !missing.is_empty() {
        scfg.subjects.extend(missing);
        js.update_stream(scfg).await?;
    }
    let consumer = stream
        .get_or_create_consumer(
            &cfg.consumer,
            pull::Config {
                durable_name: Some(cfg.consumer.clone()),
                ack_policy: AckPolicy::Explicit,
                deliver_policy: DeliverPolicy::All,
                filter_subject: cfg.filter_subject.clone(),
                max_deliver: cfg.max_deliver,
                ack_wait: cfg.ack_wait,
                ..Default::default()
            },
        )
        .await?;
    let mut messages = consumer.messages().await?;
    tracing::info!(url = %cfg.url, stream = %cfg.stream, consumer = %cfg.consumer, "nats payment consumer ready");

    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => {
                // 断线时 flush 会一直等重连,限时即可;未 ack 的消息由服务端重投。
                let _ = tokio::time::timeout(Duration::from_secs(1), client.flush()).await;
                return Ok(());
            }
            n = messages.next() => n,
        };
        match next {
            None => return Err("message stream ended".into()),
            Some(Err(e)) => {
                // 心跳丢失等:客户端会自行重连,流通常继续可用;仅记录。
                tracing::warn!(error = %e, "nats pull stream error");
            }
            Some(Ok(msg)) => process(cfg, &js, handler, metrics, msg).await,
        }
    }
}

async fn process(
    cfg: &NatsConfig,
    js: &jetstream::Context,
    handler: &PaymentEventConsumer,
    metrics: &Metrics,
    msg: jetstream::Message,
) {
    let (delivered, stream_seq) = match msg.info() {
        Ok(i) => (i.delivered, i.stream_sequence),
        Err(_) => (1, 0),
    };
    let count = |r: &str| metrics.pay_events_total.with_label_values(&[r]).inc();
    match handler.handle(&msg.payload).await {
        Ok(outcome) => {
            // ack 丢失只会导致重投,而重投会命中去重,因此无需 double_ack。
            if msg.ack().await.is_err() {
                tracing::warn!(stream_seq, "ack failed, event will be redelivered");
            }
            match outcome {
                HandleOutcome::Applied { .. } => count("success"),
                HandleOutcome::Duplicate { .. } => count("duplicate"),
            }
        }
        Err(e) => {
            count("failure");
            let exhausted = delivered >= cfg.max_deliver;
            if e.is_retryable() && !exhausted {
                let d = backoff(cfg.nak_base, cfg.nak_max, delivered);
                tracing::warn!(error = %e, delivered, delay_ms = d.as_millis() as u64, "payment event failed, nak");
                let _ = msg.ack_with(AckKind::Nak(Some(d))).await;
                return;
            }
            let reason = if e.is_retryable() {
                format!("max_deliver exceeded: {e}")
            } else {
                permanent_reason(&e)
            };
            match dead_letter(cfg, js, &msg, &reason, delivered, stream_seq).await {
                Ok(()) => {
                    count("dead_letter");
                    tracing::error!(%reason, delivered, stream_seq, "payment event moved to dead letter");
                    let _ = msg.ack().await;
                }
                Err(de) => {
                    // 死信也写不进去:不能丢,nak 后继续重投(max_deliver 之外的最后手段由对账兜底)。
                    tracing::error!(error = %de, "dead letter publish failed, nak");
                    let d = backoff(cfg.nak_base, cfg.nak_max, delivered);
                    let _ = msg.ack_with(AckKind::Nak(Some(d))).await;
                }
            }
        }
    }
}

fn permanent_reason(e: &ConsumeError) -> String {
    format!("permanent: {e}")
}

async fn dead_letter(
    cfg: &NatsConfig,
    js: &jetstream::Context,
    msg: &jetstream::Message,
    reason: &str,
    delivered: i64,
    stream_seq: u64,
) -> Result<(), BoxErr> {
    let mut h = async_nats::HeaderMap::new();
    h.insert(
        "Pay-Dead-Reason",
        reason.replace(['\r', '\n'], " ").as_str(),
    );
    h.insert("Pay-Original-Subject", msg.subject.as_str());
    h.insert("Pay-Deliveries", delivered.to_string().as_str());
    // 以原消息流序号去重,死信发布本身也可安全重试。
    h.insert("Nats-Msg-Id", format!("dead-{stream_seq}").as_str());
    js.publish_with_headers(cfg.dead_subject.clone(), h, msg.payload.clone())
        .await?
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        let (b, m) = (Duration::from_secs(1), Duration::from_secs(60));
        assert_eq!(backoff(b, m, 1), Duration::from_secs(1));
        assert_eq!(backoff(b, m, 2), Duration::from_secs(2));
        assert_eq!(backoff(b, m, 4), Duration::from_secs(8));
        assert_eq!(backoff(b, m, 7), Duration::from_secs(60));
        assert_eq!(backoff(b, m, 1000), Duration::from_secs(60));
        assert_eq!(backoff(b, m, 0), Duration::from_secs(1));
    }

    #[test]
    fn default_config_matches_docs() {
        let c = NatsConfig::new("nats://x");
        assert_eq!(c.stream, "PAY_EVENTS");
        assert_eq!(c.filter_subject, "pay.events.>");
        assert!(c.stream_subjects.contains(&c.filter_subject));
        assert!(c.dead_subject.starts_with("pay.dead."));
    }
}
