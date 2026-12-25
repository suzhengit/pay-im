//! PayIM 实时 IM 层。模块划分见 docs/architecture.md §2.2。

pub mod assembly;
pub mod core;
pub mod gateway;
pub mod http_api;
pub mod metrics;
pub mod nats_consumer;
pub mod presence;

/// 由 ../proto/im.proto 生成的协议类型。
pub mod proto {
    include!(concat!(env!("OUT_DIR"), "/payim.v1.rs"));
}

use axum::{routing::get, Router};

/// 构建 HTTP 路由。
pub fn app() -> Router {
    Router::new().route("/health", get(health))
}

async fn health() -> &'static str {
    "ok"
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_returns_ok() {
        let res = app()
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let body = res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"ok");
    }

    #[test]
    fn proto_frame_default() {
        assert_eq!(proto::Frame::default().req_id, 0);
    }
}
