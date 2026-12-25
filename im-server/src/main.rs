use std::net::SocketAddr;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let addr: SocketAddr = std::env::var("IM_HTTP_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8080".into())
        .parse()
        .expect("invalid IM_HTTP_ADDR");
    tracing::info!(%addr, "im-server listening");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, im_server::app()).await
}
