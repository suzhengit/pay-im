-- 好友与群元数据(最小实现)。群成员仍在 im.group_member。
-- 好友关系双向存储:加好友时 (a,b) 与 (b,a) 两行同事务写入,查询只需按 uid 走主键前缀。
CREATE TABLE im.friend (
    uid           BIGINT NOT NULL,
    friend_uid    BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    PRIMARY KEY (uid, friend_uid),
    CONSTRAINT friend_not_self CHECK (uid <> friend_uid)
);

CREATE TABLE im.chat_group (
    group_id      BIGSERIAL PRIMARY KEY,
    name          TEXT    NOT NULL,
    owner_uid     BIGINT  NOT NULL,
    open_join     BOOLEAN NOT NULL DEFAULT FALSE,
    created_at_ms BIGINT  NOT NULL
);
