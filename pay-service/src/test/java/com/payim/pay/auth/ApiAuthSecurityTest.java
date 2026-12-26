package com.payim.pay.auth;

import static com.payim.pay.account.TestSupport.newUser;
import static org.assertj.core.api.Assertions.assertThat;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.get;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.post;
import static org.springframework.test.web.servlet.result.MockMvcResultMatchers.status;

import java.time.Instant;
import java.util.Map;
import java.util.UUID;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.autoconfigure.web.servlet.AutoConfigureMockMvc;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.web.client.TestRestTemplate;
import org.springframework.boot.test.web.server.LocalServerPort;
import org.springframework.http.HttpEntity;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpMethod;
import org.springframework.http.HttpStatus;
import org.springframework.http.MediaType;
import org.springframework.http.ResponseEntity;
import org.springframework.test.web.servlet.MockMvc;

/**
 * SEC-01 / SEC-02 / SEC-03 / SEC-06:HTTP 层鉴权、越权、内部接口、金额篡改的回归测试。
 *
 * <p>修复前:任何人加 {@code X-User-Id: <任意 uid>} 就能查/动别人的钱,/internal/** 完全开放。
 */
@SpringBootTest(
    webEnvironment = SpringBootTest.WebEnvironment.RANDOM_PORT,
    properties = {
      "payim.reconcile.enabled=true",
      "payim.reconcile.schedule-enabled=false",
      "spring.datasource.url=${payim.test.db-url:jdbc:h2:mem:authsec;MODE=PostgreSQL;DATABASE_TO_LOWER=TRUE;DEFAULT_NULL_ORDERING=HIGH;LOCK_TIMEOUT=10000;DB_CLOSE_DELAY=-1}"
    })
@AutoConfigureMockMvc
class ApiAuthSecurityTest {
  static final String BASE = "/api/pay/v1";
  @Autowired TestRestTemplate rest;
  @Autowired MockMvc mvc;

  @SuppressWarnings("unchecked")
  ResponseEntity<Map<String, Object>> call(HttpMethod m, String path, HttpHeaders h, String json) {
    h.setContentType(MediaType.APPLICATION_JSON);
    return (ResponseEntity<Map<String, Object>>)
        (ResponseEntity<?>) rest.exchange(BASE + path, m, new HttpEntity<>(json, h), Map.class);
  }

  HttpHeaders as(long uid) {
    HttpHeaders h = new HttpHeaders();
    h.setBearerAuth(TestTokens.userToken(uid));
    return h;
  }

  ResponseEntity<Map<String, Object>> postAs(long uid, String path, String json) {
    HttpHeaders h = as(uid);
    h.set("Idempotency-Key", UUID.randomUUID().toString());
    return call(HttpMethod.POST, path, h, json);
  }

  long balance(long uid) {
    var r = call(HttpMethod.GET, "/balance", as(uid), null);
    return ((Number) r.getBody().get("balance")).longValue();
  }

  void fund(long uid, long amount) {
    assertThat(
            postAs(uid, "/recharges", "{\"channel\":\"SIM\",\"amount\":" + amount + "}")
                .getStatusCode())
        .isEqualTo(HttpStatus.OK);
  }

  // ---------------------------------------------------------------- SEC-01 鉴权绕过

  @Test
  void noCredentialsIs401OnEveryApiRoute() {
    for (String path : new String[] {"/balance", "/transfers/1"}) {
      assertThat(call(HttpMethod.GET, path, new HttpHeaders(), null).getStatusCode())
          .as(path)
          .isEqualTo(HttpStatus.UNAUTHORIZED);
    }
    for (String path :
        new String[] {"/recharges", "/withdrawals", "/transfers", "/transfers/1/confirm"}) {
      HttpHeaders h = new HttpHeaders();
      h.set("Idempotency-Key", "k");
      assertThat(
              call(HttpMethod.POST, path, h, "{\"channel\":\"SIM\",\"amount\":1}").getStatusCode())
          .as(path)
          .isEqualTo(HttpStatus.UNAUTHORIZED);
    }
    // 未知路径同样先要求鉴权(默认拒绝),不泄露路由是否存在。
    assertThat(rest.getForEntity("/anything", String.class).getStatusCode())
        .isEqualTo(HttpStatus.UNAUTHORIZED);
  }

  @Test
  void spoofedXUserIdHeaderIsNotAnIdentity() {
    long victim = newUser();
    fund(victim, 5000);
    // 只带 X-User-Id(旧的占位身份):401。
    HttpHeaders h = new HttpHeaders();
    h.set("X-User-Id", String.valueOf(victim));
    assertThat(call(HttpMethod.GET, "/balance", h, null).getStatusCode())
        .isEqualTo(HttpStatus.UNAUTHORIZED);
    // 有自己的合法令牌 + 伪造别人的 X-User-Id:看到的仍是自己的余额(0),不是 victim 的。
    long attacker = newUser();
    HttpHeaders h2 = as(attacker);
    h2.set("X-User-Id", String.valueOf(victim));
    var r = call(HttpMethod.GET, "/balance", h2, null);
    assertThat(((Number) r.getBody().get("userId")).longValue()).isEqualTo(attacker);
    assertThat(((Number) r.getBody().get("balance")).longValue()).isZero();
    // 伪造头动不了别人的钱。
    h2.set("Idempotency-Key", UUID.randomUUID().toString());
    var t =
        call(HttpMethod.POST, "/transfers", h2, "{\"toUserId\":" + attacker + "1,\"amount\":100}");
    assertThat(t.getStatusCode()).isEqualTo(HttpStatus.UNPROCESSABLE_ENTITY); // 攻击者自己没钱
    assertThat(balance(victim)).isEqualTo(5000);
  }

  @Test
  void invalidTokensAre401() {
    long now = Instant.now().getEpochSecond();
    String[] bad = {
      "garbage",
      TestTokens.hs256(1, now - 60, "payim-pay"), // 过期
      TestTokens.hs256(1, now + 600, "someone-else"), // aud 错
      TestTokens.hs256(1, now + 600, null), // 无 aud
      TestTokens.hs256(1, now + 10L * 365 * 86400, "payim-pay"), // 永不过期
      TestTokens.hs256(
          "wrong-secret-wrong-secret-wrong-secret".getBytes(),
          TestTokens.claims(1, now + 600, "payim-pay")),
      TestTokens.none(TestTokens.claims(1, now + 600, "payim-pay")),
      TestTokens.userToken(1) + "x",
    };
    for (String t : bad) {
      HttpHeaders h = new HttpHeaders();
      h.setBearerAuth(t);
      assertThat(call(HttpMethod.GET, "/balance", h, null).getStatusCode())
          .as(t)
          .isEqualTo(HttpStatus.UNAUTHORIZED);
    }
    // 非 Bearer 方案
    HttpHeaders basic = new HttpHeaders();
    basic.set("Authorization", "Basic " + TestTokens.userToken(1));
    assertThat(call(HttpMethod.GET, "/balance", basic, null).getStatusCode())
        .isEqualTo(HttpStatus.UNAUTHORIZED);
  }

  @Test
  void audienceArrayTokenIsAccepted() {
    long u = newUser();
    HttpHeaders h = new HttpHeaders();
    h.setBearerAuth(TestTokens.withAudArray(u));
    assertThat(call(HttpMethod.GET, "/balance", h, null).getStatusCode()).isEqualTo(HttpStatus.OK);
  }

  @Test
  void healthStaysPublic() {
    assertThat(
            rest.getForEntity("/actuator/health", String.class).getStatusCode().is2xxSuccessful())
        .isTrue();
    // 其他 actuator 端点不公开。
    assertThat(rest.getForEntity("/actuator/env", String.class).getStatusCode())
        .isEqualTo(HttpStatus.UNAUTHORIZED);
  }

  // ---------------------------------------------------------------- SEC-02 /internal/**

  @Test
  void internalEndpointsRequireInternalKey() throws Exception {
    String[] paths = {
      "/internal/reconcile/batches/1",
      "/internal/reconcile/batches/1/report.csv",
      "/internal/reconcile/batches/1/report.json",
    };
    for (String p : paths) {
      mvc.perform(get(p)).andExpect(status().isForbidden());
      // 用户 JWT 不能进内部接口。
      mvc.perform(get(p).header("Authorization", "Bearer " + TestTokens.userToken(1)))
          .andExpect(status().isForbidden());
      mvc.perform(get(p).header("X-Internal-Key", "wrong-key-wrong-key"))
          .andExpect(status().isForbidden());
      mvc.perform(get(p).header("X-Internal-Key", TestTokens.INTERNAL_KEY.substring(1)))
          .andExpect(status().isForbidden());
      // 正确的密钥:到达控制器(批次不存在 → 404,而不是 403)。
      mvc.perform(get(p).header("X-Internal-Key", TestTokens.INTERNAL_KEY))
          .andExpect(status().isNotFound());
    }
    mvc.perform(post("/internal/reconcile/run")).andExpect(status().isForbidden());
    mvc.perform(
            post("/internal/reconcile/run")
                .header("Authorization", "Bearer " + TestTokens.userToken(1)))
        .andExpect(status().isForbidden());
    mvc.perform(post("/internal/reconcile/run").header("X-Internal-Key", TestTokens.INTERNAL_KEY))
        .andExpect(status().isOk());
  }

  @Test
  void internalKeyDoesNotAuthenticateUserRoutes() {
    HttpHeaders h = new HttpHeaders();
    h.set("X-Internal-Key", TestTokens.INTERNAL_KEY);
    assertThat(call(HttpMethod.GET, "/balance", h, null).getStatusCode())
        .isEqualTo(HttpStatus.UNAUTHORIZED);
  }

  @Test
  void internalPathTricksDoNotBypass() throws Exception {
    String jwt = "Bearer " + TestTokens.userToken(1);
    for (String p :
        new String[] {
          "/internal/reconcile//batches/1",
          "/internal;x=1/reconcile/batches/1",
          "/internal/reconcile/batches/1;jsessionid=x",
          "/api/pay/v1/../../internal/reconcile/batches/1",
          "/api/pay/v1/./../internal/reconcile/batches/1",
          "/internal/./reconcile/batches/1",
        }) {
      int s =
          mvc.perform(get(p).header("Authorization", jwt)).andReturn().getResponse().getStatus();
      // 允许 400/403(被拒);绝不能是 200 / 404(说明用用户令牌进了内部路由)。
      assertThat(s).as(p).isIn(400, 403);
    }
  }

  @LocalServerPort int port;

  @Test
  void doubleSlashInternalPathIsStillInternalOverRealHttp() {
    HttpHeaders h = new HttpHeaders();
    h.setBearerAuth(TestTokens.userToken(1));
    var r =
        rest.exchange(
            java.net.URI.create("http://localhost:" + port + "//internal/reconcile/batches/1"),
            HttpMethod.GET,
            new HttpEntity<>(h),
            String.class);
    assertThat(r.getStatusCode().value()).isIn(400, 403);
  }

  // ---------------------------------------------------------------- SEC-03 越权

  @Test
  void strangersCannotReadOrActOnSomeoneElsesTransfer() {
    long a = newUser();
    long b = newUser();
    long eve = newUser();
    fund(a, 10_000);
    var t = postAs(a, "/transfers", "{\"toUserId\":" + b + ",\"amount\":3000}");
    assertThat(t.getStatusCode()).isEqualTo(HttpStatus.OK);
    long id = ((Number) t.getBody().get("id")).longValue();
    // 读:非当事人与不存在一样 404。
    assertThat(call(HttpMethod.GET, "/transfers/" + id, as(eve), null).getStatusCode())
        .isEqualTo(HttpStatus.NOT_FOUND);
    assertThat(call(HttpMethod.GET, "/transfers/" + id, as(a), null).getStatusCode())
        .isEqualTo(HttpStatus.OK);
    // 动:陌生人收款/拒收/撤销都被拒,资金不变。
    assertThat(postAs(eve, "/transfers/" + id + "/confirm", null).getStatusCode())
        .isEqualTo(HttpStatus.FORBIDDEN);
    assertThat(
            postAs(eve, "/transfers/" + id + "/refund", "{\"reason\":\"REJECTED\"}")
                .getStatusCode())
        .isEqualTo(HttpStatus.FORBIDDEN);
    assertThat(
            postAs(eve, "/transfers/" + id + "/refund", "{\"reason\":\"CANCELLED\"}")
                .getStatusCode())
        .isEqualTo(HttpStatus.FORBIDDEN);
    // 发送者不能自己收款;收款人不能以"撤销"名义退款。
    assertThat(postAs(a, "/transfers/" + id + "/confirm", null).getStatusCode())
        .isEqualTo(HttpStatus.FORBIDDEN);
    assertThat(
            postAs(b, "/transfers/" + id + "/refund", "{\"reason\":\"CANCELLED\"}").getStatusCode())
        .isEqualTo(HttpStatus.FORBIDDEN);
    // 任何人都不能用 API 触发系统专用的 EXPIRED。
    assertThat(
            postAs(a, "/transfers/" + id + "/refund", "{\"reason\":\"EXPIRED\"}").getStatusCode())
        .isEqualTo(HttpStatus.BAD_REQUEST);
    assertThat(balance(a)).isEqualTo(7000);
    assertThat(balance(b)).isZero();
    assertThat(balance(eve)).isZero();
  }

  @Test
  void sameIdempotencyKeyFromDifferentUsersDoesNotCollide() {
    long a = newUser();
    long b = newUser();
    long c = newUser();
    fund(a, 1000);
    fund(b, 1000);
    String key = UUID.randomUUID().toString();
    HttpHeaders ha = as(a);
    ha.set("Idempotency-Key", key);
    HttpHeaders hb = as(b);
    hb.set("Idempotency-Key", key);
    var ta = call(HttpMethod.POST, "/transfers", ha, "{\"toUserId\":" + c + ",\"amount\":100}");
    var tb = call(HttpMethod.POST, "/transfers", hb, "{\"toUserId\":" + c + ",\"amount\":100}");
    assertThat(ta.getBody().get("id")).isNotEqualTo(tb.getBody().get("id"));
    assertThat(((Number) ta.getBody().get("fromUser")).longValue()).isEqualTo(a);
    assertThat(((Number) tb.getBody().get("fromUser")).longValue()).isEqualTo(b);
    assertThat(balance(a)).isEqualTo(900);
    assertThat(balance(b)).isEqualTo(900);
  }

  // ---------------------------------------------------------------- SEC-06 金额篡改

  @Test
  void clientCannotChooseFeeAndAmountsAreBounded() {
    long a = newUser();
    long b = newUser();
    fund(a, 10_000);
    // 请求体里夹带 fee / from_user 等字段:被忽略,手续费由服务端配置决定,发送者来自令牌。
    var t =
        postAs(
            a,
            "/transfers",
            "{\"toUserId\":" + b + ",\"amount\":1000,\"fee\":-500,\"fromUser\":" + b + "}");
    assertThat(t.getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(((Number) t.getBody().get("fee")).longValue()).isZero();
    assertThat(((Number) t.getBody().get("fromUser")).longValue()).isEqualTo(a);
    assertThat(balance(a)).isEqualTo(9000);

    String[] badAmounts = {
      "0",
      "-1",
      "-9223372036854775808",
      "100000001",
      "9223372036854775807",
      "9223372036854775808",
      "1e3",
      "1.0",
      "\"100\"",
      "null",
      "[]",
      "{}"
    };
    for (String amt : badAmounts) {
      for (String path : new String[] {"/recharges", "/withdrawals"}) {
        var r = postAs(a, path, "{\"channel\":\"SIM\",\"amount\":" + amt + "}");
        assertThat(r.getStatusCode())
            .as("%s amount=%s", path, amt)
            .isEqualTo(HttpStatus.BAD_REQUEST);
      }
      var r = postAs(a, "/transfers", "{\"toUserId\":" + b + ",\"amount\":" + amt + "}");
      assertThat(r.getStatusCode()).as("transfer amount=%s", amt).isEqualTo(HttpStatus.BAD_REQUEST);
    }
    for (String to : new String[] {"0", "-5", "null", "\"x\"", "1.5"}) {
      var r = postAs(a, "/transfers", "{\"toUserId\":" + to + ",\"amount\":1}");
      assertThat(r.getStatusCode()).as("to=%s", to).isEqualTo(HttpStatus.BAD_REQUEST);
    }
    for (String ch : new String[] {"'; DROP TABLE account;--", "a b", "x".repeat(33), "../x", ""}) {
      var r = postAs(a, "/recharges", "{\"channel\":\"" + ch + "\",\"amount\":1}");
      assertThat(r.getStatusCode()).as("channel=%s", ch).isEqualTo(HttpStatus.BAD_REQUEST);
    }
    assertThat(balance(a)).isEqualTo(9000);
    assertThat(balance(b)).isZero();
  }

  @Test
  void sqlAndJsonInjectionInUserControlledStringsIsInert() {
    long a = newUser();
    // Idempotency-Key 是用户可控字符串,会进入 SQL 参数与账本幂等键;必须只当数据。
    HttpHeaders h = as(a);
    h.set("Idempotency-Key", "k' OR '1'='1'; DROP TABLE account; --");
    var r = call(HttpMethod.POST, "/recharges", h, "{\"channel\":\"SIM\",\"amount\":100}");
    assertThat(r.getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(balance(a)).isEqualTo(100);
    // 超长键被拒绝。
    h.set("Idempotency-Key", "k".repeat(151));
    assertThat(
            call(HttpMethod.POST, "/recharges", h, "{\"channel\":\"SIM\",\"amount\":100}")
                .getStatusCode())
        .isNotEqualTo(HttpStatus.OK);
    // 畸形 JSON 不泄露堆栈/内部信息。
    var bad = call(HttpMethod.POST, "/recharges", as(a), "{\"channel\":");
    assertThat(bad.getStatusCode()).isEqualTo(HttpStatus.BAD_REQUEST);
    assertThat(String.valueOf(bad.getBody())).doesNotContain("Exception").doesNotContain("at com.");
    assertThat(balance(a)).isEqualTo(100);
  }
}
