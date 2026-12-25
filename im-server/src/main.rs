use std::net::SocketAddr;
use std::sync::Arc;

use im_server::assembly::{assemble, AssemblyConfig, StoreKind, Stores};
use im_server::core::payment_events::PaymentEventConsumer;
use im_server::core::{CoreConfig, HttpPayVerifier, PayOrderVerifier};
use im_server::gateway::{GatewayConfig, JwtVerifier};
use im_server::nats_consumer::{self, NatsConfig};
use jsonwebtoken::Algorithm;

/// 环境变量(均有默认值,除密钥外):
/// - `IM_HTTP_ADDR`            监听地址,默认 `0.0.0.0:8080`
/// - `IM_JWT_PUBLIC_KEY_FILE`  JWT 公钥 PEM 路径(生产)
/// - `IM_JWT_ALG`              `ES256`(默认)或 `RS256`
/// - `IM_JWT_KID`              可选,与 token header 的 kid 匹配
/// - `IM_JWT_DEV_HS256_SECRET` 仅开发/压测:HS256 共享密钥(建议 ≥32 字节;`IM_ENV=production` 时拒绝启动)
/// - `IM_ENV`                  `production` 时禁用 HS256 开发密钥
/// - `IM_METRICS_TOKEN`        设置后 `/metrics` 需要 `Authorization: Bearer <token>`
/// - `IM_MAX_CONNECTIONS`      单机连接上限,默认 120000
/// - `IM_HEARTBEAT_INTERVAL_S` 心跳间隔,默认 25
/// - `IM_LISTEN_BACKLOG`       listen backlog,默认 4096(受内核 somaxconn 限制)
/// - `IM_SHUTDOWN_SPREAD_MS`   优雅关闭抖动窗口,默认 5000
/// - `IM_STORE`                `memory`(默认,重启丢数据)或 `postgres`
/// - `IM_DATABASE_URL`         `IM_STORE=postgres` 时必填;启动时自动执行 migrations
/// - `IM_DB_MAX_CONNECTIONS`   连接池大小,默认 20
/// - `IM_NODE_ID`              msg_id 节点号 0..1024,多实例必须各不相同,默认 0
/// - `IM_INTERNAL_KEY`         内部接口 `X-Internal-Key`(≥16 字节);未配置则 `/internal/**` 全部 403
/// - `IM_PAY_BASE_URL`         pay-service 地址(如 `http://pay-service:8081`);设置后启用红包/转账支付单校验
/// - `IM_PAY_INTERNAL_KEY`     调 pay-service 内部接口用的密钥(= pay-service 的 `PAY_INTERNAL_KEY`),设置了 `IM_PAY_BASE_URL` 时必填
/// - `IM_PAY_TIMEOUT_MS`       调 pay-service 的总超时,默认 5000
/// - `IM_NATS_URL`             设置后启用支付事件的 NATS JetStream 消费(如 `nats://nats:4222`);未设置则不启用
/// - `IM_NATS_STREAM`          流名,默认 `PAY_EVENTS`
/// - `IM_NATS_CONSUMER`        durable 消费者名,默认 `im-server-payment`
/// - `IM_NATS_MAX_DELIVER`     最大投递次数,超过转死信主题,默认 10
fn env_parse<T: std::str::FromStr>(key: &str, default: T) -> T {
    match std::env::var(key) {
        Ok(v) => v.parse().unwrap_or_else(|_| panic!("invalid {key}: {v}")),
        Err(_) => default,
    }
}

fn build_verifier() -> JwtVerifier {
    let mut v = JwtVerifier::new();
    if let Ok(path) = std::env::var("IM_JWT_PUBLIC_KEY_FILE") {
        let alg = match std::env::var("IM_JWT_ALG").as_deref() {
            Ok("RS256") => Algorithm::RS256,
            Ok("ES256") | Err(_) => Algorithm::ES256,
            Ok(other) => panic!("unsupported IM_JWT_ALG: {other}"),
        };
        let pem = std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
        let kid = std::env::var("IM_JWT_KID").ok();
        v.add_pem(kid.as_deref(), alg, &pem)
            .expect("invalid JWT public key");
    }
    if let Ok(secret) = std::env::var("IM_JWT_DEV_HS256_SECRET") {
        assert!(
            std::env::var("IM_ENV").as_deref() != Ok("production"),
            "IM_JWT_DEV_HS256_SECRET must not be set when IM_ENV=production"
        );
        if secret.len() < 32 {
            tracing::warn!("IM_JWT_DEV_HS256_SECRET is shorter than 32 bytes (dev only)");
        }
        tracing::warn!(
            "IM_JWT_DEV_HS256_SECRET is set: HS256 dev tokens accepted. NEVER use in production"
        );
        v.add_dev_hs256(secret.as_bytes());
    }
    assert!(
        !v.is_empty(),
        "no JWT key configured: set IM_JWT_PUBLIC_KEY_FILE (or IM_JWT_DEV_HS256_SECRET for dev)"
    );
    v
}

async fn wait_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("sigterm handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let addr: SocketAddr = std::env::var("IM_HTTP_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8080".into())
        .parse()
        .expect("invalid IM_HTTP_ADDR");

    let defaults = GatewayConfig::default();
    let heartbeat_interval_s = env_parse("IM_HEARTBEAT_INTERVAL_S", defaults.heartbeat_interval_s);
    let cfg = GatewayConfig {
        max_connections: env_parse("IM_MAX_CONNECTIONS", defaults.max_connections),
        heartbeat_interval_s,
        // 协议:3 × 心跳间隔未收到任何帧即断开。
        idle_timeout: std::time::Duration::from_secs(u64::from(heartbeat_interval_s) * 3),
        shutdown_spread: std::time::Duration::from_millis(env_parse(
            "IM_SHUTDOWN_SPREAD_MS",
            5000u64,
        )),
        ..defaults
    };
    let kind = StoreKind::parse(
        std::env::var("IM_STORE").ok().as_deref(),
        std::env::var("IM_DATABASE_URL").ok().as_deref(),
        env_parse("IM_DB_MAX_CONNECTIONS", 20u32),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let stores = Stores::open(&kind)
        .await
        .unwrap_or_else(|e| panic!("open store failed: {e}"));
    tracing::info!(
        store = match kind {
            StoreKind::Memory => "memory",
            StoreKind::Postgres { .. } => "postgres",
        },
        "store ready"
    );
    if kind == StoreKind::Memory {
        tracing::warn!("IM_STORE=memory: messages are lost on restart (dev only)");
    }

    let pay_verifier: Option<Arc<dyn PayOrderVerifier>> = match std::env::var("IM_PAY_BASE_URL") {
        Ok(base) if !base.is_empty() => {
            let key = std::env::var("IM_PAY_INTERNAL_KEY")
                .ok()
                .filter(|k| !k.is_empty())
                .expect("IM_PAY_BASE_URL is set but IM_PAY_INTERNAL_KEY is missing");
            let timeout = std::time::Duration::from_millis(env_parse("IM_PAY_TIMEOUT_MS", 5000u64));
            Some(Arc::new(
                HttpPayVerifier::new(&base, &key, timeout)
                    .unwrap_or_else(|e| panic!("invalid pay-service config: {e}")),
            ))
        }
        _ => {
            tracing::warn!("IM_PAY_BASE_URL not set: red packet / transfer messages are rejected");
            None
        }
    };
    let internal_key = std::env::var("IM_INTERNAL_KEY").ok();
    if internal_key.as_deref().map_or(true, |k| {
        k.len() < im_server::http_api::MIN_INTERNAL_KEY_LEN
    }) {
        tracing::warn!(
            "IM_INTERNAL_KEY not set or shorter than 16 bytes: /internal/v1/* returns 403"
        );
    }

    let core_defaults = CoreConfig::default();
    let mut acfg = AssemblyConfig::new(build_verifier(), stores);
    acfg.gateway = cfg;
    acfg.core = CoreConfig {
        node_id: env_parse("IM_NODE_ID", core_defaults.node_id),
        ..core_defaults
    };
    acfg.pay_verifier = pay_verifier;
    acfg.internal_key = internal_key;
    acfg.metrics_token = std::env::var("IM_METRICS_TOKEN").ok();
    let im_server::assembly::Assembled {
        router: app,
        gateway,
        core,
    } = assemble(acfg);

    let nats = match std::env::var("IM_NATS_URL").ok().filter(|u| !u.is_empty()) {
        Some(url) => {
            let mut ncfg = NatsConfig::new(url);
            if let Ok(v) = std::env::var("IM_NATS_STREAM") {
                ncfg.stream = v;
            }
            if let Ok(v) = std::env::var("IM_NATS_CONSUMER") {
                ncfg.consumer = v;
            }
            ncfg.max_deliver = env_parse("IM_NATS_MAX_DELIVER", ncfg.max_deliver);
            // 后台连接并带退避重连,不阻塞网关启动。
            Some(nats_consumer::spawn(
                ncfg,
                Arc::new(PaymentEventConsumer::new(core)),
                gateway.metrics().clone(),
            ))
        }
        None => {
            tracing::info!("IM_NATS_URL not set: payment event consumption from NATS is disabled");
            None
        }
    };

    tracing::info!(%addr, "im-server listening");
    // 默认 backlog(tokio 为 1024,macOS 内核上限 128)在重连风暴下会丢 SYN;显式放大,
    // 实际生效值仍受内核 somaxconn 限制。
    let socket = if addr.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    socket.set_reuseaddr(true)?;
    socket.bind(addr)?;
    let listener = socket.listen(env_parse("IM_LISTEN_BACKLOG", 4096u32))?;
    let gw = gateway.clone();
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        wait_signal().await;
        tracing::info!("shutdown signal received");
        gw.shutdown().await;
    })
    .await?;
    if let Some(n) = nats {
        n.shutdown().await;
    }
    Ok(())
}
