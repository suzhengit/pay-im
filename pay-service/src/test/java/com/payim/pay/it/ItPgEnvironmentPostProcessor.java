package com.payim.pay.it;

import java.util.HashMap;
import java.util.Map;
import java.util.UUID;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.env.EnvironmentPostProcessor;
import org.springframework.core.env.ConfigurableEnvironment;
import org.springframework.core.env.MapPropertySource;

/**
 * 仅在 {@code it-pg} profile 下生效:把测试切到真实 PostgreSQL。每个 Spring 上下文使用独立 schema(等价于 H2 每个上下文一个内存库), 由
 * Flyway 创建并迁移,避免各测试类之间的数据互相干扰。
 *
 * <p>连接串用 {@code -Dpayim.it.pg-url=...}(默认 localhost:15432/payim),用户/密码 {@code
 * payim.it.pg-user/pg-password}(默认 pay/pay)。{@code payim.it.schema} 可指定固定 schema(跨重启测试用)。同时发布
 * {@code payim.test.db-url}, 供测试里硬编码了 H2 地址的 {@code @SpringBootTest(properties=...)} 引用。
 */
public class ItPgEnvironmentPostProcessor implements EnvironmentPostProcessor {
  @Override
  public void postProcessEnvironment(ConfigurableEnvironment env, SpringApplication app) {
    if (!env.acceptsProfiles(org.springframework.core.env.Profiles.of("it-pg"))) {
      return;
    }
    String base = env.getProperty("payim.it.pg-url", "jdbc:postgresql://localhost:15432/payim");
    String schema = env.getProperty("payim.it.schema");
    if (schema == null || schema.isBlank()) {
      schema = "it_" + UUID.randomUUID().toString().replace("-", "").substring(0, 12);
    }
    String url = base + (base.contains("?") ? "&" : "?") + "currentSchema=" + schema;
    Map<String, Object> m = new HashMap<>();
    m.put("spring.datasource.url", url);
    m.put("spring.datasource.username", env.getProperty("payim.it.pg-user", "pay"));
    m.put("spring.datasource.password", env.getProperty("payim.it.pg-password", "pay"));
    m.put("spring.datasource.driver-class-name", "org.postgresql.Driver");
    m.put("spring.flyway.schemas", schema);
    m.put("spring.flyway.default-schema", schema);
    m.put("payim.test.db-url", url);
    env.getPropertySources().addFirst(new MapPropertySource("itPg", m));
  }
}
