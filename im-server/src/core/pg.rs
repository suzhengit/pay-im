//! Postgres 存储实现(sqlx,运行时查询,不需要编译期连库)。
//!
//! 表结构见 `migrations/0001_init.sql`。seq 分配靠 `im.conversation` 行锁:
//! 同一会话的 append 在 `SELECT ... FOR UPDATE` 处串行,事务回滚则 seq 一并回滚,保证连续。

use async_trait::async_trait;
use prost::Message as _;
use sqlx::postgres::{PgPool, PgPoolOptions, PgRow};
use sqlx::{PgConnection, Row};

use super::error::{CoreError, CoreResult};
use super::social::{GroupInfo, SocialStore};
use super::store::MessageStore;
use super::types::{parse_conv_id, AppendOutcome, ConvKind, ReadAdvance, Uid, UserConv};
use crate::proto::{Message, MsgContent};

const MSG_COLS: &str = "conv_id, seq, msg_id, client_msg_id, sender_uid, chat_type, to_uid, \
                        group_id, msg_type, content, server_time_ms, recalled, reply_to_msg_id";

pub struct PgStore {
    pool: PgPool,
}

impl PgStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn connect(url: &str, max_connections: u32) -> CoreResult<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .connect(url)
            .await?;
        Ok(Self { pool })
    }

    /// 执行 `migrations/` 下的迁移。
    pub async fn migrate(&self) -> CoreResult<()> {
        sqlx::migrate!("./migrations")
            .run(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(e.to_string()))
    }
}

fn row_to_message(row: &PgRow) -> CoreResult<Message> {
    let content: Vec<u8> = row.try_get("content")?;
    let content = MsgContent::decode(content.as_slice())
        .map_err(|e| CoreError::Storage(format!("decode content: {e}")))?;
    Ok(Message {
        msg_id: row.try_get::<i64, _>("msg_id")? as u64,
        client_msg_id: row.try_get("client_msg_id")?,
        conv_id: row.try_get("conv_id")?,
        chat_type: i32::from(row.try_get::<i16, _>("chat_type")?),
        seq: row.try_get::<i64, _>("seq")? as u64,
        sender_uid: row.try_get::<i64, _>("sender_uid")? as u64,
        to_uid: row.try_get::<i64, _>("to_uid")? as u64,
        group_id: row.try_get::<i64, _>("group_id")? as u64,
        msg_type: row.try_get("msg_type")?,
        content: Some(content),
        server_time_ms: row.try_get("server_time_ms")?,
        recalled: row.try_get("recalled")?,
        reply_to_msg_id: row.try_get::<i64, _>("reply_to_msg_id")? as u64,
    })
}

async fn find_dup(
    conn: &mut PgConnection,
    sender: Uid,
    client_msg_id: &str,
) -> CoreResult<Option<Message>> {
    let sql =
        format!("SELECT {MSG_COLS} FROM im.message WHERE sender_uid = $1 AND client_msg_id = $2");
    let row = sqlx::query(&sql)
        .bind(sender as i64)
        .bind(client_msg_id)
        .fetch_optional(conn)
        .await?;
    row.as_ref().map(row_to_message).transpose()
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23505"))
}

impl PgStore {
    async fn try_append(&self, msg: &Message) -> Result<AppendOutcome, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO im.conversation (conv_id, chat_type) VALUES ($1, $2) \
             ON CONFLICT (conv_id) DO NOTHING",
        )
        .bind(&msg.conv_id)
        .bind(msg.chat_type as i16)
        .execute(&mut *tx)
        .await?;
        // 行锁:同会话 append 串行。
        let max_seq: i64 =
            sqlx::query_scalar("SELECT max_seq FROM im.conversation WHERE conv_id = $1 FOR UPDATE")
                .bind(&msg.conv_id)
                .fetch_one(&mut *tx)
                .await?;

        if let Some(first) = find_dup_raw(&mut tx, msg.sender_uid, &msg.client_msg_id).await? {
            return Ok(AppendOutcome::Duplicate(first));
        }

        let seq = max_seq + 1;
        let content = msg.content.clone().unwrap_or_default().encode_to_vec();
        sqlx::query(
            "INSERT INTO im.message (conv_id, seq, msg_id, client_msg_id, sender_uid, chat_type, \
             to_uid, group_id, msg_type, content, server_time_ms, recalled, reply_to_msg_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
        )
        .bind(&msg.conv_id)
        .bind(seq)
        .bind(msg.msg_id as i64)
        .bind(&msg.client_msg_id)
        .bind(msg.sender_uid as i64)
        .bind(msg.chat_type as i16)
        .bind(msg.to_uid as i64)
        .bind(msg.group_id as i64)
        .bind(msg.msg_type)
        .bind(content)
        .bind(msg.server_time_ms)
        .bind(msg.recalled)
        .bind(msg.reply_to_msg_id as i64)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE im.conversation SET max_seq = $2, last_msg_time_ms = $3 WHERE conv_id = $1",
        )
        .bind(&msg.conv_id)
        .bind(seq)
        .bind(msg.server_time_ms)
        .execute(&mut *tx)
        .await?;

        if let Some(ConvKind::Single(a, b)) = parse_conv_id(&msg.conv_id) {
            for uid in [a, b] {
                sqlx::query(
                    "INSERT INTO im.user_conv (uid, conv_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
                )
                .bind(uid as i64)
                .bind(&msg.conv_id)
                .execute(&mut *tx)
                .await?;
            }
        }
        if msg.sender_uid != 0 {
            sqlx::query(
                "INSERT INTO im.user_conv (uid, conv_id, read_seq) VALUES ($1, $2, $3) \
                 ON CONFLICT (uid, conv_id) DO UPDATE \
                 SET read_seq = GREATEST(im.user_conv.read_seq, EXCLUDED.read_seq)",
            )
            .bind(msg.sender_uid as i64)
            .bind(&msg.conv_id)
            .bind(seq)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        let mut stored = msg.clone();
        stored.seq = seq as u64;
        Ok(AppendOutcome::Inserted(stored))
    }
}

async fn find_dup_raw(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    sender: Uid,
    client_msg_id: &str,
) -> Result<Option<Message>, sqlx::Error> {
    let sql =
        format!("SELECT {MSG_COLS} FROM im.message WHERE sender_uid = $1 AND client_msg_id = $2");
    let row = sqlx::query(&sql)
        .bind(sender as i64)
        .bind(client_msg_id)
        .fetch_optional(&mut **tx)
        .await?;
    row.as_ref()
        .map(|r| row_to_message(r).map_err(|e| sqlx::Error::Decode(Box::new(e))))
        .transpose()
}

#[async_trait]
impl MessageStore for PgStore {
    async fn append(&self, msg: Message) -> CoreResult<AppendOutcome> {
        match self.try_append(&msg).await {
            Ok(o) => Ok(o),
            // 不同会话并发使用同一 client_msg_id:唯一约束兜底,回查首次结果。
            Err(e) if is_unique_violation(&e) => {
                let mut conn = self.pool.acquire().await?;
                match find_dup(&mut conn, msg.sender_uid, &msg.client_msg_id).await? {
                    Some(first) => Ok(AppendOutcome::Duplicate(first)),
                    None => Err(e.into()),
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    async fn find_by_client_msg_id(
        &self,
        sender_uid: Uid,
        client_msg_id: &str,
    ) -> CoreResult<Option<Message>> {
        let mut conn = self.pool.acquire().await?;
        find_dup(&mut conn, sender_uid, client_msg_id).await
    }

    async fn get_message(&self, conv_id: &str, msg_id: u64) -> CoreResult<Option<Message>> {
        let sql = format!("SELECT {MSG_COLS} FROM im.message WHERE conv_id = $1 AND msg_id = $2");
        let row = sqlx::query(&sql)
            .bind(conv_id)
            .bind(msg_id as i64)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_message).transpose()
    }

    async fn mark_recalled(&self, conv_id: &str, msg_id: u64) -> CoreResult<bool> {
        let empty = MsgContent::default().encode_to_vec();
        let n = sqlx::query(
            "UPDATE im.message SET recalled = TRUE, content = $3 WHERE conv_id = $1 AND msg_id = $2",
        )
        .bind(conv_id)
        .bind(msg_id as i64)
        .bind(empty)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n > 0)
    }

    async fn range_after(
        &self,
        conv_id: &str,
        after_seq: u64,
        limit: u32,
    ) -> CoreResult<Vec<Message>> {
        let sql = format!(
            "SELECT {MSG_COLS} FROM im.message WHERE conv_id = $1 AND seq > $2 ORDER BY seq LIMIT $3"
        );
        let rows = sqlx::query(&sql)
            .bind(conv_id)
            .bind(after_seq as i64)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(row_to_message).collect()
    }

    async fn latest(&self, conv_id: &str, limit: u32) -> CoreResult<Vec<Message>> {
        let sql = format!(
            "SELECT * FROM (SELECT {MSG_COLS} FROM im.message WHERE conv_id = $1 \
             ORDER BY seq DESC LIMIT $2) t ORDER BY seq"
        );
        let rows = sqlx::query(&sql)
            .bind(conv_id)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(row_to_message).collect()
    }

    async fn max_seq(&self, conv_id: &str) -> CoreResult<u64> {
        let v: Option<i64> =
            sqlx::query_scalar("SELECT max_seq FROM im.conversation WHERE conv_id = $1")
                .bind(conv_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(v.unwrap_or(0) as u64)
    }

    async fn advance_read(
        &self,
        uid: Uid,
        conv_id: &str,
        read_seq: u64,
    ) -> CoreResult<ReadAdvance> {
        // 先 upsert 保证行存在,再用条件 UPDATE 判断是否推进,单语句原子。
        sqlx::query(
            "INSERT INTO im.user_conv (uid, conv_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(uid as i64)
        .bind(conv_id)
        .execute(&self.pool)
        .await?;
        let updated: Option<i64> = sqlx::query_scalar(
            "UPDATE im.user_conv SET read_seq = $3 WHERE uid = $1 AND conv_id = $2 AND read_seq < $3 \
             RETURNING read_seq",
        )
        .bind(uid as i64)
        .bind(conv_id)
        .bind(read_seq as i64)
        .fetch_optional(&self.pool)
        .await?;
        match updated {
            Some(v) => Ok(ReadAdvance {
                current: v as u64,
                advanced: true,
            }),
            None => Ok(ReadAdvance {
                current: self.get_read(uid, conv_id).await?,
                advanced: false,
            }),
        }
    }

    async fn get_read(&self, uid: Uid, conv_id: &str) -> CoreResult<u64> {
        let v: Option<i64> =
            sqlx::query_scalar("SELECT read_seq FROM im.user_conv WHERE uid = $1 AND conv_id = $2")
                .bind(uid as i64)
                .bind(conv_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(v.unwrap_or(0) as u64)
    }

    async fn advance_device_ack(
        &self,
        uid: Uid,
        device_id: &str,
        conv_id: &str,
        seq: u64,
    ) -> CoreResult<u64> {
        let v: i64 = sqlx::query_scalar(
            "INSERT INTO im.device_ack (uid, device_id, conv_id, ack_seq) VALUES ($1,$2,$3,$4) \
             ON CONFLICT (uid, device_id, conv_id) DO UPDATE \
             SET ack_seq = GREATEST(im.device_ack.ack_seq, EXCLUDED.ack_seq) RETURNING ack_seq",
        )
        .bind(uid as i64)
        .bind(device_id)
        .bind(conv_id)
        .bind(seq as i64)
        .fetch_one(&self.pool)
        .await?;
        Ok(v as u64)
    }

    async fn get_device_ack(&self, uid: Uid, device_id: &str, conv_id: &str) -> CoreResult<u64> {
        let v: Option<i64> = sqlx::query_scalar(
            "SELECT ack_seq FROM im.device_ack WHERE uid = $1 AND device_id = $2 AND conv_id = $3",
        )
        .bind(uid as i64)
        .bind(device_id)
        .bind(conv_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(v.unwrap_or(0) as u64)
    }

    async fn add_group_member(&self, group_id: u64, uid: Uid) -> CoreResult<()> {
        let conv_id = super::types::group_conv_id(group_id);
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO im.group_member (group_id, uid, joined_at_ms) \
             VALUES ($1, $2, (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT) \
             ON CONFLICT DO NOTHING",
        )
        .bind(group_id as i64)
        .bind(uid as i64)
        .execute(&mut *tx)
        .await?;
        // 入群前的历史视为已读。
        sqlx::query(
            "INSERT INTO im.user_conv (uid, conv_id, read_seq) \
             SELECT $1, $2, COALESCE((SELECT max_seq FROM im.conversation WHERE conv_id = $2), 0) \
             ON CONFLICT DO NOTHING",
        )
        .bind(uid as i64)
        .bind(&conv_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn remove_group_member(&self, group_id: u64, uid: Uid) -> CoreResult<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM im.group_member WHERE group_id = $1 AND uid = $2")
            .bind(group_id as i64)
            .bind(uid as i64)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM im.user_conv WHERE uid = $1 AND conv_id = $2")
            .bind(uid as i64)
            .bind(super::types::group_conv_id(group_id))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn group_members(&self, group_id: u64) -> CoreResult<Vec<Uid>> {
        let rows: Vec<i64> =
            sqlx::query_scalar("SELECT uid FROM im.group_member WHERE group_id = $1 ORDER BY uid")
                .bind(group_id as i64)
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().map(|u| u as u64).collect())
    }

    async fn is_group_member(&self, group_id: u64, uid: Uid) -> CoreResult<bool> {
        let v: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM im.group_member WHERE group_id = $1 AND uid = $2")
                .bind(group_id as i64)
                .bind(uid as i64)
                .fetch_optional(&self.pool)
                .await?;
        Ok(v.is_some())
    }

    async fn user_convs(&self, uid: Uid) -> CoreResult<Vec<UserConv>> {
        let rows = sqlx::query(
            "SELECT uc.conv_id, uc.read_seq, COALESCE(c.max_seq, 0) AS max_seq, \
             COALESCE(c.last_msg_time_ms, 0) AS last_msg_time_ms \
             FROM im.user_conv uc LEFT JOIN im.conversation c ON c.conv_id = uc.conv_id \
             WHERE uc.uid = $1",
        )
        .bind(uid as i64)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(UserConv {
                    conv_id: r.try_get("conv_id")?,
                    max_seq: r.try_get::<i64, _>("max_seq")? as u64,
                    read_seq: r.try_get::<i64, _>("read_seq")? as u64,
                    last_msg_time_ms: r.try_get("last_msg_time_ms")?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(Into::into)
    }
}

fn row_to_group(r: &PgRow) -> Result<GroupInfo, sqlx::Error> {
    Ok(GroupInfo {
        group_id: r.try_get::<i64, _>("group_id")? as u64,
        name: r.try_get("name")?,
        owner_uid: r.try_get::<i64, _>("owner_uid")? as u64,
        open_join: r.try_get("open_join")?,
        created_at_ms: r.try_get("created_at_ms")?,
    })
}

#[async_trait]
impl SocialStore for PgStore {
    async fn add_friend(&self, a: Uid, b: Uid, now_ms: i64) -> CoreResult<bool> {
        let mut tx = self.pool.begin().await?;
        let mut new = false;
        // 两行必须按固定顺序(小 uid 在前)写入:A 加 B 与 B 加 A 同时发生时,若各自先写自己方向的行,
        // 会互相等对方持有的行锁而死锁(PostgreSQL 报 deadlock detected)。固定顺序下后到者只会排队。
        let (lo, hi) = (a.min(b), a.max(b));
        for (x, y) in [(lo, hi), (hi, lo)] {
            let r = sqlx::query(
                "INSERT INTO im.friend (uid, friend_uid, created_at_ms) VALUES ($1, $2, $3) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(x as i64)
            .bind(y as i64)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            new |= r.rows_affected() > 0;
        }
        tx.commit().await?;
        Ok(new)
    }

    async fn friends(&self, uid: Uid) -> CoreResult<Vec<Uid>> {
        let rows: Vec<i64> = sqlx::query_scalar(
            "SELECT friend_uid FROM im.friend WHERE uid = $1 ORDER BY friend_uid",
        )
        .bind(uid as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|u| u as u64).collect())
    }

    async fn create_group(
        &self,
        owner: Uid,
        name: &str,
        open_join: bool,
        now_ms: i64,
    ) -> CoreResult<GroupInfo> {
        let row = sqlx::query(
            "INSERT INTO im.chat_group (name, owner_uid, open_join, created_at_ms) \
             VALUES ($1, $2, $3, $4) \
             RETURNING group_id, name, owner_uid, open_join, created_at_ms",
        )
        .bind(name)
        .bind(owner as i64)
        .bind(open_join)
        .bind(now_ms)
        .fetch_one(&self.pool)
        .await?;
        Ok(row_to_group(&row)?)
    }

    async fn group_info(&self, group_id: u64) -> CoreResult<Option<GroupInfo>> {
        let row = sqlx::query(
            "SELECT group_id, name, owner_uid, open_join, created_at_ms \
             FROM im.chat_group WHERE group_id = $1",
        )
        .bind(group_id as i64)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(row_to_group).transpose()?)
    }

    async fn group_infos(&self, group_ids: &[u64]) -> CoreResult<Vec<GroupInfo>> {
        let ids: Vec<i64> = group_ids.iter().map(|g| *g as i64).collect();
        let rows = sqlx::query(
            "SELECT group_id, name, owner_uid, open_join, created_at_ms \
             FROM im.chat_group WHERE group_id = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(row_to_group).collect::<Result<_, _>>()?)
    }
}
