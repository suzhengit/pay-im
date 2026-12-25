-- 本地事务表(transactional outbox):与资金变更同一事务写入,由中继器异步投递到消息队列。
-- 设计见 docs/consistency.md。
CREATE TABLE outbox (
    id                bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    event_id          varchar(64)  NOT NULL,
    aggregate_type    varchar(32)  NOT NULL,
    aggregate_id      varchar(64)  NOT NULL,
    aggregate_version bigint       NOT NULL,
    event_type        varchar(64)  NOT NULL,
    payload           text         NOT NULL,
    status            varchar(16)  NOT NULL DEFAULT 'PENDING'
                      CHECK (status IN ('PENDING','PUBLISHED','DEAD')),
    attempts          int          NOT NULL DEFAULT 0,
    next_attempt_at   timestamp with time zone NOT NULL,
    locked_until      timestamp with time zone,
    last_error        varchar(500),
    created_at        timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    published_at      timestamp with time zone,
    CONSTRAINT outbox_event_uk UNIQUE (event_id)
);
CREATE INDEX outbox_due_idx ON outbox (status, next_attempt_at);
