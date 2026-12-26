//! 集成测试公共工具:真实 Postgres 开关。
//!
//! 设置环境变量 `IM_TEST_PG_URL`(例如 `postgres://pay:pay@localhost:15432/payim`)后,
//! 用到 [`pg_store`] 的测试会在该服务器上为每个测试新建一个独立数据库(`imt_*`)、
//! 跑完 `migrations/` 再使用;未设置则返回 `None`,调用方回退到内存实现,默认 `cargo test` 不受影响。

#![allow(dead_code)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use im_server::core::PgStore;
use sqlx::{Connection, PgConnection};

static SEQ: AtomicU32 = AtomicU32::new(0);

pub fn pg_url() -> Option<String> {
    std::env::var("IM_TEST_PG_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

/// 把连接串里的库名换成 `db`(保留 `?query`)。
pub fn with_database(url: &str, db: &str) -> String {
    let (base, query) = match url.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (url, None),
    };
    let cut = base.rfind('/').expect("url has a database path");
    let mut out = format!("{}/{db}", &base[..cut]);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    out
}

/// 新建独立数据库并迁移,返回 (store, 该库的连接串)。未配置 `IM_TEST_PG_URL` 返回 `None`。
pub async fn pg_store() -> Option<(Arc<PgStore>, String)> {
    let admin_url = pg_url()?;
    let name = format!(
        "imt_{}_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    );
    let mut admin = PgConnection::connect(&admin_url)
        .await
        .expect("connect IM_TEST_PG_URL");
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut admin)
        .await
        .expect("create test database");
    let url = with_database(&admin_url, &name);
    let store = PgStore::connect(&url, 32).await.expect("connect test db");
    store.migrate().await.expect("migrate");
    Some((Arc::new(store), url))
}
