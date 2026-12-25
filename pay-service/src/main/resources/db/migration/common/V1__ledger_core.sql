-- 账本核心表。可移植子集(PostgreSQL 14+ 与 H2 PostgreSQL 模式均可执行),语义见 docs/ledger-schema.sql。
-- 金额一律为最小货币单位的 bigint。PG 专有的触发器见 db/migration/postgresql/V1_1__ledger_triggers.sql。
-- 约定: 红包等其他模块的迁移请使用 V10 及以上版本号。

CREATE TABLE account (
    id             bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    owner_type     varchar(32) NOT NULL CHECK (owner_type IN
                     ('USER','RP_ESCROW','TRF_ESCROW','FEE','EXTERNAL_CLEARING')),
    owner_id       bigint  NOT NULL,
    currency       char(3) NOT NULL DEFAULT 'CNY',
    normal_side    char(1) NOT NULL CHECK (normal_side IN ('D','C')),
    balance        bigint  NOT NULL DEFAULT 0,
    allow_negative boolean NOT NULL DEFAULT false,
    status         varchar(16) NOT NULL DEFAULT 'ACTIVE' CHECK (status IN ('ACTIVE','FROZEN','CLOSED')),
    version        bigint  NOT NULL DEFAULT 0,
    created_at     timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at     timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT account_owner_uk UNIQUE (owner_type, owner_id, currency),
    CONSTRAINT account_balance_nonneg CHECK (allow_negative OR balance >= 0)
);

-- 系统账户(固定ID)
INSERT INTO account (owner_type, owner_id, normal_side, allow_negative) VALUES
    ('EXTERNAL_CLEARING', 0, 'D', true),   -- id=1
    ('FEE',               0, 'C', false);  -- id=2

CREATE TABLE journal (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    idem_key     varchar(200) NOT NULL,
    payload_hash varchar(64)  NOT NULL,
    biz_type     varchar(32)  NOT NULL,
    biz_id       bigint NOT NULL,
    memo         varchar(500),
    reverses_id  bigint REFERENCES journal(id),
    biz_date     date   NOT NULL DEFAULT CURRENT_DATE,
    created_at   timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT journal_idem_uk UNIQUE (idem_key),
    CONSTRAINT journal_reverses_uk UNIQUE (reverses_id)   -- 一笔凭证只能冲正一次(NULL 不冲突)
);
CREATE INDEX journal_biz_idx ON journal (biz_type, biz_id);
CREATE INDEX journal_date_idx ON journal (biz_date);

CREATE TABLE journal_entry (
    id            bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    journal_id    bigint  NOT NULL REFERENCES journal(id),
    account_id    bigint  NOT NULL REFERENCES account(id),
    direction     char(1) NOT NULL CHECK (direction IN ('D','C')),
    amount        bigint  NOT NULL CHECK (amount > 0),
    balance_after bigint  NOT NULL,
    created_at    timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX entry_journal_idx ON journal_entry (journal_id);
CREATE INDEX entry_account_idx ON journal_entry (account_id, id);

CREATE TABLE transfer (
    id             bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    idem_key       varchar(200) NOT NULL,
    from_user      bigint NOT NULL,
    to_user        bigint NOT NULL,
    amount         bigint NOT NULL CHECK (amount > 0),
    fee            bigint NOT NULL DEFAULT 0 CHECK (fee >= 0),
    status         varchar(24) NOT NULL DEFAULT 'INIT'
                   CHECK (status IN ('INIT','PENDING_CONFIRM','COMPLETED','REFUNDED')),
    refund_reason  varchar(16) CHECK (refund_reason IN ('REJECTED','EXPIRED','CANCELLED')),
    escrow_account bigint REFERENCES account(id),
    expire_at      timestamp with time zone NOT NULL,
    created_at     timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at     timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT transfer_idem_uk UNIQUE (idem_key),
    CONSTRAINT transfer_not_self CHECK (to_user <> from_user)
);
CREATE INDEX trf_expire_idx ON transfer (status, expire_at);

CREATE TABLE channel_order (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    idem_key    varchar(200) NOT NULL,
    channel     varchar(32)  NOT NULL,
    channel_txn varchar(100),
    kind        varchar(16)  NOT NULL CHECK (kind IN ('RECHARGE','WITHDRAW')),
    user_id     bigint NOT NULL,
    amount      bigint NOT NULL CHECK (amount > 0),
    status      varchar(16) NOT NULL DEFAULT 'PENDING' CHECK (status IN ('PENDING','SUCCESS','FAILED')),
    journal_id  bigint REFERENCES journal(id),
    created_at  timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at  timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT channel_order_idem_uk UNIQUE (idem_key),
    CONSTRAINT channel_txn_uk UNIQUE (channel, channel_txn)  -- 通道回调去重(NULL 不冲突)
);
