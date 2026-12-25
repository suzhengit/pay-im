package com.payim.pay.redpacket;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import com.payim.pay.redpacket.MembershipSource.ConversationType;
import com.payim.pay.redpacket.MembershipSource.MembershipUnavailableException;
import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;

/** HttpMembershipSource 对 docs/internal-api.md 契约的遵守:请求头、404、各类故障一律 fail closed。 */
class HttpMembershipSourceTest {
  HttpServer server;
  final AtomicReference<String> path = new AtomicReference<>();
  final AtomicReference<String> key = new AtomicReference<>();
  volatile int status = 200;
  volatile String body = "";
  volatile long delayMs = 0;
  HttpMembershipSource src;

  @BeforeEach
  void start() throws IOException {
    server = HttpServer.create(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0);
    server.createContext(
        "/",
        ex -> {
          path.set(ex.getRequestURI().getPath());
          key.set(ex.getRequestHeaders().getFirst("X-Internal-Key"));
          try {
            Thread.sleep(delayMs);
          } catch (InterruptedException ignored) {
          }
          byte[] b = body.getBytes(StandardCharsets.UTF_8);
          ex.getResponseHeaders().add("Content-Type", "application/json");
          ex.sendResponseHeaders(status, b.length == 0 ? -1 : b.length);
          if (b.length > 0) {
            ex.getResponseBody().write(b);
          }
          ex.close();
        });
    server.start();
    src =
        new HttpMembershipSource(
            "http://127.0.0.1:" + server.getAddress().getPort() + "/",
            "secret-key-123456",
            Duration.ofMillis(500));
  }

  @AfterEach
  void stop() {
    server.stop(0);
  }

  @Test
  void parsesMembersAndSendsInternalKey() {
    body = "{\"conv_id\":\"g:42\",\"type\":\"group\",\"members\":[1,2,3]}";
    var c = src.members("g:42").orElseThrow();
    assertThat(path.get()).isEqualTo("/internal/v1/conversations/g:42/members");
    assertThat(key.get()).isEqualTo("secret-key-123456");
    assertThat(c.type()).isEqualTo(ConversationType.GROUP);
    assertThat(c.members()).containsExactlyInAnyOrder(1L, 2L, 3L);
    assertThat(c.isMember(2)).isTrue();
    assertThat(c.isMember(9)).isFalse();
  }

  @Test
  void notFoundMeansConversationDoesNotExist() {
    status = 404;
    assertThat(src.members("g:1")).isEmpty();
  }

  @Test
  void everyOtherFailureFailsClosed() {
    for (int s : new int[] {400, 401, 403, 500, 503}) {
      status = s;
      body = "{}";
      assertThatThrownBy(() -> src.members("g:1"))
          .as("status " + s)
          .isInstanceOf(MembershipUnavailableException.class);
    }
    status = 200;
    for (String bad :
        new String[] {
          "",
          "not json",
          "{}",
          "{\"conv_id\":\"g:2\",\"type\":\"group\",\"members\":[1]}", // id 不一致
          "{\"conv_id\":\"g:1\",\"type\":\"channel\",\"members\":[1]}",
          "{\"conv_id\":\"g:1\",\"type\":\"GROUP\",\"members\":[1]}", // 类型大小写必须与 im-server 一致
          "{\"conv_id\":\"g:1\",\"type\":\"group\",\"members\":\"1\"}",
          "{\"conv_id\":\"g:1\",\"type\":\"group\",\"members\":[\"1\"]}",
          "{\"conv_id\":\"g:1\",\"type\":\"group\",\"members\":[-1]}",
          "{\"conv_id\":\"g:1\",\"type\":\"group\",\"members\":[1,1]}", // 重复成员
          "{\"conv_id\":\"s:1:2\",\"type\":\"single\",\"members\":[1,2,3]}", // 单聊必须 2 人
          "{\"conversation_id\":1,\"type\":\"GROUP\",\"member_uids\":[1]}" // 旧文档字段名
        }) {
      body = bad;
      assertThatThrownBy(() -> src.members("g:1"))
          .as(bad)
          .isInstanceOf(MembershipUnavailableException.class);
    }
  }

  @Test
  void parsesDirectConversationAndRejectsUnsafeIds() {
    body = "{\"conv_id\":\"s:1:2\",\"type\":\"single\",\"members\":[1,2]}";
    var c = src.members("s:1:2").orElseThrow();
    assertThat(c.type()).isEqualTo(ConversationType.DIRECT);
    assertThat(path.get()).isEqualTo("/internal/v1/conversations/s:1:2/members");
    for (String bad : new String[] {"1", "g:0", "g:1/../x", "s:2:1x", "", "g:1?a=b"}) {
      assertThatThrownBy(() -> src.members(bad))
          .as(bad)
          .isInstanceOf(MembershipUnavailableException.class);
    }
  }

  @Test
  void timeoutAndConnectionRefusedFailClosed() {
    body = "{\"conv_id\":\"g:1\",\"type\":\"group\",\"members\":[1]}";
    delayMs = 1500;
    assertThatThrownBy(() -> src.members("g:1")).isInstanceOf(MembershipUnavailableException.class);
    delayMs = 0;
    server.stop(0);
    assertThatThrownBy(() -> src.members("g:1")).isInstanceOf(MembershipUnavailableException.class);
  }

  @Test
  void redirectsAreNotFollowed() {
    status = 302;
    assertThatThrownBy(() -> src.members("g:1")).isInstanceOf(MembershipUnavailableException.class);
  }

  @Test
  void constructorRejectsMissingConfig() {
    assertThatThrownBy(() -> new HttpMembershipSource("", "k", Duration.ofSeconds(1)))
        .isInstanceOf(IllegalArgumentException.class);
    assertThatThrownBy(() -> new HttpMembershipSource("http://x", " ", Duration.ofSeconds(1)))
        .isInstanceOf(IllegalArgumentException.class);
  }
}
