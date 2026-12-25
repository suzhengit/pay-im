-- 仅 PostgreSQL:凭证/分录只增不改,借贷平衡延迟约束(与 docs/ledger-schema.sql 一致)。H2 下没有这层防线,
-- 由 LedgerServiceImpl 在应用层保证。本文件未在真实 PostgreSQL 上执行过。
CREATE FUNCTION trg_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '% is append-only; use a reversal journal', TG_TABLE_NAME;
END $$;
CREATE TRIGGER journal_immutable BEFORE UPDATE OR DELETE ON journal
    FOR EACH ROW EXECUTE FUNCTION trg_immutable();
CREATE TRIGGER entry_immutable BEFORE UPDATE OR DELETE ON journal_entry
    FOR EACH ROW EXECUTE FUNCTION trg_immutable();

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
