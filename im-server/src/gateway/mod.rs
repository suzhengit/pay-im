//! gateway 模块:WebSocket 接入、鉴权、心跳、编解码、背压。
//!
//! - [`server`]:`/ws` 与 `/metrics` 路由、连接状态机、优雅关闭。
//! - [`registry`]:`uid -> 连接` 分片注册表(含 10 万连接容量估算)。
//! - [`auth`]:JWT 本地验签。
//! - [`traits`]:与 core 解耦的 `Dispatcher` / `MessageSink`。

pub mod auth;
pub mod registry;
pub mod server;
pub mod traits;

pub use auth::{JwtVerifier, RevocationChecker};
pub use registry::{ConnSender, Platform, PushOutcome, Registry};
pub use server::{Gateway, GatewayConfig};
pub use traits::{encode_frame, ConnInfo, Dispatcher, MessageSink, NoopDispatcher};

#[cfg(test)]
mod tests;
