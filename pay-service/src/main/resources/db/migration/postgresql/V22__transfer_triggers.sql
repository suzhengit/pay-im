-- 仅 PostgreSQL:转账状态机合法迁移(与 docs/ledger-schema.sql 的 trg_trf_transition 一致)。
-- 在真实 PostgreSQL 16 上随全部 pay-service 测试执行过(见 docs/real-env-verification.md)。
-- 只有 INIT -> PENDING_CONFIRM -> COMPLETED/REFUNDED 合法;终态之后不能再改状态。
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
