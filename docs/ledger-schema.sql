-- PayIM 支付层复式账本 DDL (PostgreSQL 14+)
-- 本文件是设计参考,已在 PostgreSQL 16 上整体执行通过。实际建库以 pay-service 的 Flyway 迁移为准(db/migration),
-- 迁移另含 outbox、pay_order_binding 两张表;本文件另含 channel_statement、对账视图和存储过程示例,迁移未采用。
-- 金额一律为最小货币单位的 bigint(分),禁止浮点/numeric。
-- 约定: 余额按账户 normal_side 计算: 与 normal_side 同向的分录增加余额,反向减少。
--   用户/红包中间户/转账中间户/手续费户 normal_side = 'C' (负债/收入类)
--   外部清算户 (银行/第三方通道) normal_side = 'D' (资产类), 允许为负

BEGIN;

-- =====================================================================
-- 1. 账户
-- =====================================================================
CREATE TABLE account (
    id             bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    owner_type     text    NOT NULL CHECK (owner_type IN
                     ('USER','RP_ESCROW','TRF_ESCROW','FEE','EXTERNAL_CLEARING')),
    owner_id       bigint  NOT NULL,              -- 用户ID / 红包ID / 转账ID / 0(系统户)
    currency       char(3) NOT NULL DEFAULT 'CNY',
    normal_side    char(1) NOT NULL CHECK (normal_side IN ('D','C')),
    balance        bigint  NOT NULL DEFAULT 0,
    allow_negative boolean NOT NULL DEFAULT false,
    status         text    NOT NULL DEFAULT 'ACTIVE' CHECK (status IN ('ACTIVE','FROZEN','CLOSED')),
    version        bigint  NOT NULL DEFAULT 0,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    UNIQUE (owner_type, owner_id, currency),
    -- 防透支: 最后一道防线, 余额不得为负(清算户除外)
    CONSTRAINT account_balance_nonneg CHECK (allow_negative OR balance >= 0)
);

-- 系统账户(固定ID,便于代码引用)
INSERT INTO account (owner_type, owner_id, normal_side, allow_negative) VALUES
    ('EXTERNAL_CLEARING', 0, 'D', true),   -- id=1
    ('FEE',               0, 'C', false);  -- id=2

-- =====================================================================
-- 2. 凭证(journal)与分录(entry), 只增不改
-- =====================================================================
CREATE TABLE journal (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    idem_key     text   NOT NULL,                 -- 幂等键, 全局唯一
    payload_hash text   NOT NULL,                 -- 分录内容摘要, 同键异内容时报错
    biz_type     text   NOT NULL,                 -- RP_CREATE/RP_CLAIM/RP_REFUND/TRF_CREATE/TRF_CONFIRM/TRF_REFUND/RECHARGE/WITHDRAW/ADJUST
    biz_id       bigint NOT NULL,
    memo         text,
    reverses_id  bigint REFERENCES journal(id),   -- 冲正凭证指向原凭证
    biz_date     date   NOT NULL DEFAULT current_date,
    created_at   timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT journal_idem_uk UNIQUE (idem_key)
);
CREATE INDEX journal_biz_idx ON journal (biz_type, biz_id);
CREATE INDEX journal_date_idx ON journal (biz_date);
CREATE UNIQUE INDEX journal_reverses_uk ON journal (reverses_id) WHERE reverses_id IS NOT NULL; -- 一笔只能冲正一次

CREATE TABLE journal_entry (
    id            bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    journal_id    bigint  NOT NULL REFERENCES journal(id),
    account_id    bigint  NOT NULL REFERENCES account(id),
    direction     char(1) NOT NULL CHECK (direction IN ('D','C')),
    amount        bigint  NOT NULL CHECK (amount > 0),
    balance_after bigint  NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX entry_journal_idx ON journal_entry (journal_id);
CREATE INDEX entry_account_idx ON journal_entry (account_id, id);

-- 分录/凭证不可修改、不可删除(更正只能走冲正)
CREATE FUNCTION trg_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '% is append-only; use a reversal journal', TG_TABLE_NAME;
END $$;
CREATE TRIGGER journal_immutable BEFORE UPDATE OR DELETE ON journal
    FOR EACH ROW EXECUTE FUNCTION trg_immutable();
CREATE TRIGGER entry_immutable BEFORE UPDATE OR DELETE ON journal_entry
    FOR EACH ROW EXECUTE FUNCTION trg_immutable();

-- 事务提交时校验每张凭证借贷平衡且至少两条分录(防御性, 与 ledger_post 双保险)
CREATE FUNCTION trg_check_balanced() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE d bigint; c bigint; n int;
BEGIN
    SELECT COALESCE(sum(amount) FILTER (WHERE direction='D'),0),
           COALESCE(sum(amount) FILTER (WHERE direction='C'),0), count(*)
      INTO d, c, n FROM journal_entry WHERE journal_id = NEW.journal_id;
    IF d <> c OR n < 2 THEN
        RAISE EXCEPTION 'journal % unbalanced: D=% C=% n=%', NEW.journal_id, d, c, n;
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER entry_balanced AFTER INSERT ON journal_entry
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION trg_check_balanced();

-- =====================================================================
-- 3. 核心记账函数: 幂等 + 按ID顺序加锁 + 借贷平衡 + 更新余额
--    p_entries: [{"account_id":10,"direction":"D","amount":100}, ...]
--    返回 journal.id; 同幂等键重复调用返回首次的 id, 不重复记账
-- =====================================================================
CREATE FUNCTION ledger_post(p_idem_key text, p_biz_type text, p_biz_id bigint,
                            p_entries jsonb, p_memo text DEFAULT NULL,
                            p_reverses bigint DEFAULT NULL)
RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    v_hash text; v_jid bigint; v_old_hash text; v_d bigint; v_c bigint;
    v_cnt int; v_found int; v_bal bigint; e record;
BEGIN
    v_hash := md5((SELECT jsonb_agg(x ORDER BY x->>'account_id', x->>'direction', x->>'amount')
                     FROM jsonb_array_elements(p_entries) x)::text);

    -- 幂等: 先插入占位, 冲突则读取旧结果
    INSERT INTO journal (idem_key, payload_hash, biz_type, biz_id, memo, reverses_id)
    VALUES (p_idem_key, v_hash, p_biz_type, p_biz_id, p_memo, p_reverses)
    ON CONFLICT (idem_key) DO NOTHING
    RETURNING id INTO v_jid;

    IF v_jid IS NULL THEN
        SELECT id, payload_hash INTO v_jid, v_old_hash FROM journal WHERE idem_key = p_idem_key;
        IF v_old_hash <> v_hash THEN
            RAISE EXCEPTION 'idempotency key % reused with different payload', p_idem_key
                USING ERRCODE = '22023';
        END IF;
        RETURN v_jid;               -- 重放: 直接返回, 不再动账
    END IF;

    -- 借贷平衡
    SELECT COALESCE(sum((x->>'amount')::bigint) FILTER (WHERE x->>'direction'='D'),0),
           COALESCE(sum((x->>'amount')::bigint) FILTER (WHERE x->>'direction'='C'),0),
           count(*)
      INTO v_d, v_c, v_cnt FROM jsonb_array_elements(p_entries) x;
    IF v_cnt < 2 OR v_d <> v_c OR v_d <= 0 THEN
        RAISE EXCEPTION 'unbalanced entries: D=% C=% n=%', v_d, v_c, v_cnt;
    END IF;

    -- 按 account_id 升序加行锁, 避免死锁
    SELECT count(*) INTO v_found FROM (
        SELECT a.id FROM account a
         WHERE a.id IN (SELECT DISTINCT (x->>'account_id')::bigint FROM jsonb_array_elements(p_entries) x)
         ORDER BY a.id FOR UPDATE) s;
    IF v_found <> (SELECT count(DISTINCT x->>'account_id') FROM jsonb_array_elements(p_entries) x) THEN
        RAISE EXCEPTION 'unknown account in entries';
    END IF;

    FOR e IN
        SELECT (x->>'account_id')::bigint AS aid, (x->>'direction')::char(1) AS dir,
               (x->>'amount')::bigint AS amt
          FROM jsonb_array_elements(p_entries) x ORDER BY 1, 2
    LOOP
        -- 余额 CHECK 约束在此处拦截透支
        UPDATE account
           SET balance    = balance + CASE WHEN normal_side = e.dir THEN e.amt ELSE -e.amt END,
               version    = version + 1,
               updated_at = now()
         WHERE id = e.aid AND status = 'ACTIVE'
        RETURNING balance INTO v_bal;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'account % not active', e.aid;
        END IF;
        INSERT INTO journal_entry (journal_id, account_id, direction, amount, balance_after)
        VALUES (v_jid, e.aid, e.dir, e.amt, v_bal);
    END LOOP;
    RETURN v_jid;
END $$;

-- 取/建用户账户
CREATE FUNCTION ensure_user_account(p_user bigint) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE v bigint;
BEGIN
    INSERT INTO account (owner_type, owner_id, normal_side) VALUES ('USER', p_user, 'C')
    ON CONFLICT (owner_type, owner_id, currency) DO NOTHING;
    SELECT id INTO v FROM account WHERE owner_type='USER' AND owner_id=p_user AND currency='CNY';
    RETURN v;
END $$;

-- =====================================================================
-- 4. 红包
-- =====================================================================
CREATE TABLE red_packet (
    id               bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    idem_key         text   NOT NULL UNIQUE,         -- 发红包请求幂等键(客户端生成)
    sender_id        bigint NOT NULL,
    conversation_id  text,            -- 会话键,如 "g:1" / "u:1:2"(与迁移 V10 一致)
    kind             text   NOT NULL DEFAULT 'RANDOM' CHECK (kind IN ('RANDOM','FIXED')),
    total_amount     bigint NOT NULL CHECK (total_amount > 0),
    total_count      int    NOT NULL CHECK (total_count > 0 AND total_count <= 200),
    remaining_amount bigint NOT NULL,
    remaining_count  int    NOT NULL,
    status           text   NOT NULL DEFAULT 'CREATED'
                     CHECK (status IN ('CREATED','OPEN','FINISHED','EXPIRED','REFUNDED_FAILED')),
    escrow_account   bigint REFERENCES account(id),
    expire_at        timestamptz NOT NULL,
    created_at       timestamptz NOT NULL DEFAULT now(),
    updated_at       timestamptz NOT NULL DEFAULT now(),
    -- 防超发: 剩余不得为负; 每个红包至少 1 分
    CONSTRAINT rp_remaining_ok CHECK (remaining_amount >= 0 AND remaining_count >= 0
        AND remaining_amount <= total_amount AND remaining_count <= total_count
        AND remaining_amount >= remaining_count
        AND (remaining_count > 0 OR remaining_amount = 0))
);
CREATE INDEX rp_expire_idx ON red_packet (expire_at) WHERE status = 'OPEN';

-- 预分配份额: 创建时一次算好每份金额, 领取只是"认领一个槽位"
CREATE TABLE red_packet_slot (
    red_packet_id bigint NOT NULL REFERENCES red_packet(id),
    seq           int    NOT NULL,
    amount        bigint NOT NULL CHECK (amount > 0),
    claimer_id    bigint,
    claimed_at    timestamptz,
    claim_journal bigint REFERENCES journal(id),
    PRIMARY KEY (red_packet_id, seq),
    CHECK ((claimer_id IS NULL) = (claimed_at IS NULL))
);
-- 同一用户对同一红包只能领一次
CREATE UNIQUE INDEX rp_slot_claimer_uk ON red_packet_slot (red_packet_id, claimer_id)
    WHERE claimer_id IS NOT NULL;

-- 状态机合法迁移
CREATE FUNCTION trg_rp_transition() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.status <> OLD.status AND NOT (
          (OLD.status='CREATED' AND NEW.status IN ('OPEN'))
       OR (OLD.status='OPEN'    AND NEW.status IN ('FINISHED','EXPIRED'))
       OR (OLD.status='EXPIRED' AND NEW.status IN ('REFUNDED_FAILED'))
    ) THEN
        RAISE EXCEPTION 'illegal red_packet transition % -> %', OLD.status, NEW.status;
    END IF;
    NEW.updated_at := now();
    RETURN NEW;
END $$;
CREATE TRIGGER rp_transition BEFORE UPDATE ON red_packet
    FOR EACH ROW EXECUTE FUNCTION trg_rp_transition();

-- 发红包: 一个事务内 建单 + 建中间户 + 预分配槽位 + 记账(发送者 -> 红包中间户)
-- p_amounts 由应用层按"二倍均值"等算法生成, 此处只校验总额/份数/每份>=1
CREATE FUNCTION red_packet_create(p_idem_key text, p_sender bigint, p_amounts bigint[],
                                  p_expire_at timestamptz, p_conv text DEFAULT NULL,
                                  p_kind text DEFAULT 'RANDOM')
RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    v_id bigint; v_total bigint; v_n int; v_user_acc bigint; v_escrow bigint; v_i int;
BEGIN
    SELECT id INTO v_id FROM red_packet WHERE idem_key = p_idem_key;
    IF FOUND THEN RETURN v_id; END IF;                  -- 幂等重放

    v_n := array_length(p_amounts, 1);
    SELECT sum(a) INTO v_total FROM unnest(p_amounts) a;
    IF v_n IS NULL OR v_n < 1 OR (SELECT min(a) FROM unnest(p_amounts) a) < 1 THEN
        RAISE EXCEPTION 'invalid amounts';
    END IF;

    INSERT INTO red_packet (idem_key, sender_id, conversation_id, kind, total_amount, total_count,
                            remaining_amount, remaining_count, expire_at)
    VALUES (p_idem_key, p_sender, p_conv, p_kind, v_total, v_n, v_total, v_n, p_expire_at)
    ON CONFLICT (idem_key) DO NOTHING
    RETURNING id INTO v_id;
    IF v_id IS NULL THEN                                 -- 并发下被别人抢先插入
        SELECT id INTO v_id FROM red_packet WHERE idem_key = p_idem_key;
        RETURN v_id;
    END IF;

    INSERT INTO account (owner_type, owner_id, normal_side) VALUES ('RP_ESCROW', v_id, 'C')
    RETURNING id INTO v_escrow;
    v_user_acc := ensure_user_account(p_sender);

    FOR v_i IN 1..v_n LOOP
        INSERT INTO red_packet_slot (red_packet_id, seq, amount) VALUES (v_id, v_i, p_amounts[v_i]);
    END LOOP;

    -- 借: 发送者(余额减少) 贷: 红包中间户(余额增加); 余额不足时 CHECK 抛错, 整个事务回滚
    PERFORM ledger_post('rp:create:' || v_id, 'RP_CREATE', v_id, jsonb_build_array(
        jsonb_build_object('account_id', v_user_acc, 'direction', 'D', 'amount', v_total),
        jsonb_build_object('account_id', v_escrow,   'direction', 'C', 'amount', v_total)));

    UPDATE red_packet SET escrow_account = v_escrow, status = 'OPEN' WHERE id = v_id;
    RETURN v_id;
END $$;

-- 抢红包: 返回领到的金额; 重复领取返回同一金额(幂等)
-- 并发控制: red_packet 行 FOR UPDATE 串行化同一红包的领取; 不同红包互不阻塞
CREATE FUNCTION red_packet_claim(p_packet bigint, p_claimer bigint) RETURNS bigint
LANGUAGE plpgsql AS $$
DECLARE
    rp red_packet%ROWTYPE; v_slot red_packet_slot%ROWTYPE; v_user_acc bigint; v_j bigint;
BEGIN
    SELECT * INTO rp FROM red_packet WHERE id = p_packet FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'red packet not found'; END IF;

    -- 已领过: 幂等返回原金额
    SELECT * INTO v_slot FROM red_packet_slot WHERE red_packet_id = p_packet AND claimer_id = p_claimer;
    IF FOUND THEN RETURN v_slot.amount; END IF;

    IF rp.status <> 'OPEN' OR rp.expire_at <= now() OR rp.remaining_count = 0 THEN
        RAISE EXCEPTION 'red packet not claimable (status=%)', rp.status USING ERRCODE = 'P0001';
    END IF;

    -- 取下一个空槽位(持有红包行锁, 无并发竞争)
    SELECT * INTO v_slot FROM red_packet_slot
     WHERE red_packet_id = p_packet AND claimer_id IS NULL ORDER BY seq LIMIT 1;
    IF NOT FOUND THEN RAISE EXCEPTION 'no slot left'; END IF;

    v_user_acc := ensure_user_account(p_claimer);
    v_j := ledger_post('rp:claim:' || p_packet || ':' || p_claimer, 'RP_CLAIM', p_packet,
        jsonb_build_array(
            jsonb_build_object('account_id', rp.escrow_account, 'direction', 'D', 'amount', v_slot.amount),
            jsonb_build_object('account_id', v_user_acc,        'direction', 'C', 'amount', v_slot.amount)));

    UPDATE red_packet_slot SET claimer_id = p_claimer, claimed_at = now(), claim_journal = v_j
     WHERE red_packet_id = p_packet AND seq = v_slot.seq;
    UPDATE red_packet
       SET remaining_amount = remaining_amount - v_slot.amount,
           remaining_count  = remaining_count - 1,
           status = CASE WHEN remaining_count - 1 = 0 THEN 'FINISHED' ELSE status END
     WHERE id = p_packet;
    RETURN v_slot.amount;
END $$;

-- 过期退回: 由定时任务调用, 幂等; 退回剩余金额到发送者
CREATE FUNCTION red_packet_expire(p_packet bigint) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE rp red_packet%ROWTYPE; v_user_acc bigint; v_j bigint;
BEGIN
    SELECT * INTO rp FROM red_packet WHERE id = p_packet FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'red packet not found'; END IF;
    IF rp.status <> 'OPEN' THEN RETURN 0; END IF;       -- 已终态: 幂等空操作
    IF rp.expire_at > now() THEN RAISE EXCEPTION 'not expired yet'; END IF;

    IF rp.remaining_amount > 0 THEN
        v_user_acc := ensure_user_account(rp.sender_id);
        v_j := ledger_post('rp:refund:' || p_packet, 'RP_REFUND', p_packet, jsonb_build_array(
            jsonb_build_object('account_id', rp.escrow_account, 'direction', 'D', 'amount', rp.remaining_amount),
            jsonb_build_object('account_id', v_user_acc,        'direction', 'C', 'amount', rp.remaining_amount)));
    END IF;
    UPDATE red_packet SET status = 'EXPIRED', remaining_amount = 0, remaining_count = 0 WHERE id = p_packet;
    RETURN rp.remaining_amount;
END $$;

-- =====================================================================
-- 5. 转账
-- =====================================================================
CREATE TABLE transfer (
    id             bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    idem_key       text   NOT NULL UNIQUE,
    from_user      bigint NOT NULL,
    to_user        bigint NOT NULL CHECK (to_user <> from_user),
    amount         bigint NOT NULL CHECK (amount > 0),
    fee            bigint NOT NULL DEFAULT 0 CHECK (fee >= 0),
    status         text   NOT NULL DEFAULT 'INIT'
                   CHECK (status IN ('INIT','PENDING_CONFIRM','COMPLETED','REFUNDED')),
    refund_reason  text   CHECK (refund_reason IN ('REJECTED','EXPIRED','CANCELLED')),
    escrow_account bigint REFERENCES account(id),
    expire_at      timestamptz NOT NULL,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX trf_expire_idx ON transfer (expire_at) WHERE status = 'PENDING_CONFIRM';

CREATE FUNCTION trg_trf_transition() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.status <> OLD.status AND NOT (
          (OLD.status='INIT'            AND NEW.status = 'PENDING_CONFIRM')
       OR (OLD.status='PENDING_CONFIRM' AND NEW.status IN ('COMPLETED','REFUNDED'))
    ) THEN
        RAISE EXCEPTION 'illegal transfer transition % -> %', OLD.status, NEW.status;
    END IF;
    NEW.updated_at := now();
    RETURN NEW;
END $$;
CREATE TRIGGER trf_transition BEFORE UPDATE ON transfer
    FOR EACH ROW EXECUTE FUNCTION trg_trf_transition();

-- 发起转账: 发送者 -(amount)-> 转账中间户, 手续费 -> 手续费户(已收取的手续费退回时不退, 业务可调整)
CREATE FUNCTION transfer_create(p_idem_key text, p_from bigint, p_to bigint, p_amount bigint,
                                p_fee bigint, p_expire_at timestamptz)
RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE v_id bigint; v_from_acc bigint; v_escrow bigint; v_entries jsonb;
BEGIN
    SELECT id INTO v_id FROM transfer WHERE idem_key = p_idem_key;
    IF FOUND THEN RETURN v_id; END IF;

    INSERT INTO transfer (idem_key, from_user, to_user, amount, fee, expire_at)
    VALUES (p_idem_key, p_from, p_to, p_amount, p_fee, p_expire_at)
    ON CONFLICT (idem_key) DO NOTHING RETURNING id INTO v_id;
    IF v_id IS NULL THEN
        SELECT id INTO v_id FROM transfer WHERE idem_key = p_idem_key;
        RETURN v_id;
    END IF;

    INSERT INTO account (owner_type, owner_id, normal_side) VALUES ('TRF_ESCROW', v_id, 'C')
    RETURNING id INTO v_escrow;
    v_from_acc := ensure_user_account(p_from);
    PERFORM ensure_user_account(p_to);

    v_entries := jsonb_build_array(
        jsonb_build_object('account_id', v_from_acc, 'direction', 'D', 'amount', p_amount + p_fee),
        jsonb_build_object('account_id', v_escrow,   'direction', 'C', 'amount', p_amount));
    IF p_fee > 0 THEN
        v_entries := v_entries || jsonb_build_object('account_id', 2, 'direction', 'C', 'amount', p_fee);
    END IF;
    PERFORM ledger_post('trf:create:' || v_id, 'TRF_CREATE', v_id, v_entries);

    UPDATE transfer SET escrow_account = v_escrow, status = 'PENDING_CONFIRM' WHERE id = v_id;
    RETURN v_id;
END $$;

-- 收款确认: 中间户 -> 接收者. 状态 CAS 保证与退回互斥, 只会成功一个
CREATE FUNCTION transfer_confirm(p_id bigint, p_user bigint) RETURNS void LANGUAGE plpgsql AS $$
DECLARE t transfer%ROWTYPE; v_to_acc bigint;
BEGIN
    SELECT * INTO t FROM transfer WHERE id = p_id FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'transfer not found'; END IF;
    IF t.status = 'COMPLETED' THEN RETURN; END IF;       -- 幂等
    IF t.to_user <> p_user THEN RAISE EXCEPTION 'not the payee'; END IF;
    IF t.status <> 'PENDING_CONFIRM' OR t.expire_at <= now() THEN
        RAISE EXCEPTION 'transfer not confirmable (status=%)', t.status;
    END IF;
    v_to_acc := ensure_user_account(t.to_user);
    PERFORM ledger_post('trf:confirm:' || p_id, 'TRF_CONFIRM', p_id, jsonb_build_array(
        jsonb_build_object('account_id', t.escrow_account, 'direction', 'D', 'amount', t.amount),
        jsonb_build_object('account_id', v_to_acc,         'direction', 'C', 'amount', t.amount)));
    UPDATE transfer SET status = 'COMPLETED' WHERE id = p_id;
END $$;

-- 退回: reason = REJECTED(收款方拒收) / EXPIRED(超时, 定时任务) / CANCELLED
CREATE FUNCTION transfer_refund(p_id bigint, p_reason text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE t transfer%ROWTYPE; v_from_acc bigint;
BEGIN
    SELECT * INTO t FROM transfer WHERE id = p_id FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'transfer not found'; END IF;
    IF t.status = 'REFUNDED' THEN RETURN; END IF;        -- 幂等
    IF t.status <> 'PENDING_CONFIRM' THEN
        RAISE EXCEPTION 'transfer not refundable (status=%)', t.status;
    END IF;
    IF p_reason = 'EXPIRED' AND t.expire_at > now() THEN RAISE EXCEPTION 'not expired yet'; END IF;
    v_from_acc := ensure_user_account(t.from_user);
    PERFORM ledger_post('trf:refund:' || p_id, 'TRF_REFUND', p_id, jsonb_build_array(
        jsonb_build_object('account_id', t.escrow_account, 'direction', 'D', 'amount', t.amount),
        jsonb_build_object('account_id', v_from_acc,       'direction', 'C', 'amount', t.amount)));
    UPDATE transfer SET status = 'REFUNDED', refund_reason = p_reason WHERE id = p_id;
END $$;

-- =====================================================================
-- 6. 充值/提现(与外部通道对接), 通过外部清算户入账
--    充值: 借 清算户(资产增加) 贷 用户   提现: 借 用户 贷 清算户
-- =====================================================================
CREATE TABLE channel_order (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    idem_key    text   NOT NULL UNIQUE,                 -- 业务侧幂等键
    channel     text   NOT NULL,
    channel_txn text,                                   -- 通道流水号(回调到达后填)
    kind        text   NOT NULL CHECK (kind IN ('RECHARGE','WITHDRAW')),
    user_id     bigint NOT NULL,
    amount      bigint NOT NULL CHECK (amount > 0),
    status      text   NOT NULL DEFAULT 'PENDING' CHECK (status IN ('PENDING','SUCCESS','FAILED')),
    journal_id  bigint REFERENCES journal(id),
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);
-- 通道回调去重: 同一通道流水只能对应一笔订单
CREATE UNIQUE INDEX channel_txn_uk ON channel_order (channel, channel_txn) WHERE channel_txn IS NOT NULL;

-- =====================================================================
-- 7. 对账与差错
-- =====================================================================
-- 通道对账单(日终导入)
CREATE TABLE channel_statement (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    channel     text   NOT NULL,
    stmt_date   date   NOT NULL,
    channel_txn text   NOT NULL,
    kind        text   NOT NULL CHECK (kind IN ('RECHARGE','WITHDRAW')),
    amount      bigint NOT NULL CHECK (amount > 0),
    status      text   NOT NULL,
    UNIQUE (channel, channel_txn)
);

CREATE TABLE recon_batch (
    id         bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    biz_date   date NOT NULL,
    recon_type text NOT NULL CHECK (recon_type IN ('LEDGER_INTERNAL','CHANNEL','BIZ_VS_LEDGER')),
    status     text NOT NULL DEFAULT 'RUNNING' CHECK (status IN ('RUNNING','CLEAN','HAS_DIFF')),
    diff_count int  NOT NULL DEFAULT 0,
    trigger_type text NOT NULL DEFAULT 'SCHEDULED' CHECK (trigger_type IN ('SCHEDULED','MANUAL')),
    started_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    UNIQUE (biz_date, recon_type)             -- 同一天同类型只跑一批, 重跑需先作废
);

CREATE TABLE recon_diff (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    batch_id    bigint NOT NULL REFERENCES recon_batch(id),
    diff_type   text   NOT NULL CHECK (diff_type IN
                  ('BALANCE_MISMATCH','UNBALANCED_JOURNAL','ESCROW_RESIDUAL','PACKET_AMOUNT_MISMATCH',
                   'CHANNEL_MISSING_LOCAL','LOCAL_MISSING_CHANNEL','AMOUNT_MISMATCH','STATUS_MISMATCH',
                   'STUCK_ORDER')),
    ref_type    text   NOT NULL,              -- account / red_packet / transfer / channel_txn
    ref_id      text   NOT NULL,
    expected    bigint,
    actual      bigint,
    status      text   NOT NULL DEFAULT 'OPEN' CHECK (status IN ('OPEN','INVESTIGATING','RESOLVED','WRITTEN_OFF')),
    handler     text,
    resolution  text,
    fix_journal bigint REFERENCES journal(id),  -- 差错处理产生的冲正/调账凭证
    created_at  timestamptz NOT NULL DEFAULT now(),
    resolved_at timestamptz,
    UNIQUE (batch_id, diff_type, ref_type, ref_id)
);

-- 7.1 内部对账视图(应全部返回 0 行; 日终任务把非空结果写入 recon_diff)

-- (a) 账户余额 = 分录累计
CREATE VIEW v_recon_balance_mismatch AS
SELECT a.id AS account_id, a.balance AS actual,
       COALESCE(sum(CASE WHEN e.direction = a.normal_side THEN e.amount ELSE -e.amount END), 0) AS expected
  FROM account a LEFT JOIN journal_entry e ON e.account_id = a.id
 GROUP BY a.id, a.balance
HAVING a.balance <> COALESCE(sum(CASE WHEN e.direction = a.normal_side THEN e.amount ELSE -e.amount END), 0);

-- (b) 全局借贷平衡(试算平衡): 任意凭证借方 <> 贷方
CREATE VIEW v_recon_unbalanced_journal AS
SELECT journal_id, sum(amount) FILTER (WHERE direction='D') AS d,
       sum(amount) FILTER (WHERE direction='C') AS c
  FROM journal_entry GROUP BY journal_id
HAVING COALESCE(sum(amount) FILTER (WHERE direction='D'),0) <> COALESCE(sum(amount) FILTER (WHERE direction='C'),0);

-- (c) 红包: 中间户余额 应 = 红包剩余金额; 终态后应为 0
CREATE VIEW v_recon_red_packet AS
SELECT r.id AS red_packet_id, r.status, r.remaining_amount AS expected, a.balance AS actual
  FROM red_packet r JOIN account a ON a.id = r.escrow_account
 WHERE a.balance <> r.remaining_amount
    OR (r.status IN ('FINISHED','EXPIRED') AND a.balance <> 0)
    OR (r.status = 'OPEN' AND r.total_amount <> r.remaining_amount +
          (SELECT COALESCE(sum(s.amount),0) FROM red_packet_slot s
            WHERE s.red_packet_id = r.id AND s.claimer_id IS NOT NULL));

-- (d) 转账: 终态后中间户应为 0; 待确认时应等于 amount
CREATE VIEW v_recon_transfer AS
SELECT t.id AS transfer_id, t.status,
       CASE WHEN t.status = 'PENDING_CONFIRM' THEN t.amount ELSE 0 END AS expected, a.balance AS actual
  FROM transfer t JOIN account a ON a.id = t.escrow_account
 WHERE a.balance <> CASE WHEN t.status = 'PENDING_CONFIRM' THEN t.amount ELSE 0 END;

-- (e) 超时未终态的订单(悬挂单)
CREATE VIEW v_recon_stuck_order AS
SELECT 'red_packet' AS ref_type, id AS ref_id FROM red_packet
 WHERE status = 'OPEN' AND expire_at < now() - interval '1 hour'
UNION ALL
SELECT 'transfer', id FROM transfer
 WHERE status = 'PENDING_CONFIRM' AND expire_at < now() - interval '1 hour'
UNION ALL
SELECT 'transfer', id FROM transfer WHERE status = 'INIT' AND created_at < now() - interval '10 minutes';

-- 7.2 通道对账: 本地 channel_order(SUCCESS) 与 channel_statement 的差异
CREATE VIEW v_recon_channel AS
SELECT COALESCE(o.channel, s.channel) AS channel, COALESCE(o.channel_txn, s.channel_txn) AS channel_txn,
       CASE WHEN o.id IS NULL THEN 'CHANNEL_MISSING_LOCAL'
            WHEN s.id IS NULL THEN 'LOCAL_MISSING_CHANNEL'
            WHEN o.amount <> s.amount THEN 'AMOUNT_MISMATCH'
            ELSE 'STATUS_MISMATCH' END AS diff_type,
       o.amount AS local_amount, s.amount AS channel_amount
  FROM channel_order o
  FULL JOIN channel_statement s ON s.channel = o.channel AND s.channel_txn = o.channel_txn
 WHERE (o.id IS NULL AND s.status = 'SUCCESS')
    OR (s.id IS NULL AND o.status = 'SUCCESS')
    OR (o.id IS NOT NULL AND s.id IS NOT NULL AND (o.amount <> s.amount
        OR (o.status = 'SUCCESS') <> (s.status = 'SUCCESS')));

-- 差错处理: 通过冲正凭证红冲原凭证(借贷方向对调), 原凭证永不修改
CREATE FUNCTION ledger_reverse(p_journal bigint, p_memo text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE v_entries jsonb; j journal%ROWTYPE;
BEGIN
    SELECT * INTO j FROM journal WHERE id = p_journal;
    IF NOT FOUND THEN RAISE EXCEPTION 'journal not found'; END IF;
    SELECT jsonb_agg(jsonb_build_object('account_id', account_id,
               'direction', CASE direction WHEN 'D' THEN 'C' ELSE 'D' END, 'amount', amount))
      INTO v_entries FROM journal_entry WHERE journal_id = p_journal;
    RETURN ledger_post('reverse:' || p_journal, 'ADJUST', j.biz_id, v_entries, p_memo, p_journal);
END $$;

COMMIT;
