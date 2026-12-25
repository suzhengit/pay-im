-- 日终对账批次与差错表(任务 2.6)。可移植子集(PostgreSQL 14+ 与 H2 PostgreSQL 模式)。
-- 版本号 V20_x 为对账模块号段,避开 V1/V1_1 与其他模块(V10+)。语义见 docs/reconciliation.md。

CREATE TABLE recon_batch (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    biz_date     date        NOT NULL,
    recon_type   varchar(32) NOT NULL DEFAULT 'LEDGER_INTERNAL',
    status       varchar(16) NOT NULL DEFAULT 'RUNNING' CHECK (status IN ('RUNNING','CLEAN','HAS_DIFF')),
    diff_count   int         NOT NULL DEFAULT 0,
    trigger_type varchar(16) NOT NULL DEFAULT 'SCHEDULED' CHECK (trigger_type IN ('SCHEDULED','MANUAL')),
    started_at   timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    finished_at  timestamp with time zone,
    CONSTRAINT recon_batch_uk UNIQUE (biz_date, recon_type)
);

CREATE TABLE recon_diff (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    batch_id    bigint       NOT NULL REFERENCES recon_batch(id),
    diff_type   varchar(32)  NOT NULL,
    ref_type    varchar(32)  NOT NULL,   -- account / journal / journal_entry / journal_biz / transfer / red_packet / ledger
    ref_id      varchar(100) NOT NULL,
    expected    bigint,
    actual      bigint,
    diff_amount bigint,                  -- actual - expected,任一为空时为空
    detail      varchar(500),
    status      varchar(16)  NOT NULL DEFAULT 'OPEN' CHECK (status IN ('OPEN','INVESTIGATING','RESOLVED','WRITTEN_OFF')),
    handler     varchar(100),
    resolution  varchar(500),
    fix_journal bigint REFERENCES journal(id),
    created_at  timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    resolved_at timestamp with time zone,
    CONSTRAINT recon_diff_uk UNIQUE (batch_id, diff_type, ref_type, ref_id)
);
CREATE INDEX recon_diff_status_idx ON recon_diff (status);
