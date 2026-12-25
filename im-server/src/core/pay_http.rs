//! `PayOrderVerifier` 的生产实现:HTTP 调 pay-service 内部接口 `POST /internal/v1/orders/{no}/bind`。
//! 契约见 docs/internal-api.md。
//!
//! 语义:一次调用同时完成"校验 + 原子绑定"(协议文档 §8.1 第 3 步)。同一 `(订单, msg_id)` 重复调用幂等。
//! 错误分类:
//! - 订单无效/已被使用 -> `PayOrderInvalid`,金额/个数/类型与订单不符 -> `PayOrderMismatch`(都是确定性拒绝,客户端不应重试);
//! - 超时、连接失败、5xx、未识别响应 -> `Internal`(消息未发出,客户端用同一 `client_msg_id` 重试是安全的)。

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::error::{CoreError, CoreResult};
use super::service::PayOrderVerifier;
use super::types::Uid;
use crate::proto::msg_content::Content;
use crate::proto::red_packet_content::Kind;
use crate::proto::{MsgContent, MsgType};

pub const INTERNAL_KEY_HEADER: &str = "X-Internal-Key";

/// 发给 pay-service 的绑定请求体。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BindRequest {
    pub sender_uid: Uid,
    pub msg_id: u64,
    /// `RED_PACKET` 或 `TRANSFER`。
    pub msg_type: &'static str,
    /// 红包 id / 转账 id。
    pub biz_id: String,
    /// 仅红包:`NORMAL` / `LUCKY` / `EXCLUSIVE`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<&'static str>,
    /// 红包个数;转账为 1。
    pub total_count: u32,
    pub total_amount_cent: i64,
    pub currency: String,
    /// 转账收款人 / 专属红包接收者,无则 0。
    pub to_uid: Uid,
    pub expire_at_ms: i64,
}

#[derive(Debug, Deserialize)]
struct ErrBody {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

pub struct HttpPayVerifier {
    client: reqwest::Client,
    base: reqwest::Url,
    key: String,
}

/// 订单号字符集:防止把 `/`、`..`、`?` 之类拼进 URL 路径。
fn valid_order_no(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl HttpPayVerifier {
    /// `base_url` 形如 `http://pay-service:8081`。`internal_key` 为 pay-service 的 `PAY_INTERNAL_KEY`。
    pub fn new(base_url: &str, internal_key: &str, timeout: Duration) -> Result<Self, String> {
        if internal_key.is_empty() {
            return Err("pay internal key is empty".into());
        }
        let base = reqwest::Url::parse(base_url).map_err(|e| format!("invalid base url: {e}"))?;
        if !matches!(base.scheme(), "http" | "https") || base.cannot_be_a_base() {
            return Err("base url must be http(s)".into());
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(timeout)
            // 内部调用不跟随重定向,避免把内部密钥带到别处。
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            client,
            base,
            key: internal_key.to_string(),
        })
    }

    /// 从消息内容中取出订单号与绑定请求。
    pub fn build_request(
        sender_uid: Uid,
        msg_id: u64,
        msg_type: MsgType,
        content: &MsgContent,
    ) -> CoreResult<(String, BindRequest)> {
        match (msg_type, content.content.as_ref()) {
            (MsgType::RedPacket, Some(Content::RedPacket(rp))) => {
                let kind = match Kind::try_from(rp.kind) {
                    Ok(Kind::Normal) => "NORMAL",
                    Ok(Kind::Lucky) => "LUCKY",
                    Ok(Kind::Exclusive) => "EXCLUSIVE",
                    _ => {
                        return Err(CoreError::PayOrderMismatch(
                            "unknown red packet kind".into(),
                        ))
                    }
                };
                Ok((
                    rp.pay_order_no.clone(),
                    BindRequest {
                        sender_uid,
                        msg_id,
                        msg_type: "RED_PACKET",
                        biz_id: rp.red_packet_id.clone(),
                        kind: Some(kind),
                        total_count: rp.total_count,
                        total_amount_cent: rp.total_amount_cent,
                        currency: rp.currency.clone(),
                        to_uid: rp.exclusive_uid,
                        expire_at_ms: rp.expire_at_ms,
                    },
                ))
            }
            (MsgType::Transfer, Some(Content::Transfer(t))) => Ok((
                t.pay_order_no.clone(),
                BindRequest {
                    sender_uid,
                    msg_id,
                    msg_type: "TRANSFER",
                    biz_id: t.transfer_id.clone(),
                    kind: None,
                    total_count: 1,
                    total_amount_cent: t.amount_cent,
                    currency: t.currency.clone(),
                    to_uid: t.to_uid,
                    expire_at_ms: t.expire_at_ms,
                },
            )),
            _ => Err(CoreError::InvalidArgument(
                "msg_type does not match content".into(),
            )),
        }
    }
}

#[async_trait]
impl PayOrderVerifier for HttpPayVerifier {
    async fn verify_and_bind(
        &self,
        sender_uid: Uid,
        msg_id: u64,
        msg_type: MsgType,
        content: &MsgContent,
    ) -> CoreResult<()> {
        let (order_no, body) = Self::build_request(sender_uid, msg_id, msg_type, content)?;
        if !valid_order_no(&order_no) {
            return Err(CoreError::PayOrderInvalid("malformed pay_order_no".into()));
        }
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| CoreError::Internal("bad base url".into()))?
            .pop_if_empty()
            .extend(["internal", "v1", "orders", order_no.as_str(), "bind"]);

        let resp = self
            .client
            .post(url)
            .header(INTERNAL_KEY_HEADER, &self.key)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                // 不带 URL/密钥地记录,避免日志泄露。
                tracing::warn!(error = %e.without_url(), "pay-service bind request failed");
                CoreError::Internal("pay service unavailable".into())
            })?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let err: ErrBody = resp.json().await.unwrap_or(ErrBody {
            code: String::new(),
            message: String::new(),
        });
        let msg = if err.message.is_empty() {
            format!("pay service returned {status}")
        } else {
            err.message.chars().take(200).collect()
        };
        match (status.as_u16(), err.code.as_str()) {
            (_, "PAY_ORDER_MISMATCH") | (422, _) => Err(CoreError::PayOrderMismatch(msg)),
            (_, "PAY_ORDER_INVALID") | (404 | 409, _) => Err(CoreError::PayOrderInvalid(msg)),
            _ => {
                tracing::error!(%status, "unexpected pay-service response");
                Err(CoreError::Internal(format!(
                    "pay service returned {status}"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{RedPacketContent, TextContent, TransferContent};

    #[test]
    fn order_no_charset() {
        assert!(valid_order_no("po_1-A"));
        for bad in ["", "a/b", "..", "a b", "a?b", "a#b", "é", &"x".repeat(65)] {
            assert!(!valid_order_no(bad), "{bad:?}");
        }
    }

    #[test]
    fn builds_requests_from_content() {
        let rp = MsgContent {
            content: Some(Content::RedPacket(RedPacketContent {
                red_packet_id: "rp".into(),
                pay_order_no: "po".into(),
                kind: Kind::Exclusive as i32,
                total_count: 1,
                total_amount_cent: 88,
                currency: "CNY".into(),
                exclusive_uid: 7,
                ..Default::default()
            })),
        };
        let (no, r) = HttpPayVerifier::build_request(1, 9, MsgType::RedPacket, &rp).unwrap();
        assert_eq!(
            (no.as_str(), r.kind, r.to_uid, r.msg_type),
            ("po", Some("EXCLUSIVE"), 7, "RED_PACKET")
        );

        let tf = MsgContent {
            content: Some(Content::Transfer(TransferContent {
                pay_order_no: "pt".into(),
                amount_cent: 5,
                to_uid: 2,
                ..Default::default()
            })),
        };
        let (no, r) = HttpPayVerifier::build_request(1, 9, MsgType::Transfer, &tf).unwrap();
        assert_eq!(
            (no.as_str(), r.total_count, r.total_amount_cent, r.kind),
            ("pt", 1, 5, None)
        );

        // 类型与内容不一致、未知红包类型都拒绝。
        let text = MsgContent {
            content: Some(Content::Text(TextContent::default())),
        };
        assert!(HttpPayVerifier::build_request(1, 9, MsgType::RedPacket, &text).is_err());
        assert!(HttpPayVerifier::build_request(1, 9, MsgType::Transfer, &rp).is_err());
        let mut bad_kind = rp.clone();
        if let Some(Content::RedPacket(x)) = bad_kind.content.as_mut() {
            x.kind = 0;
        }
        assert!(matches!(
            HttpPayVerifier::build_request(1, 9, MsgType::RedPacket, &bad_kind),
            Err(CoreError::PayOrderMismatch(_))
        ));
    }

    #[test]
    fn constructor_validates_config() {
        let t = Duration::from_secs(1);
        assert!(HttpPayVerifier::new("http://pay:8081", "k", t).is_ok());
        assert!(HttpPayVerifier::new("http://pay:8081", "", t).is_err());
        assert!(HttpPayVerifier::new("ftp://pay", "k", t).is_err());
        assert!(HttpPayVerifier::new("not a url", "k", t).is_err());
    }
}
