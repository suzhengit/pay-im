package com.payim.pay.redpacket;

import static org.assertj.core.api.Assertions.assertThat;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.payim.pay.PayServiceApplication;
import com.payim.pay.account.FundingService;
import com.payim.pay.account.TestSupport;
import com.payim.pay.auth.TestTokens;
import com.payim.pay.redpacket.MembershipSource.ConversationType;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.file.Path;
import java.time.Instant;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.UUID;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import org.springframework.boot.builder.SpringApplicationBuilder;
import org.springframework.context.ConfigurableApplicationContext;
import org.springframework.jdbc.core.JdbcTemplate;

/**
 * 跨重启状态保持:H2 文件库,三次完整地启停整个应用上下文(进程内的内存库存随之丢失,Redis 库存需从数据库重建)。 红包、槽位、领取记录、账本、outbox
 * 都必须留在库里,重复领取仍幂等,过期退回只退一次。
 */
class RedPacketRestartTest {
  static final ObjectMapper JSON = new ObjectMapper();
  static final HttpClient HTTP = HttpClient.newHttpClient();

  @TempDir Path dir;

  /** it-pg profile 下三次启动共用同一个 schema(跨重启保持状态)。 */
  final String schemaId = UUID.randomUUID().toString().replace("-", "").substring(0, 10);

  ConfigurableApplicationContext start() {
    String url =
        "jdbc:h2:file:"
            + dir.resolve("payim")
            + ";MODE=PostgreSQL;DATABASE_TO_LOWER=TRUE;DEFAULT_NULL_ORDERING=HIGH;LOCK_TIMEOUT=10000";
    return new SpringApplicationBuilder(PayServiceApplication.class)
        .properties(
            "server.port=0", "spring.datasource.url=" + url, "payim.it.schema=restart_" + schemaId)
        .run();
  }

  static JsonNode call(
      ConfigurableApplicationContext ctx, String method, String path, long user, String body)
      throws Exception {
    String port = ctx.getEnvironment().getProperty("local.server.port");
    HttpRequest.Builder b =
        HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/api/pay/v1" + path))
            .header("Authorization", "Bearer " + TestTokens.userToken(user))
            .header("Idempotency-Key", UUID.randomUUID().toString())
            .header("Content-Type", "application/json");
    b.method(
        method,
        body == null
            ? HttpRequest.BodyPublishers.noBody()
            : HttpRequest.BodyPublishers.ofString(body));
    HttpResponse<String> r = HTTP.send(b.build(), HttpResponse.BodyHandlers.ofString());
    ObjectMapper m = JSON;
    JsonNode n = m.readTree(r.body());
    ((com.fasterxml.jackson.databind.node.ObjectNode) n).put("_status", r.statusCode());
    return n;
  }

  static long balance(ConfigurableApplicationContext ctx, long user) throws Exception {
    return call(ctx, "GET", "/balance", user, null).get("balance").asLong();
  }

  @Test
  void stateSurvivesRestartsAndNothingIsPaidTwice() throws Exception {
    long a = TestSupport.newUser();
    long b = TestSupport.newUser();
    long c = TestSupport.newUser();
    long d = TestSupport.newUser();
    String conv = "g:31337";
    long id;
    long bAmount;
    long cAmount;

    // ---- 第一次启动:充值、发 4 份红包、两人领取
    try (ConfigurableApplicationContext ctx = start()) {
      ctx.getBean(FakeMembershipSource.class).register(conv, ConversationType.GROUP, a, b, c, d);
      ctx.getBean(FundingService.class).recharge(a, UUID.randomUUID().toString(), "SIM", 5_000);
      JsonNode created =
          call(
              ctx,
              "POST",
              "/red-packets",
              a,
              "{\"conversationId\":\""
                  + conv
                  + "\",\"kind\":\"RANDOM\",\"totalAmount\":1000,\"count\":4}");
      assertThat(created.get("_status").asInt()).isEqualTo(200);
      id = created.get("id").asLong();
      JsonNode rb = call(ctx, "POST", "/red-packets/" + id + "/claim", b, null);
      JsonNode rc = call(ctx, "POST", "/red-packets/" + id + "/claim", c, null);
      assertThat(rb.get("_status").asInt()).isEqualTo(200);
      bAmount = rb.get("amount").asLong();
      cAmount = rc.get("amount").asLong();
      assertThat(balance(ctx, a)).isEqualTo(4_000);
    }

    // ---- 第二次启动:新进程、空库存、新的会话成员源
    long dAmount;
    try (ConfigurableApplicationContext ctx = start()) {
      ctx.getBean(FakeMembershipSource.class).register(conv, ConversationType.GROUP, a, b, c, d);
      JsonNode detail = call(ctx, "GET", "/red-packets/" + id, a, null);
      assertThat(detail.get("status").asText()).isEqualTo("OPEN");
      assertThat(detail.get("remainingCount").asInt()).isEqualTo(2);
      assertThat(detail.get("remainingAmount").asLong()).isEqualTo(1000 - bAmount - cAmount);
      assertThat(balance(ctx, b)).isEqualTo(bAmount);

      // 已领的人重复领:返回首次金额,不再入账(库存重建后仍幂等)
      JsonNode again = call(ctx, "POST", "/red-packets/" + id + "/claim", b, null);
      assertThat(again.get("firstTime").asBoolean()).isFalse();
      assertThat(again.get("amount").asLong()).isEqualTo(bAmount);
      assertThat(balance(ctx, b)).isEqualTo(bAmount);

      // 新人从重建的库存里领到剩下的份额之一
      JsonNode rd = call(ctx, "POST", "/red-packets/" + id + "/claim", d, null);
      assertThat(rd.get("_status").asInt()).isEqualTo(200);
      dAmount = rd.get("amount").asLong();
      assertThat(dAmount).isBetween(1L, 1000 - bAmount - cAmount - 1);
      JsonNode recs = call(ctx, "GET", "/red-packets/" + id + "/claims", a, null);
      assertThat(recs.get("claims")).hasSize(3);
      assertThat(recs.get("claims").get(0).get("userId").asLong()).isEqualTo(b);
      assertThat(recs.get("claims").get(2).get("userId").asLong()).isEqualTo(d);

      // 让红包过期(改库里的到期时间,等价于时间流逝),过期任务退回剩余
      ctx.getBean(JdbcTemplate.class)
          .update(
              "UPDATE red_packet SET expire_at = ? WHERE id = ?",
              OffsetDateTime.ofInstant(Instant.now().minusSeconds(5), ZoneOffset.UTC),
              id);
      assertThat(ctx.getBean(RedPacketService.class).expireDue(10)).isEqualTo(1);
      assertThat(balance(ctx, a)).isEqualTo(4_000 + (1000 - bAmount - cAmount - dAmount));
    }

    // ---- 第三次启动:终态保持,不会被再次退回或再次领取
    try (ConfigurableApplicationContext ctx = start()) {
      ctx.getBean(FakeMembershipSource.class).register(conv, ConversationType.GROUP, a, b, c, d);
      JsonNode detail = call(ctx, "GET", "/red-packets/" + id, c, null);
      assertThat(detail.get("status").asText()).isEqualTo("EXPIRED");
      assertThat(detail.get("myAmount").asLong()).isEqualTo(cAmount);
      long aBefore = balance(ctx, a);
      assertThat(ctx.getBean(RedPacketService.class).expire(id)).isZero();
      assertThat(ctx.getBean(RedPacketService.class).expireDue(10)).isZero();
      assertThat(balance(ctx, a)).isEqualTo(aBefore);
      JsonNode late = call(ctx, "POST", "/red-packets/" + id + "/claim", a, null);
      assertThat(late.get("_status").asInt()).isEqualTo(409);
      assertThat(late.get("code").asText()).isEqualTo("NOT_CLAIMABLE");
      // 过期后已领的人再点领取也是 409,但详情里仍能看到自己领到的金额
      assertThat(call(ctx, "POST", "/red-packets/" + id + "/claim", b, null).get("_status").asInt())
          .isEqualTo(409);
      assertThat(call(ctx, "GET", "/red-packets/" + id, b, null).get("myAmount").asLong())
          .isEqualTo(bAmount);
      // 资金守恒:四个人合计 = 充值总额
      assertThat(balance(ctx, a) + balance(ctx, b) + balance(ctx, c) + balance(ctx, d))
          .isEqualTo(5_000);
      // 三个 claimed 事件 + 一个 expired 事件都在 outbox
      Integer events =
          ctx.getBean(JdbcTemplate.class)
              .queryForObject(
                  "SELECT COUNT(*) FROM outbox WHERE aggregate_type = 'redpacket' AND aggregate_id = ?",
                  Integer.class,
                  String.valueOf(id));
      assertThat(events).isEqualTo(4);
    }
  }
}
