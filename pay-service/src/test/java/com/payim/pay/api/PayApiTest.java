package com.payim.pay.api;

import static com.payim.pay.account.TestSupport.newUser;
import static org.assertj.core.api.Assertions.assertThat;

import com.payim.pay.auth.TestTokens;
import java.util.Map;
import java.util.UUID;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.web.client.TestRestTemplate;
import org.springframework.http.HttpEntity;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpMethod;
import org.springframework.http.HttpStatus;
import org.springframework.http.MediaType;
import org.springframework.http.ResponseEntity;

@SpringBootTest(webEnvironment = SpringBootTest.WebEnvironment.RANDOM_PORT)
class PayApiTest {

  private static final String BASE = "/api/pay/v1";
  @Autowired TestRestTemplate rest;

  @SuppressWarnings("unchecked")
  private ResponseEntity<Map<String, Object>> post(
      String path, long user, String key, String json) {
    HttpHeaders h = new HttpHeaders();
    h.setContentType(MediaType.APPLICATION_JSON);
    h.setBearerAuth(TestTokens.userToken(user));
    if (key != null) {
      h.set(ApiHeaders.IDEMPOTENCY_KEY, key);
    }
    return (ResponseEntity<Map<String, Object>>)
        (ResponseEntity<?>)
            rest.exchange(BASE + path, HttpMethod.POST, new HttpEntity<>(json, h), Map.class);
  }

  private long balance(long user) {
    HttpHeaders h = new HttpHeaders();
    h.setBearerAuth(TestTokens.userToken(user));
    var r = rest.exchange(BASE + "/balance", HttpMethod.GET, new HttpEntity<>(h), Map.class);
    return ((Number) r.getBody().get("balance")).longValue();
  }

  @Test
  void rechargeTransferConfirmEndToEnd() {
    long a = newUser();
    long b = newUser();
    String k = UUID.randomUUID().toString();
    var r1 = post("/recharges", a, k, "{\"channel\":\"SIM\",\"amount\":10000}");
    var r2 = post("/recharges", a, k, "{\"channel\":\"SIM\",\"amount\":10000}");
    assertThat(r1.getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(r2.getBody().get("orderId")).isEqualTo(r1.getBody().get("orderId"));
    assertThat(balance(a)).isEqualTo(10000);

    String tk = UUID.randomUUID().toString();
    var t1 = post("/transfers", a, tk, "{\"toUserId\":" + b + ",\"amount\":2500}");
    var t2 = post("/transfers", a, tk, "{\"toUserId\":" + b + ",\"amount\":2500}");
    assertThat(t1.getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(t2.getBody().get("id")).isEqualTo(t1.getBody().get("id"));
    assertThat(balance(a)).isEqualTo(7500);

    var c =
        post(
            "/transfers/" + t1.getBody().get("id") + "/confirm",
            b,
            UUID.randomUUID().toString(),
            null);
    assertThat(c.getBody().get("status")).isEqualTo("COMPLETED");
    assertThat(balance(b)).isEqualTo(2500);

    var w =
        post(
            "/withdrawals",
            b,
            UUID.randomUUID().toString(),
            "{\"channel\":\"SIM\",\"amount\":2500}");
    assertThat(w.getBody().get("status")).isEqualTo("SUCCESS");
    assertThat(balance(b)).isZero();

    var over =
        post("/withdrawals", b, UUID.randomUUID().toString(), "{\"channel\":\"SIM\",\"amount\":1}");
    assertThat(over.getStatusCode()).isEqualTo(HttpStatus.UNPROCESSABLE_ENTITY);
    assertThat(over.getBody().get("code")).isEqualTo("INSUFFICIENT_BALANCE");
  }

  @Test
  void missingIdempotencyKeyRejected() {
    var r = post("/recharges", newUser(), null, "{\"channel\":\"SIM\",\"amount\":100}");
    assertThat(r.getStatusCode()).isEqualTo(HttpStatus.BAD_REQUEST);
  }

  @Test
  void invalidAmountsRejected() {
    long u = newUser();
    for (String amt : new String[] {"0", "-1", "9223372036854775808", "1.5", "\"abc\"", "null"}) {
      var r =
          post(
              "/recharges",
              u,
              UUID.randomUUID().toString(),
              "{\"channel\":\"SIM\",\"amount\":" + amt + "}");
      assertThat(r.getStatusCode()).as("amount=%s", amt).isEqualTo(HttpStatus.BAD_REQUEST);
    }
    assertThat(balance(u)).isZero();
  }

  @Test
  void sameKeyDifferentBodyConflicts() {
    long u = newUser();
    String k = UUID.randomUUID().toString();
    assertThat(post("/recharges", u, k, "{\"channel\":\"SIM\",\"amount\":100}").getStatusCode())
        .isEqualTo(HttpStatus.OK);
    var r = post("/recharges", u, k, "{\"channel\":\"SIM\",\"amount\":200}");
    assertThat(r.getStatusCode()).isEqualTo(HttpStatus.CONFLICT);
    assertThat(balance(u)).isEqualTo(100);
  }

  @Test
  void transferToSelfAndUnknownTransfer() {
    long u = newUser();
    var r =
        post(
            "/transfers", u, UUID.randomUUID().toString(), "{\"toUserId\":" + u + ",\"amount\":1}");
    assertThat(r.getStatusCode()).isEqualTo(HttpStatus.BAD_REQUEST);
    var n = post("/transfers/987654321/confirm", u, UUID.randomUUID().toString(), null);
    assertThat(n.getStatusCode()).isEqualTo(HttpStatus.NOT_FOUND);
  }
}
