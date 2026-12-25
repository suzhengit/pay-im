use crate::proto::Message;

pub type Uid = u64;

/// 单聊会话 ID:`s:{min}:{max}`。
pub fn single_conv_id(a: Uid, b: Uid) -> String {
    format!("s:{}:{}", a.min(b), a.max(b))
}

/// 群聊会话 ID:`g:{group_id}`。
pub fn group_conv_id(group_id: u64) -> String {
    format!("g:{group_id}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvKind {
    Single(Uid, Uid),
    Group(u64),
}

/// 解析 conv_id。格式不合法返回 `None`。
pub fn parse_conv_id(conv_id: &str) -> Option<ConvKind> {
    let mut it = conv_id.split(':');
    match (it.next()?, it.next(), it.next(), it.next()) {
        ("s", Some(a), Some(b), None) => {
            let (a, b): (Uid, Uid) = (a.parse().ok()?, b.parse().ok()?);
            // 必须是规范形式:拒绝 "s:01:2"、"s:+1:2" 这类能解析成同一对 uid 的变体,
            // 否则同一会话可被伪造出无限多个 conv_id,在 user_conv 里制造垃圾行。
            (a != 0 && a < b && conv_id == single_conv_id(a, b)).then_some(ConvKind::Single(a, b))
        }
        ("g", Some(g), None, None) => {
            let g: u64 = g.parse().ok()?;
            (g != 0 && conv_id == group_conv_id(g)).then_some(ConvKind::Group(g))
        }
        _ => None,
    }
}

/// `append` 的结果。
#[derive(Debug, Clone)]
pub enum AppendOutcome {
    /// 新写入,消息已带 seq。
    Inserted(Message),
    /// 命中 `(sender_uid, client_msg_id)` 去重,返回首次写入的消息。
    Duplicate(Message),
}

/// 用户视角的会话摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserConv {
    pub conv_id: String,
    pub max_seq: u64,
    pub read_seq: u64,
    pub last_msg_time_ms: i64,
}

/// 已读游标推进结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadAdvance {
    /// 推进后的游标(未推进时为原值)。
    pub current: u64,
    pub advanced: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conv_id_roundtrip() {
        assert_eq!(single_conv_id(9, 3), "s:3:9");
        assert_eq!(parse_conv_id("s:3:9"), Some(ConvKind::Single(3, 9)));
        assert_eq!(parse_conv_id("g:7"), Some(ConvKind::Group(7)));
        for bad in [
            "s:9:3", "s:3:3", "s:0:3", "g:0", "x:1", "s:1", "g:1:2", "", "s:01:2", "s:+1:2",
            "g:07", "g:+7",
        ] {
            assert_eq!(parse_conv_id(bad), None, "{bad}");
        }
    }
}
