package com.payim.pay.api;

import static com.payim.pay.account.TestSupport.assertLedgerConsistent;
import static com.payim.pay.account.TestSupport.newUser;
import static org.assertj.core.api.Assertions.assertThat;

import com.payim.pay.account.FundingService;
import com.payim.pay.auth.TestTokens;
import com.payim.pay.redpacket.FakeMembershipSource;
import com.payim.pay.transfer.TransferService;
import com.payim.pay.transfer.TransferStatus;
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
import org.springframework.jdbc.core.JdbcTemplate;

/** 回归:过期转账过去没有任何调用方会退回;现在有定时任务和 /internal/v1/expire/run 手动触发。 */
@SpringBootTest(webEnvironment = SpringBootTest.WebEnvironment.RANDOM_PORT)
class ExpiryApiTest {
  @Autowired TestRestTemplate rest;
  @Autowired FundingService funding;
  @Autowired TransferService transfers;
  @Autowired FakeMembershipSource membership;
  @Autowired JdbcTemplate jdbc;

  private ResponseEntityHolder runExpire(String key) {
    HttpHeaders h = new HttpHeaders();
    if (key != null) {
      h.set("X-Internal-Key", key);
    }
    var r =
        rest.exchange(
            "/internal/v1/expire/run", HttpMethod.POST, new HttpEntity<>(null, h), Map.class);
    return new ResponseEntityHolder(r.getStatusCode(), r.getBody());
  }

  record ResponseEntityHolder(HttpStatus status, Map<?, ?> body) {
    ResponseEntityHolder(org.springframework.http.HttpStatusCode s, Map<?, ?> b) {
      this(HttpStatus.valueOf(s.value()), b);
    }
  }

  @Test
  void manualTriggerRefundsExpiredTransferAndRedPacketAndNeedsInternalKey() {
    long a = newUser();
    long b = newUser();
    funding.recharge(a, UUID.randomUUID().toString(), "SIM", 10_000);
    var t = transfers.create(a, b, UUID.randomUUID().toString(), 3_000);
    jdbc.update(
        "UPDATE transfer SET expire_at = CURRENT_TIMESTAMP - INTERVAL '1' HOUR WHERE id = ?",
        t.id());

    String conv = membership.group(a, b);
    HttpHeaders h = new HttpHeaders();
    h.setContentType(MediaType.APPLICATION_JSON);
    h.setBearerAuth(TestTokens.userToken(a));
    h.set(ApiHeaders.IDEMPOTENCY_KEY, UUID.randomUUID().toString());
    var created =
        rest.exchange(
            "/api/pay/v1/red-packets",
            HttpMethod.POST,
            new HttpEntity<>(
                "{\"conversationId\":\""
                    + conv
                    + "\",\"kind\":\"FIXED\",\"totalAmount\":2000,\"count\":2}",
                h),
            Map.class);
    long rpId = ((Number) created.getBody().get("id")).longValue();
    jdbc.update(
        "UPDATE red_packet SET expire_at = CURRENT_TIMESTAMP - INTERVAL '1' HOUR WHERE id = ?",
        rpId);

    assertThat(runExpire(null).status()).isEqualTo(HttpStatus.FORBIDDEN);
    assertThat(runExpire("wrong-key-wrong-key").status()).isEqualTo(HttpStatus.FORBIDDEN);
    var ok = runExpire(TestTokens.INTERNAL_KEY);
    assertThat(ok.status()).isEqualTo(HttpStatus.OK);
    assertThat(((Number) ok.body().get("transfersRefunded")).intValue()).isGreaterThanOrEqualTo(1);
    assertThat(((Number) ok.body().get("redPacketsExpired")).intValue()).isGreaterThanOrEqualTo(1);

    assertThat(transfers.get(t.id()).status()).isEqualTo(TransferStatus.REFUNDED);
    assertThat(
            jdbc.queryForObject("SELECT status FROM red_packet WHERE id = ?", String.class, rpId))
        .isEqualTo("EXPIRED");
    assertThat(
            jdbc.queryForObject(
                "SELECT balance FROM account WHERE owner_type='USER' AND owner_id=?",
                Long.class,
                a))
        .isEqualTo(10_000);
    // 再次触发幂等:不重复退款
    runExpire(TestTokens.INTERNAL_KEY);
    assertLedgerConsistent(jdbc);
  }
}
