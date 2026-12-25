-- IM 层消息表。独立 schema `im`,与支付层 `pay` 隔离(见 architecture.md §8.2)。
-- 注意:首版未按月分区(分区主键需含分区键,会破坏 (conv_id, seq) 与 client_msg_id 唯一约束);
-- 数据量上来后迁移到分区表或 Scylla,存储接口 `MessageStore` 不变。
CREATE SCHEMA IF NOT EXISTS im;

-- 会话计数器。append 时对该行 SELECT ... FOR UPDATE 串行化同会话写入,
-- seq = max_seq + 1,事务回滚则 seq 一并回滚,因此无空洞。
CREATE TABLE im.conversation (
    conv_id          TEXT PRIMARY KEY,
    chat_type        SMALLINT NOT NULL,
    max_seq          BIGINT   NOT NULL DEFAULT 0,
    last_msg_time_ms BIGINT   NOT NULL DEFAULT 0
);

CREATE TABLE im.message (
    conv_id          TEXT     NOT NULL,
    seq              BIGINT   NOT NULL,
    msg_id           BIGINT   NOT NULL,
    client_msg_id    TEXT     NOT NULL,
    sender_uid       BIGINT   NOT NULL,  -- 系统消息为 0
    chat_type        SMALLINT NOT NULL,
    to_uid           BIGINT   NOT NULL DEFAULT 0,
    group_id         BIGINT   NOT NULL DEFAULT 0,
    msg_type         INTEGER  NOT NULL,
    content          BYTEA    NOT NULL,  -- prost 编码的 payim.v1.MsgContent
    server_time_ms   BIGINT   NOT NULL,
    recalled         BOOLEAN  NOT NULL DEFAULT FALSE,
    reply_to_msg_id  BIGINT   NOT NULL DEFAULT 0,
    PRIMARY KEY (conv_id, seq),
    CONSTRAINT message_msg_id_key UNIQUE (msg_id),
    -- 发送端幂等键:重发不产生重复消息。
    CONSTRAINT message_dedup_key UNIQUE (sender_uid, client_msg_id)
);

CREATE TABLE im.group_member (
    group_id     BIGINT NOT NULL,
    uid          BIGINT NOT NULL,
    joined_at_ms BIGINT NOT NULL,
    PRIMARY KEY (group_id, uid)
);

-- 用户-会话索引与已读游标。单聊在首条消息时建立,群聊在入群时建立。
CREATE TABLE im.user_conv (
    uid      BIGINT NOT NULL,
    conv_id  TEXT   NOT NULL,
    read_seq BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (uid, conv_id)
);

-- 设备级累计确认游标(PushAck),用于多端各自的推送确认进度。
CREATE TABLE im.device_ack (
    uid       BIGINT NOT NULL,
    device_id TEXT   NOT NULL,
    conv_id   TEXT   NOT NULL,
    ack_seq   BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (uid, device_id, conv_id)
);
