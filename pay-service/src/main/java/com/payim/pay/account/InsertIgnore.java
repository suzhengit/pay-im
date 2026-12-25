package com.payim.pay.account;

import javax.sql.DataSource;
import org.springframework.dao.DuplicateKeyException;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.stereotype.Component;

/**
 * 可移植的"插入,冲突则忽略"。PostgreSQL 用 {@code ON CONFLICT DO NOTHING}(冲突不会使事务进入 aborted 状态,且并发冲突方会等待对方提交);
 * H2 不支持该语法,改为直接 INSERT 并捕获唯一约束异常(H2 语句失败不破坏事务)。返回受影响行数,0 表示已存在。
 */
@Component
public class InsertIgnore {

  private final JdbcTemplate jdbc;
  private final boolean postgres;

  public InsertIgnore(JdbcTemplate jdbc, DataSource ds) {
    this.jdbc = jdbc;
    boolean pg;
    try (var c = ds.getConnection()) {
      pg = c.getMetaData().getDatabaseProductName().toLowerCase().contains("postgres");
    } catch (java.sql.SQLException e) {
      throw new IllegalStateException(e);
    }
    this.postgres = pg;
  }

  /**
   * @param insertSql 普通 INSERT 语句(不含 ON CONFLICT)
   * @param conflictTarget 冲突目标列,如 {@code (idem_key)}
   */
  public int execute(String insertSql, String conflictTarget, Object... args) {
    if (postgres) {
      return jdbc.update(insertSql + " ON CONFLICT " + conflictTarget + " DO NOTHING", args);
    }
    try {
      return jdbc.update(insertSql, args);
    } catch (DuplicateKeyException e) {
      return 0;
    }
  }
}
