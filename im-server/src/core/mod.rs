//! core 模块:消息收发、会话、离线消息、已读回执、群路由。
//!
//! 分层:
//! - [`store`]:存储抽象(`MessageStore`),[`memory`] 内存实现(测试/单机体验),[`pg`] Postgres 实现。
//! - [`service`]:`ImCore` 业务编排(校验、去重、seq、落库、推送、同步、已读)。
//! - [`pusher`]:`Pusher` 在线推送接口;[`adapter`] 把它接到 gateway 的 `MessageSink`,
//!   并实现 gateway 的 `Dispatcher`(帧入口)。
//!
//! 群聊扇出策略见 docs/group-fanout.md。

pub mod adapter;
pub mod clock;
pub mod error;
pub mod memory;
pub mod msg_id;
pub mod pay_http;
pub mod payment_events;
pub mod pg;
pub mod pusher;
pub mod service;
pub mod social;
pub mod store;
pub mod testing;
pub mod types;

pub use adapter::{CoreDispatcher, SinkPusher};
pub use clock::{Clock, SystemClock};
pub use error::{CoreError, CoreResult};
pub use memory::MemoryStore;
pub use pay_http::HttpPayVerifier;
pub use pg::PgStore;
pub use pusher::Pusher;
pub use service::{CoreConfig, ImCore, PayOrderVerifier, Session, SystemTarget};
pub use social::{GroupInfo, SocialStore};
pub use store::MessageStore;
