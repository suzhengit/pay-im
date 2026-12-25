-- 仅 PostgreSQL:红包状态机合法迁移(与 docs/ledger-schema.sql 的 trg_rp_transition 一致)。
-- H2 没有这层防线,由 RedPacketStatus 在应用层保证。本文件未在真实 PostgreSQL 上执行过。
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
