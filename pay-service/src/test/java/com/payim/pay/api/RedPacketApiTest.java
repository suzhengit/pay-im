package com.payim.pay.api;

import static com.payim.pay.account.TestSupport.assertLedgerConsistent;
import static com.payim.pay.account.TestSupport.newUser;
import static com.payim.pay.account.TestSupport.runConcurrently;
import static org.assertj.core.api.Assertions.assertThat;

import com.payim.pay.account.FundingService;
import com.payim.pay.auth.TestTokens;
import com.payim.pay.redpacket.FakeMembershipSource;
import java.time.Instant;
import java.util.ArrayList;
import java.util.List;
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
import org.springframework.jdbc.core.JdbcTemplate;

/** 红包 HTTP 接口:鉴权、幂等、资格校验(SEC-04)、统一错误格式、并发。 */
@SpringBootTest(webEnvironment = SpringBootTest.WebEnvironment.RANDOM_PORT)
class RedPacketApiTest {
  private static final String BASE = "/api/pay/v1";

  @Autowired TestRestTemplate rest;
  @Autowired FundingService funding;
  @Autowired FakeMembershipSource membership;
  @Autowired JdbcTemplate jdbc;

  @SuppressWarnings("unchecked")
  private ResponseEntity<Map<String, Object>> call(
      HttpMethod m, String path, Long user, String key, String json) {
    HttpHeaders h = new HttpHeaders();
    h.setContentType(MediaType.APPLICATION_JSON);
    if (user != null) {
      h.setBearerAuth(TestTokens.userToken(user));
    }
    if (key != null) {
      h.set(ApiHeaders.IDEMPOTENCY_KEY, key);
    }
    return (ResponseEntity<Map<String, Object>>)
        (ResponseEntity<?>) rest.exchange(BASE + path, m, new HttpEntity<>(json, h), Map.class);
  }

  private ResponseEntity<Map<String, Object>> post(
      String path, Long user, String key, String json) {
    return call(HttpMethod.POST, path, user, key, json);
  }

  private ResponseEntity<Map<String, Object>> get(String path, Long user) {
    return call(HttpMethod.GET, path, user, null, null);
  }

  private long balance(long user) {
    return ((Number) get("/balance", user).getBody().get("balance")).longValue();
  }

  private long funded(long total) {
    long u = newUser();
    funding.recharge(u, UUID.randomUUID().toString(), "SIM", total);
    return u;
  }

  private static String body(String conv, String kind, long total, int count) {
    return "{\"conversationId\":\""
        + conv
        + "\",\"kind\":\""
        + kind
        + "\",\"totalAmount\":"
        + total
        + ",\"count\":"
        + count
        + "}";
  }

  private ResponseEntity<Map<String, Object>> create(
      long sender, String key, String conv, String kind, long total, int count) {
    return post("/red-packets", sender, key, body(conv, kind, total, count));
  }

  private ResponseEntity<Map<String, Object>> claim(long id, long user) {
    return post("/red-packets/" + id + "/claim", user, UUID.randomUUID().toString(), null);
  }

  private static long num(Map<String, Object> m, String k) {
    return ((Number) m.get(k)).longValue();
  }

  private long escrowBalance(long packetId) {
    return jdbc.queryForObject(
        "SELECT COALESCE(SUM(balance),0) FROM account WHERE owner_type='RP_ESCROW' AND owner_id=?",
        Long.class,
        packetId);
  }

  @Test
  void createClaimDetailAndRecordsEndToEnd() {
    long a = funded(10_000);
    long b = newUser();
    long c = newUser();
    String conv = membership.group(a, b, c);

    var created = create(a, "k1", conv, "FIXED", 3_000, 3);
    assertThat(created.getStatusCode()).isEqualTo(HttpStatus.OK);
    long id = num(created.getBody(), "id");
    assertThat(created.getBody()).containsEntry("status", "OPEN").containsEntry("kind", "FIXED");
    assertThat(num(created.getBody(), "senderId")).isEqualTo(a);
    assertThat(created.getBody().get("conversationId")).isEqualTo(conv);
    assertThat(balance(a)).isEqualTo(7_000);
    assertThat(escrowBalance(id)).isEqualTo(3_000);

    var r1 = claim(id, b);
    assertThat(r1.getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(num(r1.getBody(), "amount")).isEqualTo(1_000);
    assertThat(r1.getBody()).containsEntry("firstTime", true);
    assertThat(balance(b)).isEqualTo(1_000);

    var detail = get("/red-packets/" + id, b);
    assertThat(detail.getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(num(detail.getBody(), "remainingAmount")).isEqualTo(2_000);
    assertThat(num(detail.getBody(), "remainingCount")).isEqualTo(2);
    assertThat(num(detail.getBody(), "myAmount")).isEqualTo(1_000);
    assertThat(get("/red-packets/" + id, c).getBody().get("myAmount")).isNull();

    claim(id, c);
    var recs = get("/red-packets/" + id + "/claims", a);
    assertThat(recs.getStatusCode()).isEqualTo(HttpStatus.OK);
    @SuppressWarnings("unchecked")
    List<Map<String, Object>> items = (List<Map<String, Object>>) recs.getBody().get("claims");
    assertThat(items).extracting(m -> num(m, "userId")).containsExactly(b, c);
    assertThat(items.get(0).get("claimedAt")).isNotNull();

    // 发送者本人也是群成员,可以领自己发的群红包;领完后状态 FINISHED
    var self = claim(id, a);
    assertThat(self.getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(get("/red-packets/" + id, a).getBody()).containsEntry("status", "FINISHED");
    assertThat(escrowBalance(id)).isZero();
    assertThat(balance(a) + balance(b) + balance(c)).isEqualTo(10_000);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void everyEndpointRequiresAuthentication() {
    for (var req :
        List.of(
            Map.entry(HttpMethod.POST, "/red-packets"),
            Map.entry(HttpMethod.POST, "/red-packets/1/claim"),
            Map.entry(HttpMethod.GET, "/red-packets/1"),
            Map.entry(HttpMethod.GET, "/red-packets/1/claims"))) {
      var r = call(req.getKey(), req.getValue(), null, "k", "{}");
      assertThat(r.getStatusCode()).as(req.toString()).isEqualTo(HttpStatus.UNAUTHORIZED);
      assertThat(r.getBody()).containsEntry("code", "UNAUTHORIZED");
    }
  }

  @Test
  void postsRequireIdempotencyKeyAndSanitizeInput() {
    long a = funded(10_000);
    String conv = membership.group(a);
    assertThat(post("/red-packets", a, null, body(conv, "FIXED", 100, 1)).getStatusCode())
        .isEqualTo(HttpStatus.BAD_REQUEST);
    assertThat(post("/red-packets/1/claim", a, null, null).getStatusCode())
        .isEqualTo(HttpStatus.BAD_REQUEST);
    String longKey = "x".repeat(101);
    var tooLong = post("/red-packets", a, longKey, body(conv, "FIXED", 100, 1));
    assertThat(tooLong.getStatusCode()).isEqualTo(HttpStatus.BAD_REQUEST);
    assertThat(tooLong.getBody()).containsEntry("code", "INVALID_ARGUMENT");

    for (String bad :
        List.of(
            body(conv, "FIXED", -5, 1),
            body(conv, "FIXED", 0, 1),
            body(conv, "FIXED", 100, 0),
            body(conv, "FIXED", 100, 201),
            body(conv, "FIXED", 200_000_000L, 1), // 超过单笔上限
            body(conv, "WHATEVER", 100, 1),
            body("bad", "FIXED", 100, 1),
            "{\"conversationId\":\""
                + conv
                + "\",\"kind\":\"FIXED\",\"totalAmount\":\"100\",\"count\":1}",
            "{\"kind\":\"FIXED\",\"totalAmount\":100,\"count\":1}",
            "not json")) {
      var r = post("/red-packets", a, UUID.randomUUID().toString(), bad);
      assertThat(r.getStatusCode()).as(bad).isEqualTo(HttpStatus.BAD_REQUEST);
      assertThat(r.getBody()).containsEntry("code", "BAD_REQUEST");
    }
    // 普通红包不能整除:引擎拒绝,不静默把零头给某人
    var odd = create(a, UUID.randomUUID().toString(), conv, "FIXED", 100, 3);
    assertThat(odd.getStatusCode()).isEqualTo(HttpStatus.BAD_REQUEST);
    assertThat(odd.getBody()).containsEntry("code", "INVALID_ARGUMENT");
    assertThat(balance(a)).isEqualTo(10_000);
  }

  @Test
  void createIsIdempotentPerUserAndConflictsOnDifferentBody() {
    long a = funded(10_000);
    long other = funded(10_000);
    String conv = membership.group(a, other);
    var r1 = create(a, "same", conv, "FIXED", 1_000, 2);
    var r2 = create(a, "same", conv, "FIXED", 1_000, 2);
    assertThat(r2.getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(r2.getBody().get("id")).isEqualTo(r1.getBody().get("id"));
    assertThat(balance(a)).isEqualTo(9_000); // 只扣一次

    var diff = create(a, "same", conv, "FIXED", 2_000, 2);
    assertThat(diff.getStatusCode()).isEqualTo(HttpStatus.CONFLICT);
    assertThat(diff.getBody()).containsEntry("code", "IDEMPOTENCY_CONFLICT");
    assertThat(balance(a)).isEqualTo(9_000);

    // 别的用户用同一个键是另一笔,互不影响
    var o = create(other, "same", conv, "FIXED", 1_000, 2);
    assertThat(o.getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(o.getBody().get("id")).isNotEqualTo(r1.getBody().get("id"));
  }

  @Test
  void parallelCreateWithSameKeyDebitsOnce() throws Exception {
    long a = funded(10_000);
    String conv = membership.group(a);
    var rs =
        runConcurrently(12, () -> create(a, "dup", conv, "FIXED", 1_000, 2).getBody().get("id"));
    assertThat(rs).allMatch(x -> x instanceof Number);
    assertThat(rs.stream().distinct()).hasSize(1);
    assertThat(balance(a)).isEqualTo(9_000);
    assertThat(
            jdbc.queryForObject(
                "SELECT COUNT(*) FROM red_packet WHERE idem_key = ?",
                Integer.class,
                "u" + a + ":dup"))
        .isEqualTo(1);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void insufficientFundsReturns422AndLeavesNoTrace() {
    long a = funded(500);
    String conv = membership.group(a);
    var r = create(a, "poor", conv, "FIXED", 1_000, 1);
    assertThat(r.getStatusCode()).isEqualTo(HttpStatus.UNPROCESSABLE_ENTITY);
    assertThat(r.getBody()).containsEntry("code", "INSUFFICIENT_FUNDS");
    assertThat(balance(a)).isEqualTo(500);
    assertThat(
            jdbc.queryForObject(
                "SELECT COUNT(*) FROM red_packet WHERE sender_id = ?", Integer.class, a))
        .isZero();
    // 幂等键没有被占住:充值后同一个键可以重试成功
    funding.recharge(a, UUID.randomUUID().toString(), "SIM", 1_000);
    assertThat(create(a, "poor", conv, "FIXED", 1_000, 1).getStatusCode()).isEqualTo(HttpStatus.OK);
  }

  @Test
  void cannotCreateInConversationYouAreNotIn() {
    long a = funded(10_000);
    long member = newUser();
    String conv = membership.group(member);
    var r = create(a, "k", conv, "FIXED", 1_000, 1);
    assertThat(r.getStatusCode()).isEqualTo(HttpStatus.FORBIDDEN);
    assertThat(r.getBody()).containsEntry("code", "FORBIDDEN");
    assertThat(balance(a)).isEqualTo(10_000);
    // 不存在的会话与"不是成员"表现一致
    assertThat(create(a, "k2", "g:987654321", "FIXED", 1_000, 1).getStatusCode())
        .isEqualTo(HttpStatus.FORBIDDEN);
  }

  @Test
  void nonMemberCannotClaimAndDoesNotConsumeShares() {
    long a = funded(10_000);
    long m1 = newUser();
    long m2 = newUser();
    long outsider = newUser();
    String conv = membership.group(a, m1, m2);
    long id = num(create(a, "k", conv, "FIXED", 200, 2).getBody(), "id");

    for (int i = 0; i < 5; i++) {
      var r = claim(id, outsider);
      assertThat(r.getStatusCode()).isEqualTo(HttpStatus.FORBIDDEN);
      assertThat(r.getBody()).containsEntry("code", "FORBIDDEN");
    }
    assertThat(balance(outsider)).isZero();
    assertThat(claim(id, m1).getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(claim(id, m2).getStatusCode()).isEqualTo(HttpStatus.OK); // 份额没被外人消耗
    assertThat(get("/red-packets/" + id, outsider).getStatusCode()).isEqualTo(HttpStatus.NOT_FOUND);
    assertThat(get("/red-packets/" + id + "/claims", outsider).getStatusCode())
        .isEqualTo(HttpStatus.NOT_FOUND);
    // 不存在的红包与无权查看同样是 404,领取同样是 403:不泄露哪些 id 存在
    assertThat(get("/red-packets/999999999", outsider).getStatusCode())
        .isEqualTo(HttpStatus.NOT_FOUND);
    assertThat(claim(999_999_999L, outsider).getStatusCode()).isEqualTo(HttpStatus.FORBIDDEN);
  }

  @Test
  void memberWhoLeftTheGroupCanNoLongerClaim() {
    long a = funded(10_000);
    long m = newUser();
    String conv = membership.group(a, m);
    long id = num(create(a, "k", conv, "FIXED", 200, 2).getBody(), "id");
    membership.remove(conv, m);
    assertThat(claim(id, m).getStatusCode()).isEqualTo(HttpStatus.FORBIDDEN);
    assertThat(get("/red-packets/" + id, m).getStatusCode()).isEqualTo(HttpStatus.NOT_FOUND);
  }

  @Test
  void directRedPacketCanOnlyBeClaimedByTheOtherSide() {
    long a = funded(10_000);
    long b = newUser();
    long stranger = newUser();
    String conv = membership.direct(a, b);

    // 单聊只能发 1 份
    assertThat(create(a, "multi", conv, "FIXED", 200, 2).getStatusCode())
        .isEqualTo(HttpStatus.BAD_REQUEST);
    long id = num(create(a, "one", conv, "RANDOM", 500, 1).getBody(), "id");

    assertThat(claim(id, a).getStatusCode()).isEqualTo(HttpStatus.FORBIDDEN); // 发送者不能领自己的
    assertThat(claim(id, stranger).getStatusCode()).isEqualTo(HttpStatus.FORBIDDEN);
    assertThat(get("/red-packets/" + id, a).getStatusCode()).isEqualTo(HttpStatus.OK); // 发送者可看
    assertThat(get("/red-packets/" + id, stranger).getStatusCode()).isEqualTo(HttpStatus.NOT_FOUND);

    var r = claim(id, b);
    assertThat(r.getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(num(r.getBody(), "amount")).isEqualTo(500);
    assertThat(balance(a)).isEqualTo(9_500);
    assertThat(balance(b)).isEqualTo(500);
  }

  @Test
  void duplicateClaimReturnsFirstAmountAndCreditsOnce() {
    long a = funded(10_000);
    long b = newUser();
    String conv = membership.group(a, b);
    long id = num(create(a, "k", conv, "RANDOM", 1_000, 5).getBody(), "id");
    var first = claim(id, b);
    var again = claim(id, b);
    assertThat(again.getStatusCode()).isEqualTo(HttpStatus.OK);
    assertThat(again.getBody()).containsEntry("firstTime", false);
    assertThat(num(again.getBody(), "amount")).isEqualTo(num(first.getBody(), "amount"));
    assertThat(balance(b)).isEqualTo(num(first.getBody(), "amount"));
    assertThat(
            jdbc.queryForObject(
                "SELECT COUNT(*) FROM red_packet_slot WHERE red_packet_id = ? AND claimer_id = ?",
                Integer.class,
                id,
                b))
        .isEqualTo(1);
  }

  @Test
  void finishedPacketAnswers409EmptyAndExpiredAnswers409NotClaimable() {
    long a = funded(10_000);
    long b = newUser();
    long c = newUser();
    String conv = membership.group(a, b, c);
    long id = num(create(a, "k", conv, "FIXED", 100, 1).getBody(), "id");
    assertThat(claim(id, b).getStatusCode()).isEqualTo(HttpStatus.OK);
    var late = claim(id, c);
    assertThat(late.getStatusCode()).isEqualTo(HttpStatus.CONFLICT);
    assertThat(late.getBody()).containsEntry("code", "EMPTY");

    long id2 = num(create(a, "k2", conv, "FIXED", 100, 1).getBody(), "id");
    jdbc.update(
        "UPDATE red_packet SET expire_at = ? WHERE id = ?",
        java.time.OffsetDateTime.ofInstant(Instant.now().minusSeconds(5), java.time.ZoneOffset.UTC),
        id2);
    var expired = claim(id2, b);
    assertThat(expired.getStatusCode()).isEqualTo(HttpStatus.CONFLICT);
    assertThat(expired.getBody()).containsEntry("code", "NOT_CLAIMABLE");
    assertThat(balance(b)).isEqualTo(100); // 只有第一个红包到账
  }

  @Test
  void membershipOutageFailsClosedWith503AndDoesNotConsumeShares() {
    long a = funded(10_000);
    long b = newUser();
    String conv = membership.group(a, b);
    long id = num(create(a, "k", conv, "FIXED", 100, 1).getBody(), "id");
    membership.down = true;
    try {
      var r = claim(id, b);
      assertThat(r.getStatusCode()).isEqualTo(HttpStatus.SERVICE_UNAVAILABLE);
      assertThat(r.getBody()).containsEntry("code", "UPSTREAM_UNAVAILABLE");
      assertThat(create(a, "k2", conv, "FIXED", 100, 1).getStatusCode())
          .isEqualTo(HttpStatus.SERVICE_UNAVAILABLE);
    } finally {
      membership.down = false;
    }
    assertThat(balance(b)).isZero();
    assertThat(claim(id, b).getStatusCode()).isEqualTo(HttpStatus.OK); // 恢复后份额还在
  }

  @Test
  void sameUserHammeringClaimIsPaidOnce() throws Exception {
    long a = funded(10_000);
    long b = newUser();
    String conv = membership.group(a, b);
    long id = num(create(a, "k", conv, "RANDOM", 1_000, 10).getBody(), "id");
    var rs = runConcurrently(20, () -> claim(id, b));
    long amount = -1;
    for (Object o : rs) {
      @SuppressWarnings("unchecked")
      var r = (ResponseEntity<Map<String, Object>>) o;
      assertThat(r.getStatusCode()).isEqualTo(HttpStatus.OK);
      long x = num(r.getBody(), "amount");
      assertThat(amount == -1 || amount == x).isTrue();
      amount = x;
    }
    assertThat(balance(b)).isEqualTo(amount);
    assertThat(get("/red-packets/" + id, b).getBody()).containsEntry("remainingCount", 9);
    assertLedgerConsistent(jdbc);
  }

  @Test
  void manyUsersRaceForFewSharesOverHttpNeverOverIssue() throws Exception {
    long sender = funded(100_000);
    int users = 60;
    int shares = 10;
    List<Long> group = new ArrayList<>();
    for (int i = 0; i < users; i++) {
      group.add(newUser());
    }
    List<Long> members = new ArrayList<>(group);
    members.add(sender);
    String conv = membership.group(members.toArray(Long[]::new));
    long id = num(create(sender, "race", conv, "RANDOM", 10_000, shares).getBody(), "id");

    java.util.concurrent.atomic.AtomicInteger idx = new java.util.concurrent.atomic.AtomicInteger();
    var rs = runConcurrently(users, () -> claim(id, group.get(idx.getAndIncrement())));
    int ok = 0;
    int empty = 0;
    long paid = 0;
    for (Object o : rs) {
      @SuppressWarnings("unchecked")
      var r = (ResponseEntity<Map<String, Object>>) o;
      if (r.getStatusCode() == HttpStatus.OK) {
        ok++;
        paid += num(r.getBody(), "amount");
      } else {
        assertThat(r.getStatusCode()).isEqualTo(HttpStatus.CONFLICT);
        assertThat(r.getBody()).containsEntry("code", "EMPTY");
        empty++;
      }
    }
    assertThat(ok).isEqualTo(shares);
    assertThat(empty).isEqualTo(users - shares);
    assertThat(paid).isEqualTo(10_000);
    assertThat(escrowBalance(id)).isZero();
    long credited = 0;
    for (long u : group) {
      long bal = balance(u);
      assertThat(bal).isGreaterThanOrEqualTo(0);
      credited += bal;
    }
    assertThat(credited).isEqualTo(10_000);
    assertThat(
            jdbc.queryForObject(
                "SELECT COUNT(*) FROM red_packet_slot WHERE red_packet_id = ? AND claimer_id IS NOT NULL",
                Integer.class,
                id))
        .isEqualTo(shares);
    assertThat(get("/red-packets/" + id, sender).getBody()).containsEntry("status", "FINISHED");
    assertLedgerConsistent(jdbc);
  }
}
