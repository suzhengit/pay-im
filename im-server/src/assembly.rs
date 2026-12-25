//! 启动装配:把 gateway、core(`CoreDispatcher`)、存储、HTTP 接口接成一个可服务的 `Router`。
//! `main` 与端到端测试共用同一份装配,保证测的就是上线的链路。

use std::sync::Arc;

use axum::Router;

use crate::core::{
    Clock, CoreConfig, CoreDispatcher, CoreError, CoreResult, ImCore, MemoryStore, MessageStore,
    PayOrderVerifier, PgStore, SinkPusher, SocialStore, SystemClock,
};
use crate::gateway::{Gateway, GatewayConfig, JwtVerifier};
use crate::http_api::{self, ApiState};

/// 存储后端。环境变量 `IM_STORE=memory|postgres` 选择。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreKind {
    /// 进程内存,重启丢数据。仅用于单机体验与测试。
    Memory,
    Postgres {
        url: String,
        max_connections: u32,
    },
}

impl StoreKind {
    /// 由环境变量取值解析。未设置 `IM_STORE` 时为 `memory`;`postgres` 必须提供数据库 URL。
    pub fn parse(
        store: Option<&str>,
        database_url: Option<&str>,
        max_connections: u32,
    ) -> Result<Self, String> {
        match store.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("memory") => Ok(Self::Memory),
            Some("postgres") => {
                let url = database_url
                    .filter(|u| !u.is_empty())
                    .ok_or("IM_STORE=postgres requires IM_DATABASE_URL")?;
                Ok(Self::Postgres {
                    url: url.to_string(),
                    max_connections,
                })
            }
            Some(other) => Err(format!(
                "unsupported IM_STORE: {other} (expected memory|postgres)"
            )),
        }
    }
}

/// 一个存储后端同时实现消息存储与社交存储。
#[derive(Clone)]
pub struct Stores {
    pub messages: Arc<dyn MessageStore>,
    pub social: Arc<dyn SocialStore>,
}

impl Stores {
    pub fn memory() -> Self {
        let s = Arc::new(MemoryStore::new());
        Self {
            messages: s.clone(),
            social: s,
        }
    }

    /// 打开存储。Postgres 会连接并自动执行 `migrations/`。
    pub async fn open(kind: &StoreKind) -> CoreResult<Self> {
        match kind {
            StoreKind::Memory => Ok(Self::memory()),
            StoreKind::Postgres {
                url,
                max_connections,
            } => {
                let pg = PgStore::connect(url, *max_connections).await?;
                pg.migrate().await?;
                let s = Arc::new(pg);
                Ok(Self {
                    messages: s.clone(),
                    social: s,
                })
            }
        }
    }
}

pub struct AssemblyConfig {
    pub gateway: GatewayConfig,
    pub core: CoreConfig,
    pub jwt: JwtVerifier,
    pub stores: Stores,
    pub pay_verifier: Option<Arc<dyn PayOrderVerifier>>,
    /// 内部接口密钥(`IM_INTERNAL_KEY`)。未配置/过短则内部接口全部 403。
    pub internal_key: Option<String>,
    pub metrics_token: Option<String>,
    pub clock: Arc<dyn Clock>,
}

impl AssemblyConfig {
    pub fn new(jwt: JwtVerifier, stores: Stores) -> Self {
        Self {
            gateway: GatewayConfig::default(),
            core: CoreConfig::default(),
            jwt,
            stores,
            pay_verifier: None,
            internal_key: None,
            metrics_token: None,
            clock: Arc::new(SystemClock),
        }
    }
}

pub struct Assembled {
    /// `/health`、`/ws`、`/metrics`、`/v1/*`、`/internal/v1/*`。
    pub router: Router,
    pub gateway: Arc<Gateway>,
    pub core: Arc<ImCore>,
}

/// 网关收到帧 -> `CoreDispatcher` -> `ImCore`(去重/seq/落库)-> 在线直推 / 离线留存 -> 回 Ack。
pub fn assemble(cfg: AssemblyConfig) -> Assembled {
    let api_state = ApiState::new(
        cfg.stores.messages.clone(),
        cfg.stores.social.clone(),
        cfg.jwt.clone(),
        cfg.clock.clone(),
    )
    .with_internal_key(cfg.internal_key);

    let gw = Gateway::new(cfg.gateway, cfg.jwt).with_metrics_token(cfg.metrics_token);
    // 先取出推送出口(注册表是 Arc,与稍后移动进路由的网关共享),再把 dispatcher 装回网关。
    let pusher = Arc::new(SinkPusher::new(gw.sink()));
    let mut core = ImCore::new(
        cfg.stores.messages.clone(),
        pusher,
        cfg.clock.clone(),
        cfg.core,
    );
    if let Some(v) = cfg.pay_verifier {
        core = core.with_pay_verifier(v);
    }
    let core = Arc::new(core);
    let gateway = Arc::new(gw.with_dispatcher(Arc::new(CoreDispatcher::new(core.clone()))));

    let router = crate::app()
        .merge(gateway.router())
        .merge(http_api::router(api_state));
    Assembled {
        router,
        gateway,
        core,
    }
}

/// 把存储错误转成适合启动失败时展示的文本。
pub fn describe(e: &CoreError) -> String {
    e.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_kind_parsing() {
        assert_eq!(StoreKind::parse(None, None, 5), Ok(StoreKind::Memory));
        assert_eq!(StoreKind::parse(Some(""), None, 5), Ok(StoreKind::Memory));
        assert_eq!(
            StoreKind::parse(Some("memory"), None, 5),
            Ok(StoreKind::Memory)
        );
        assert_eq!(
            StoreKind::parse(Some("postgres"), Some("postgres://x"), 7),
            Ok(StoreKind::Postgres {
                url: "postgres://x".into(),
                max_connections: 7
            })
        );
        assert!(StoreKind::parse(Some("postgres"), None, 5).is_err());
        assert!(StoreKind::parse(Some("postgres"), Some(""), 5).is_err());
        assert!(StoreKind::parse(Some("mysql"), None, 5).is_err());
    }
}
