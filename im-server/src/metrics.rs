//! Prometheus 指标。每个 `Metrics` 持有独立的 `Registry`(不用全局默认 registry),
//! 便于测试并行与多实例。
//!
//! 标签基数刻意保持很小(只有枚举型 reason/direction),10 万连接下不会产生按用户/连接的序列。

use prometheus::{Encoder, IntCounter, IntCounterVec, IntGauge, Opts, Registry, TextEncoder};

#[derive(Clone)]
pub struct Metrics {
    registry: Registry,
    /// 当前在线连接数(已鉴权)。
    pub online_connections: IntGauge,
    /// 当前在线用户数(去重 uid)。
    pub online_users: IntGauge,
    /// 当前已建立的 WebSocket 数(含未鉴权)。
    pub open_sockets: IntGauge,
    /// 累计接入连接数。
    pub connections_total: IntCounter,
    /// 累计断开,按原因分类。
    pub disconnects_total: IntCounterVec,
    /// 鉴权失败,按原因分类。
    pub auth_failures_total: IntCounterVec,
    /// 上行/下行帧数,label direction=in|out。
    pub frames_total: IntCounterVec,
    /// 上行/下行字节数,label direction=in|out。
    pub bytes_total: IntCounterVec,
    /// 下发被丢弃,label reason=queue_full|offline。
    pub push_dropped_total: IntCounterVec,
    /// 多端互踢次数。
    pub kicks_total: IntCounter,
    /// 被限流的上行帧数。
    pub rate_limited_total: IntCounter,
    /// 支付事件消费结果,label result=success|duplicate|failure|dead_letter。
    pub pay_events_total: IntCounterVec,
}

fn must<T>(r: prometheus::Result<T>) -> T {
    // 指标名/标签都是编译期常量,注册失败只可能是编程错误。
    r.expect("invalid metric definition")
}

impl Metrics {
    pub fn new() -> Self {
        let registry = Registry::new_custom(Some("im".into()), None).expect("registry");
        let gauge = |name: &str, help: &str| {
            let g = must(IntGauge::with_opts(Opts::new(name, help)));
            must(registry.register(Box::new(g.clone())));
            g
        };
        let counter = |name: &str, help: &str| {
            let c = must(IntCounter::with_opts(Opts::new(name, help)));
            must(registry.register(Box::new(c.clone())));
            c
        };
        let counter_vec = |name: &str, help: &str, labels: &[&str]| {
            let c = must(IntCounterVec::new(Opts::new(name, help), labels));
            must(registry.register(Box::new(c.clone())));
            c
        };
        Self {
            online_connections: gauge("online_connections", "Authenticated connections"),
            online_users: gauge("online_users", "Distinct online users"),
            open_sockets: gauge("open_sockets", "Open websockets incl. unauthenticated"),
            connections_total: counter("connections_total", "Accepted websocket connections"),
            disconnects_total: counter_vec("disconnects_total", "Disconnects", &["reason"]),
            auth_failures_total: counter_vec("auth_failures_total", "Auth failures", &["reason"]),
            frames_total: counter_vec("frames_total", "Frames", &["direction"]),
            bytes_total: counter_vec("bytes_total", "Bytes", &["direction"]),
            push_dropped_total: counter_vec("push_dropped_total", "Dropped pushes", &["reason"]),
            kicks_total: counter("kicks_total", "Multi-device kicks"),
            rate_limited_total: counter("rate_limited_total", "Rate limited inbound frames"),
            pay_events_total: counter_vec(
                "pay_events_total",
                "Payment events consumed from NATS",
                &["result"],
            ),
            registry,
        }
    }

    /// 渲染 Prometheus 文本格式。
    pub fn render(&self) -> String {
        let mut buf = Vec::new();
        if TextEncoder::new()
            .encode(&self.registry.gather(), &mut buf)
            .is_err()
        {
            return String::new();
        }
        String::from_utf8(buf).unwrap_or_default()
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_contains_registered_series() {
        let m = Metrics::new();
        m.online_connections.set(3);
        m.frames_total.with_label_values(&["in"]).inc_by(5);
        let out = m.render();
        assert!(out.contains("im_online_connections 3"), "{out}");
        assert!(out.contains("im_frames_total{direction=\"in\"} 5"), "{out}");
    }
}
