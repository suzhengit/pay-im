use std::net::SocketAddr;
use std::sync::Arc;

use im_server::gateway::{Gateway, GatewayConfig, JwtVerifier};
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
    let gateway = Arc::new(
        Gateway::new(cfg, build_verifier())
            .with_metrics_token(std::env::var("IM_METRICS_TOKEN").ok()),
    );
    let app = im_server::app().merge(gateway.router());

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
    .await
}
