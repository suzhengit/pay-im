//! 与 gateway 的衔接:
//! - [`SinkPusher`]:`core::Pusher` -> gateway `MessageSink`(core 向连接推送)。
//! - [`CoreDispatcher`]:实现 gateway 的 `Dispatcher`(连接帧 -> core)。
//!
//! gateway 要求 `on_frame` 快速返回,所以每个连接有一条有界队列和一个串行 worker:
//! 同一连接上的请求按到达顺序处理(保证同一发送者 seq 与发送顺序一致),且不阻塞连接的读循环。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::mpsc;

use super::pusher::Pusher;
use super::service::{ImCore, Session};
use super::types::Uid;
use crate::gateway::registry::{ConnSender, Platform};
use crate::gateway::traits::{encode_frame, ConnInfo, Dispatcher, MessageSink};
use crate::proto::frame::Body;
use crate::proto::{
    AuthReq, ErrorCode, ErrorResp, Frame, Message, PushMsg, ReadReceiptPush, RecallPush, SeqNotify,
};

const CONN_QUEUE: usize = 256;

// ---------------------------------------------------------------- core -> 连接

pub struct SinkPusher {
    sink: Arc<dyn MessageSink>,
}

impl SinkPusher {
    pub fn new(sink: Arc<dyn MessageSink>) -> Self {
        Self { sink }
    }

    /// 推送一帧;`exclude` 非空时跳过该设备所在平台(同 uid 同平台仅一个连接)。
    fn push(&self, uid: Uid, exclude: Option<&Session>, body: Body) -> usize {
        let bytes = encode_frame(&Frame {
            req_id: 0,
            body: Some(body),
        });
        match exclude.and_then(|s| s.platform) {
            None => self.sink.push_user(uid, bytes).delivered,
            Some(skip) => Platform::ALL
                .iter()
                .filter(|p| **p != skip)
                .map(|p| self.sink.push_platform(uid, *p, bytes.clone()).delivered)
                .sum(),
        }
    }
}

#[async_trait]
impl Pusher for SinkPusher {
    async fn push_msg(&self, uid: Uid, exclude: Option<&Session>, msg: &Message) -> usize {
        self.push(
            uid,
            exclude,
            Body::PushMsg(PushMsg {
                msg: Some(msg.clone()),
            }),
        )
    }

    async fn push_read(
        &self,
        uid: Uid,
        exclude: Option<&Session>,
        push: &ReadReceiptPush,
    ) -> usize {
        self.push(uid, exclude, Body::ReadPush(push.clone()))
    }

    async fn push_recall(&self, uid: Uid, exclude: Option<&Session>, push: &RecallPush) -> usize {
        self.push(uid, exclude, Body::RecallPush(push.clone()))
    }

    async fn push_seq_notify(&self, uid: Uid, notify: &SeqNotify) -> usize {
        self.push(uid, None, Body::SeqNotify(notify.clone()))
    }
}

// ---------------------------------------------------------------- 连接 -> core

pub struct CoreDispatcher {
    core: Arc<ImCore>,
    workers: Mutex<HashMap<u64, mpsc::Sender<Box<Frame>>>>,
}

impl CoreDispatcher {
    pub fn new(core: Arc<ImCore>) -> Self {
        Self {
            core,
            workers: Mutex::new(HashMap::new()),
        }
    }

    fn session(conn: &ConnInfo) -> Session {
        Session::new(conn.uid, conn.device_id.clone()).with_platform(conn.platform)
    }
}

fn reply(sender: &ConnSender, req_id: u64, body: Body) {
    sender.try_push(encode_frame(&Frame {
        req_id,
        body: Some(body),
    }));
}

fn error_body(code: ErrorCode, message: &str) -> Body {
    Body::Error(ErrorResp {
        code: code as i32,
        message: message.to_string(),
    })
}

async fn handle(core: &ImCore, who: &Session, sender: &ConnSender, frame: Frame) {
    let req_id = frame.req_id;
    match frame.body {
        Some(Body::SendMsgReq(req)) => {
            reply(sender, req_id, Body::SendMsgAck(core.send(who, req).await));
        }
        Some(Body::SyncReq(req)) => match core.sync(who, req).await {
            Ok(resp) => reply(sender, req_id, Body::SyncResp(resp)),
            Err(e) => reply(sender, req_id, error_body(e.code(), &e.to_string())),
        },
        Some(Body::ReadReq(req)) => {
            reply(
                sender,
                req_id,
                Body::ReadAck(core.mark_read(who, req).await),
            );
        }
        Some(Body::PushAck(ack)) => {
            if let Err(e) = core.ack_push(who, &ack).await {
                tracing::debug!(uid = who.uid, error = %e, "push_ack rejected");
            }
        }
        Some(Body::RecallReq(req)) => {
            reply(sender, req_id, Body::RecallAck(core.recall(who, req).await));
        }
        // 其余未实现;未知分支忽略以保持向前兼容(协议文档 §10)。
        Some(other) => {
            tracing::debug!(uid = who.uid, ?other, "frame not handled by core");
            reply(
                sender,
                req_id,
                error_body(ErrorCode::InvalidArgument, "unsupported frame"),
            );
        }
        None => {}
    }
}

#[async_trait]
impl Dispatcher for CoreDispatcher {
    async fn on_connect(&self, conn: &ConnInfo, auth: &AuthReq) {
        let who = Self::session(conn);
        // 队列元素装箱:tokio mpsc 的槽按块分配,元素是 Frame 本体时每块要占 32 × size_of::<Frame>(),
        // 装箱后每槽只是一个指针。与下面两处 Box::pin 合计,空闲连接的进程 RSS 实测由约 24.7 KB
        // 降到约 17.5 KB(docs/performance-report.md「优化 1」)。
        let (tx, mut rx) = mpsc::channel::<Box<Frame>>(CONN_QUEUE);
        self.workers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(conn.conn_id, tx);
        let core = self.core.clone();
        let sender = conn.sender.clone();
        let last_seq = auth.last_seq.clone();
        tokio::spawn(async move {
            // 重连提示:有新 seq 的会话,客户端据此发 SyncReq。
            // 子 future 装箱:否则 worker task 的体积 = 最大子 future 的状态机,每个空闲连接都要为它付内存。
            match Box::pin(core.connect_hints(&who, &last_seq)).await {
                Ok(hints) => {
                    for n in hints {
                        reply(&sender, 0, Body::SeqNotify(n));
                    }
                }
                Err(e) => tracing::warn!(uid = who.uid, error = %e, "connect_hints failed"),
            }
            // 通道关闭(on_disconnect 移除发送端)后 worker 自然退出。
            while let Some(frame) = rx.recv().await {
                Box::pin(handle(&core, &who, &sender, *frame)).await;
            }
        });
    }

    async fn on_frame(&self, conn: &ConnInfo, frame: Frame) {
        let tx = self
            .workers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&conn.conn_id)
            .cloned();
        let Some(tx) = tx else { return };
        if let Err(mpsc::error::TrySendError::Full(f)) = tx.try_send(Box::new(frame)) {
            reply(
                &conn.sender,
                f.req_id,
                error_body(ErrorCode::RateLimited, "too many pending requests"),
            );
        }
    }

    async fn on_disconnect(&self, conn: &ConnInfo) {
        self.workers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&conn.conn_id);
    }
}
