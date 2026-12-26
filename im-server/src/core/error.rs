use crate::proto::ErrorCode;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("not in conversation")]
    NotInConversation,
    #[error("pay order invalid: {0}")]
    PayOrderInvalid(String),
    #[error("pay order mismatch: {0}")]
    PayOrderMismatch(String),
    #[error("recall window expired")]
    RecallTimeout,
    #[error("recall forbidden: {0}")]
    RecallForbidden(String),
    #[error("message not found")]
    MsgNotFound,
    #[error("storage error: {0}")]
    Storage(String),
    #[error("internal error: {0}")]
    Internal(String),
}

pub type CoreResult<T> = Result<T, CoreError>;

impl CoreError {
    /// 映射为协议错误码。
    pub fn code(&self) -> ErrorCode {
        match self {
            CoreError::InvalidArgument(_) => ErrorCode::InvalidArgument,
            CoreError::NotInConversation => ErrorCode::NotInConversation,
            CoreError::PayOrderInvalid(_) => ErrorCode::PayOrderInvalid,
            CoreError::PayOrderMismatch(_) => ErrorCode::PayOrderMismatch,
            CoreError::RecallTimeout => ErrorCode::RecallTimeout,
            CoreError::RecallForbidden(_) => ErrorCode::RecallForbidden,
            CoreError::MsgNotFound => ErrorCode::MsgNotFound,
            CoreError::Storage(_) | CoreError::Internal(_) => ErrorCode::Internal,
        }
    }
}

impl From<sqlx::Error> for CoreError {
    fn from(e: sqlx::Error) -> Self {
        CoreError::Storage(e.to_string())
    }
}
