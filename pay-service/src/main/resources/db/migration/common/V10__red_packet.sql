-- 红包表(任务 3):与 docs/ledger-schema.sql §4 的 red_packet / red_packet_slot 对应的可移植子集
-- (PostgreSQL 14+ 与 H2 PostgreSQL 模式均可执行)。语义见 docs/redpacket-design.md。
--
-- 与 ledger-schema.sql 的差异(均为可移植性/应用层编排所需):
--   * id 来自序列 red_packet_id_seq(应用先取号再插入,而不是 GENERATED ALWAYS AS IDENTITY);
--   * 类型用 varchar / timestamp with time zone,与 V1 保持一致;
--   * 部分唯一索引 rp_slot_claimer_uk(WHERE claimer_id IS NOT NULL)改为普通 UNIQUE:
--     PostgreSQL 与 H2 都把 NULL 视为互不相等,未领取的槽位(claimer_id 为空)不冲突,效果相同;
--   * 状态迁移触发器只在 PostgreSQL 迁移(postgresql/V10_1)里建,H2 由应用层状态机保证。

CREATE SEQUENCE red_packet_id_seq START WITH 1 INCREMENT BY 1;

CREATE TABLE red_packet (
    id               bigint PRIMARY KEY,
    idem_key         varchar(200) NOT NULL,          -- "u{senderId}:{客户端幂等键}"
    sender_id        bigint NOT NULL,
    conversation_id  varchar(64),
    kind             varchar(16) NOT NULL DEFAULT 'RANDOM' CHECK (kind IN ('RANDOM','FIXED')),
    total_amount     bigint NOT NULL CHECK (total_amount > 0),
    total_count      int    NOT NULL CHECK (total_count > 0 AND total_count <= 200),
    remaining_amount bigint NOT NULL,
    remaining_count  int    NOT NULL,
    status           varchar(24) NOT NULL DEFAULT 'CREATED'
                     CHECK (status IN ('CREATED','OPEN','FINISHED','EXPIRED','REFUNDED_FAILED')),
    escrow_account   bigint REFERENCES account(id),
    expire_at        timestamp with time zone NOT NULL,
    created_at       timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at       timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT red_packet_idem_uk UNIQUE (idem_key),
    -- 防超发:剩余不得为负;每个红包每份至少 1 分
    CONSTRAINT rp_remaining_ok CHECK (remaining_amount >= 0 AND remaining_count >= 0
        AND remaining_amount <= total_amount AND remaining_count <= total_count
        AND remaining_amount >= remaining_count
        AND (remaining_count > 0 OR remaining_amount = 0))
);
CREATE INDEX rp_expire_idx ON red_packet (status, expire_at);

-- 预分配份额:创建时一次算好每份金额,领取只是"认领一个槽位"。同时就是领取记录表。
CREATE TABLE red_packet_slot (
    red_packet_id bigint NOT NULL REFERENCES red_packet(id),
    seq           int    NOT NULL,
    amount        bigint NOT NULL CHECK (amount > 0),
    claimer_id    bigint,
    claimed_at    timestamp with time zone,
    claim_journal bigint REFERENCES journal(id),
    PRIMARY KEY (red_packet_id, seq),
    CHECK ((claimer_id IS NULL) = (claimed_at IS NULL)),
    -- 同一用户对同一红包只能领一次(数据库兜底)
    CONSTRAINT rp_slot_claimer_uk UNIQUE (red_packet_id, claimer_id)
);
