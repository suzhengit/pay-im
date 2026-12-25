package com.payim.pay.binding;

import static com.payim.pay.account.TestSupport.newUser;
import static com.payim.pay.account.TestSupport.runConcurrently;
import static org.assertj.core.api.Assertions.assertThat;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.databind.node.ObjectNode;
import com.payim.pay.account.FundingService;
import com.payim.pay.api.ApiHeaders;
import com.payim.pay.auth.TestTokens;
import com.payim.pay.redpacket.FakeMembershipSource;
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.atomic.AtomicLong;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.web.client.TestRestTemplate;
import org.springframework.http.HttpEntity;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpMethod;
import org.springframework.http.MediaType;
import org.springframework.http.ResponseEntity;
import org.springframework.jdbc.core.JdbcTemplate;

/**
 * 契约测试:真实 HTTP 服务(RANDOM_PORT)上的 {@code POST /internal/v1/orders/{no}/bind}。 请求/响应的期望值直接取自
 * docs/internal-api.md 里 {@code <!-- example:NAME -->} 标记的 JSON 示例,文档与实现不一致时测试失败。
 */
@SpringBootTest(webEnvironment = SpringBootTest.WebEnvironment.RANDOM_PORT)
class OrderBindingContractTest {
  private static final ObjectMapper JSON = new ObjectMapper();
  private static final AtomicLong MSG_SEQ = new AtomicLong(7_000_000_000_000_000_000L);

  @Autowired TestRestTemplate rest;
  @Autowired FundingService funding;
  @Autowired FakeMembershipSource membership;
  @Autowired JdbcTemplate jdbc;

  // ---------------------------------------------------------------- 文档示例

  private static JsonNode docExample(String name) {
    try {
      String doc =
          Files.readString(
              Path.of(System.getProperty("user.dir"), "..", "docs", "internal-api.md"));
      String marker = "<!-- example:" + name + " -->";
      int at = doc.indexOf(marker);
      assertThat(at).as("example %s in docs", name).isNotNegative();
      int start = doc.indexOf("```json\n", at) + "```json\n".length();
      int end = doc.indexOf("```", start);
      return JSON.readTree(doc.substring(start, end));
    } catch (IOException e) {
      throw new IllegalStateException(e);
    }
  }

  private static ObjectNode redPacketRequest(long sender, String conv, long packetId, long msgId) {
    ObjectNode n = ((ObjectNode) docExample("bind-request-red-packet")).deepCopy();
    n.put("sender_uid", sender).put("conv_id", conv).put("biz_id", String.valueOf(packetId));
    n.put("msg_id", msgId);
    return n;
  }

  private static ObjectNode transferRequest(long sender, long to, long transferId, long msgId) {
    ObjectNode n = ((ObjectNode) docExample("bind-request-transfer")).deepCopy();
    n.put("sender_uid", sender)
        .put("to_uid", to)
        .put("conv_id", "s:" + Math.min(sender, to) + ":" + Math.max(sender, to))
        .put("biz_id", String.valueOf(transferId))
        .put("msg_id", msgId);
    return n;
  }

  private static long msgId() {
    return MSG_SEQ.incrementAndGet();
  }

  // ---------------------------------------------------------------- HTTP

  private ResponseEntity<String> raw(HttpMethod m, String path, HttpHeaders h, String body) {
    h.setContentType(MediaType.APPLICATION_JSON);
    return rest.exchange(path, m, new HttpEntity<>(body, h), String.class);
  }

  private ResponseEntity<String> bind(String orderNo, JsonNode body) {
    HttpHeaders h = new HttpHeaders();
    h.set("X-Internal-Key", TestTokens.INTERNAL_KEY);
    return raw(HttpMethod.POST, "/internal/v1/orders/" + orderNo + "/bind", h, body.toString());
  }

  private ResponseEntity<String> userCall(
      HttpMethod m, String path, long user, String key, String body) {
    HttpHeaders h = new HttpHeaders();
    h.setBearerAuth(TestTokens.userToken(user));
    h.set(ApiHeaders.IDEMPOTENCY_KEY, key);
    return raw(m, "/api/pay/v1" + path, h, body);
  }

  private static JsonNode json(ResponseEntity<String> r) {
    try {
      return JSON.readTree(r.getBody());
    } catch (IOException e) {
      throw new IllegalStateException(r.getBody(), e);
    }
  }

  private static Set<String> fields(JsonNode n) {
    Set<String> s = new java.util.TreeSet<>();
    n.fieldNames().forEachRemaining(s::add);
    return s;
  }

  // ---------------------------------------------------------------- 夹具

  private record Packet(long sender, String conv, long id) {
    String order() {
      return "RP" + id;
    }
  }

  /** 与文档示例一致的红包:RANDOM,5 个,1000 分。 */
  private Packet packet() {
    long sender = newUser();
    funding.recharge(sender, UUID.randomUUID().toString(), "SIM", 100_000);
    String conv = membership.group(sender, newUser(), newUser());
    return packetIn(sender, conv, "RANDOM", 1000, 5);
  }

  private Packet packetIn(long sender, String conv, String kind, long total, int count) {
    var r =
        userCall(
            HttpMethod.POST,
            "/red-packets",
            sender,
            UUID.randomUUID().toString(),
            "{\"conversationId\":\"%s\",\"kind\":\"%s\",\"totalAmount\":%d,\"count\":%d}"
                .formatted(conv, kind, total, count));
    assertThat(r.getStatusCode().value()).as(r.getBody()).isEqualTo(200);
    JsonNode b = json(r);
    assertThat(b.get("payOrderNo").asText()).isEqualTo("RP" + b.get("id").asLong());
    return new Packet(sender, conv, b.get("id").asLong());
  }

  private record Tr(long from, long to, long id) {
    String order() {
      return "TF" + id;
    }
  }

  /** 与文档示例一致的转账:500 分。 */
  private Tr transfer() {
    long from = newUser();
    long to = newUser();
    funding.recharge(from, UUID.randomUUID().toString(), "SIM", 100_000);
    var r =
        userCall(
            HttpMethod.POST,
            "/transfers",
            from,
            UUID.randomUUID().toString(),
            "{\"toUserId\":%d,\"amount\":500}".formatted(to));
    assertThat(r.getStatusCode().value()).as(r.getBody()).isEqualTo(200);
    JsonNode b = json(r);
    assertThat(b.get("payOrderNo").asText()).isEqualTo("TF" + b.get("id").asLong());
    return new Tr(from, to, b.get("id").asLong());
  }

  private void assertError(ResponseEntity<String> r, int status, String code) {
    assertThat(r.getStatusCode().value()).as(r.getBody()).isEqualTo(status);
    JsonNode b = json(r);
    assertThat(fields(b)).isEqualTo(fields(docExample("bind-error-mismatch")));
    assertThat(b.get("code").asText()).isEqualTo(code);
    assertThat(b.get("message").asText()).isNotBlank();
  }

  private int bindingRows(String order) {
    return jdbc.queryForObject(
        "SELECT COUNT(*) FROM pay_order_binding WHERE order_no = ?", Integer.class, order);
  }

  // ---------------------------------------------------------------- 测试

  @Test
  void redPacketBindResponseMatchesDocExample() {
    Packet p = packet();
    long m = msgId();
    var r = bind(p.order(), redPacketRequest(p.sender(), p.conv(), p.id(), m));
    assertThat(r.getStatusCode().value()).as(r.getBody()).isEqualTo(200);

    ObjectNode expected = ((ObjectNode) docExample("bind-response-red-packet")).deepCopy();
    expected.put("order_no", p.order()).put("biz_id", String.valueOf(p.id())).put("msg_id", m);
    assertThat(json(r)).isEqualTo(expected);
    assertThat(fields(json(r)))
        .containsExactly("biz_id", "msg_id", "msg_type", "order_no", "status");
    assertThat(bindingRows(p.order())).isEqualTo(1);
  }

  @Test
  void transferBindsWithSameResponseShape() {
    Tr t = transfer();
    long m = msgId();
    var r = bind(t.order(), transferRequest(t.from(), t.to(), t.id(), m));
    assertThat(r.getStatusCode().value()).as(r.getBody()).isEqualTo(200);
    JsonNode b = json(r);
    assertThat(fields(b)).isEqualTo(fields(docExample("bind-response-red-packet")));
    assertThat(b.get("msg_type").asText()).isEqualTo("TRANSFER");
    assertThat(b.get("order_no").asText()).isEqualTo(t.order());
    assertThat(b.get("biz_id").asText()).isEqualTo(String.valueOf(t.id()));
    assertThat(b.get("msg_id").asLong()).isEqualTo(m);
    assertThat(b.get("status").asText()).isEqualTo("BOUND");
  }

  @Test
  void repeatWithSameMsgIdIsIdempotentEvenAfterOrderIsFinished() {
    long sender = newUser();
    funding.recharge(sender, UUID.randomUUID().toString(), "SIM", 10_000);
    long claimer = newUser();
    String conv = membership.group(sender, claimer);
    Packet p = packetIn(sender, conv, "FIXED", 100, 1);
    long m = msgId();
    ObjectNode req = redPacketRequest(sender, conv, p.id(), m);
    req.put("kind", "FIXED").put("total_count", 1).put("total_amount_cent", 100);

    assertThat(json(bind(p.order(), req)).get("status").asText()).isEqualTo("BOUND");
    // 红包被领完(FINISHED)后,同一 msg_id 的重试仍成功。
    var c = userCall(HttpMethod.POST, "/red-packets/" + p.id() + "/claim", claimer, "k1", null);
    assertThat(c.getStatusCode().value()).as(c.getBody()).isEqualTo(200);
    var again = bind(p.order(), req);
    assertThat(again.getStatusCode().value()).isEqualTo(200);
    assertThat(json(again).get("status").asText()).isEqualTo("ALREADY_BOUND");
    assertThat(json(again).get("msg_id").asLong()).isEqualTo(m);
    assertThat(bindingRows(p.order())).isEqualTo(1);
    // 换一个 msg_id:409,即使订单已不可用也是"已绑定"优先。
    assertError(bind(p.order(), req.deepCopy().put("msg_id", msgId())), 409, "PAY_ORDER_INVALID");
  }

  @Test
  void boundOrderRejectsOtherMsgIdAndMsgIdCannotBindTwoOrders() {
    Packet p1 = packet();
    Packet p2 = packet();
    long m = msgId();
    assertThat(
            bind(p1.order(), redPacketRequest(p1.sender(), p1.conv(), p1.id(), m))
                .getStatusCode()
                .value())
        .isEqualTo(200);
    assertError(
        bind(p1.order(), redPacketRequest(p1.sender(), p1.conv(), p1.id(), msgId())),
        409,
        "PAY_ORDER_INVALID");
    // 同一 msg_id 绑另一个订单:409,且不留下记录。
    assertError(
        bind(p2.order(), redPacketRequest(p2.sender(), p2.conv(), p2.id(), m)),
        409,
        "PAY_ORDER_INVALID");
    assertThat(bindingRows(p2.order())).isZero();
  }

  @Test
  void someoneElsesOrderLooksLikeNonexistent() {
    Packet p = packet();
    long thief = newUser();
    var stolen = bind(p.order(), redPacketRequest(thief, p.conv(), p.id(), msgId()));
    assertError(stolen, 404, "PAY_ORDER_INVALID");
    var missing = bind("RP999999999", redPacketRequest(thief, p.conv(), 999999999L, msgId()));
    assertError(missing, 404, "PAY_ORDER_INVALID");
    assertThat(json(stolen).get("message")).isEqualTo(json(missing).get("message"));
    assertThat(bindingRows(p.order())).isZero();

    Tr t = transfer();
    assertError(
        bind(t.order(), transferRequest(thief, t.to(), t.id(), msgId())), 404, "PAY_ORDER_INVALID");
    // 收款人也不是创建人。
    assertError(
        bind(t.order(), transferRequest(t.to(), t.to(), t.id(), msgId())),
        404,
        "PAY_ORDER_INVALID");
  }

  @Test
  void malformedOrderNumbersAreNotFound() {
    Packet p = packet();
    for (String no : new String[] {"RP0", "RP012", "XX1", "rp1", "RP1a", "TF", "42"}) {
      assertError(
          bind(no, redPacketRequest(p.sender(), p.conv(), p.id(), msgId())),
          404,
          "PAY_ORDER_INVALID");
    }
  }

  @Test
  void redPacketContentMismatchIs422() {
    Packet p = packet();
    long s = p.sender();
    List<ObjectNode> bad = new ArrayList<>();
    ObjectNode base = redPacketRequest(s, p.conv(), p.id(), 1);
    bad.add(base.deepCopy().put("total_amount_cent", 999));
    bad.add(base.deepCopy().put("total_count", 4));
    bad.add(base.deepCopy().put("kind", "FIXED"));
    bad.add(base.deepCopy().put("kind", "EXCLUSIVE"));
    bad.add(base.deepCopy().put("kind", "LUCKY"));
    bad.add(base.deepCopy().put("kind", "NORMAL"));
    bad.add(base.deepCopy().put("kind", ""));
    bad.add(base.deepCopy().put("to_uid", 5));
    bad.add(base.deepCopy().put("conv_id", "g:99999"));
    bad.add(base.deepCopy().put("biz_id", String.valueOf(p.id() + 1)));
    bad.add(base.deepCopy().put("currency", "USD"));
    bad.add(base.deepCopy().put("msg_type", "TRANSFER"));
    ObjectNode noKind = base.deepCopy();
    noKind.remove("kind");
    bad.add(noKind);
    for (ObjectNode b : bad) {
      b.put("msg_id", msgId());
      var r = bind(p.order(), b);
      assertError(r, 422, "PAY_ORDER_MISMATCH");
    }
    assertThat(bindingRows(p.order())).isZero();

    // 订单号是转账、消息是红包:类型不一致。
    Tr t = transfer();
    ObjectNode asRp = redPacketRequest(t.from(), "g:1", t.id(), msgId());
    assertError(bind(t.order(), asRp), 422, "PAY_ORDER_MISMATCH");
    // 空币种和 CNY 都被接受。
    ObjectNode noCur = base.deepCopy().put("msg_id", msgId());
    noCur.remove("currency");
    assertThat(bind(p.order(), noCur).getStatusCode().value()).isEqualTo(200);
  }

  @Test
  void transferContentMismatchIs422() {
    Tr t = transfer();
    ObjectNode base = transferRequest(t.from(), t.to(), t.id(), 1);
    List<ObjectNode> bad = new ArrayList<>();
    bad.add(base.deepCopy().put("total_amount_cent", 501));
    bad.add(base.deepCopy().put("total_count", 2));
    bad.add(base.deepCopy().put("to_uid", t.to() + 1));
    bad.add(base.deepCopy().put("to_uid", 0));
    bad.add(base.deepCopy().put("conv_id", "g:5"));
    bad.add(base.deepCopy().put("conv_id", "s:" + t.from() + ":" + (t.to() + 1)));
    bad.add(base.deepCopy().put("kind", "FIXED"));
    bad.add(base.deepCopy().put("msg_type", "RED_PACKET"));
    for (ObjectNode b : bad) {
      b.put("msg_id", msgId());
      assertError(bind(t.order(), b), 422, "PAY_ORDER_MISMATCH");
    }
    assertThat(bindingRows(t.order())).isZero();
  }

  @Test
  void unusableStatesAreConflicts() {
    // 红包已过期
    Packet p = packet();
    jdbc.update(
        "UPDATE red_packet SET expire_at = CURRENT_TIMESTAMP - INTERVAL '1' MINUTE WHERE id = ?",
        p.id());
    assertError(
        bind(p.order(), redPacketRequest(p.sender(), p.conv(), p.id(), msgId())),
        409,
        "PAY_ORDER_INVALID");
    // 红包已被领完
    long sender = newUser();
    funding.recharge(sender, UUID.randomUUID().toString(), "SIM", 10_000);
    long claimer = newUser();
    String conv = membership.group(sender, claimer);
    Packet done = packetIn(sender, conv, "FIXED", 100, 1);
    userCall(HttpMethod.POST, "/red-packets/" + done.id() + "/claim", claimer, "k", null);
    ObjectNode req = redPacketRequest(sender, conv, done.id(), msgId());
    req.put("kind", "FIXED").put("total_count", 1).put("total_amount_cent", 100);
    assertError(bind(done.order(), req), 409, "PAY_ORDER_INVALID");
    assertThat(bindingRows(done.order())).isZero();

    // 转账已确认(COMPLETED)
    Tr t = transfer();
    var c = userCall(HttpMethod.POST, "/transfers/" + t.id() + "/confirm", t.to(), "c1", null);
    assertThat(c.getStatusCode().value()).as(c.getBody()).isEqualTo(200);
    assertError(
        bind(t.order(), transferRequest(t.from(), t.to(), t.id(), msgId())),
        409,
        "PAY_ORDER_INVALID");
    // 转账已退回(REFUNDED)
    Tr t2 = transfer();
    var rf =
        userCall(
            HttpMethod.POST,
            "/transfers/" + t2.id() + "/refund",
            t2.to(),
            "r1",
            "{\"reason\":\"REJECTED\"}");
    assertThat(rf.getStatusCode().value()).as(rf.getBody()).isEqualTo(200);
    assertError(
        bind(t2.order(), transferRequest(t2.from(), t2.to(), t2.id(), msgId())),
        409,
        "PAY_ORDER_INVALID");
  }

  @Test
  void internalKeyIsRequired() {
    Packet p = packet();
    String body = redPacketRequest(p.sender(), p.conv(), p.id(), msgId()).toString();
    String path = "/internal/v1/orders/" + p.order() + "/bind";
    HttpHeaders none = new HttpHeaders();
    assertThat(raw(HttpMethod.POST, path, none, body).getStatusCode().value()).isEqualTo(403);
    HttpHeaders wrong = new HttpHeaders();
    wrong.set("X-Internal-Key", TestTokens.INTERNAL_KEY.replace('t', 'T'));
    assertThat(raw(HttpMethod.POST, path, wrong, body).getStatusCode().value()).isEqualTo(403);
    HttpHeaders jwt = new HttpHeaders();
    jwt.setBearerAuth(TestTokens.userToken(p.sender()));
    assertThat(raw(HttpMethod.POST, path, jwt, body).getStatusCode().value()).isEqualTo(403);
    assertThat(bindingRows(p.order())).isZero();
  }

  @Test
  void invalidBodyIs400() {
    Packet p = packet();
    ObjectNode b = redPacketRequest(p.sender(), p.conv(), p.id(), msgId());
    ObjectNode noSender = b.deepCopy();
    noSender.remove("sender_uid");
    assertError(bind(p.order(), noSender), 400, "BAD_REQUEST");
    assertError(bind(p.order(), b.deepCopy().put("msg_id", 0)), 400, "BAD_REQUEST");
    assertError(bind(p.order(), b.deepCopy().put("msg_type", "TEXT")), 400, "BAD_REQUEST");
    assertError(bind(p.order(), b.deepCopy().put("total_amount_cent", "1000")), 400, "BAD_REQUEST");
    assertError(bind(p.order(), b.deepCopy().put("conv_id", "../x")), 400, "BAD_REQUEST");
  }

  @Test
  void concurrentBindsOfOneOrderYieldExactlyOneBinding() throws Exception {
    Packet p = packet();
    // 不同 msg_id 抢同一订单:恰好一个成功。
    List<Object> rs =
        runConcurrently(
            16,
            () ->
                bind(p.order(), redPacketRequest(p.sender(), p.conv(), p.id(), msgId()))
                    .getStatusCode()
                    .value());
    assertThat(rs.stream().filter(o -> (int) o == 200).count()).isEqualTo(1);
    assertThat(rs.stream().filter(o -> (int) o == 409).count()).isEqualTo(15);
    assertThat(bindingRows(p.order())).isEqualTo(1);

    // 同一 msg_id 并发重复:全部 200,恰好一个 BOUND。
    Packet q = packet();
    long m = msgId();
    List<Object> same =
        runConcurrently(
            16,
            () ->
                json(bind(q.order(), redPacketRequest(q.sender(), q.conv(), q.id(), m)))
                    .get("status")
                    .asText());
    assertThat(same.stream().filter("BOUND"::equals).count()).isEqualTo(1);
    assertThat(same.stream().filter("ALREADY_BOUND"::equals).count()).isEqualTo(15);
    assertThat(bindingRows(q.order())).isEqualTo(1);
  }
}
