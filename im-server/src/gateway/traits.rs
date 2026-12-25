//! 网关与 core 之间的解耦接口。
//!
//! - [`Dispatcher`]:网关 -> core。由 core(任务 2.2)实现,网关在连接生命周期事件和
//!   业务帧到达时调用。
//! - [`MessageSink`]:core -> 网关。由网关的连接注册表实现,core 用它把已编码帧推给在线用户。

use async_trait::async_trait;
use bytes::Bytes;

use super::registry::{ConnSender, Platform, PushOutcome};
use crate::proto::{AuthReq, Frame};

/// 一个已鉴权连接的身份信息。可 clone,core 可以保存它以便稍后回复。
#[derive(Clone, Debug)]
pub struct ConnInfo {
    pub conn_id: u64,
    pub uid: u64,
    pub platform: Platform,
    pub device_id: String,
    pub session_id: String,
    pub peer: Option<std::net::SocketAddr>,
    /// 向本连接下发数据的句柄(有界队列,不阻塞)。
    pub sender: ConnSender,
}

/// 网关调用 core 的入口。所有方法都在连接自己的 task 里被 await,
/// 因此**实现必须快速返回**(例如只做校验并投入内部队列),否则会阻塞该连接的读。
#[async_trait]
pub trait Dispatcher: Send + Sync + 'static {
    /// 鉴权成功并注册之后调用(AuthResp 已发出)。`auth.last_seq` 可用于决定是否推 SeqNotify。
    async fn on_connect(&self, conn: &ConnInfo, auth: &AuthReq);
    /// 已鉴权连接收到除 Ping / AuthReq 外的业务帧。
    async fn on_frame(&self, conn: &ConnInfo, frame: crate::proto::Frame);
    /// 连接关闭后调用(无论原因),此时注册表中已移除该连接。
    async fn on_disconnect(&self, conn: &ConnInfo);
}

/// core 向网关下发消息的出口。所有方法非阻塞(`try_send`),队列满即视为慢消费者。
pub trait MessageSink: Send + Sync + 'static {
    /// 向该用户所有在线端推送同一份已编码帧(`Bytes` 引用计数共享,多端不重复拷贝)。
    fn push_user(&self, uid: u64, frame: Bytes) -> PushOutcome;
    /// 只推给指定平台的那个连接。
    fn push_platform(&self, uid: u64, platform: Platform, frame: Bytes) -> PushOutcome;
    /// 踢掉该用户全部连接(账号封禁/登出事件),先发 `Kick{code,reason}` 再关闭(4003)。
    fn kick_user(&self, uid: u64, reason: &str) -> usize;
    /// 用户是否在线(任意端)。
    fn is_online(&self, uid: u64) -> bool;
}

/// 把 `Frame` 编码为可共享的字节。
pub fn encode_frame(frame: &Frame) -> Bytes {
    use prost::Message;
    Bytes::from(frame.encode_to_vec())
}

/// 默认实现:什么都不做。core 尚未接入时 `main` 使用它,保证网关可独立运行与压测。
pub struct NoopDispatcher;

#[async_trait]
impl Dispatcher for NoopDispatcher {
    async fn on_connect(&self, _conn: &ConnInfo, _auth: &AuthReq) {}
    async fn on_frame(&self, _conn: &ConnInfo, _frame: Frame) {}
    async fn on_disconnect(&self, _conn: &ConnInfo) {}
}
