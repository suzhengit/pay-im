package com.payim.pay;

import static org.assertj.core.api.Assertions.assertThat;

import com.zaxxer.hikari.HikariDataSource;
import javax.sql.DataSource;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;

/** 回归(混沌场景 4):数据库不可用时借连接必须在几秒内失败,默认 30s 会让请求挂到客户端超时。 */
@SpringBootTest
class DataSourceTimeoutTest {
  @Autowired private DataSource dataSource;

  @Test
  void connectionTimeoutIsShort() {
    assertThat(dataSource).isInstanceOf(HikariDataSource.class);
    assertThat(((HikariDataSource) dataSource).getConnectionTimeout()).isLessThanOrEqualTo(10_000);
  }
}
