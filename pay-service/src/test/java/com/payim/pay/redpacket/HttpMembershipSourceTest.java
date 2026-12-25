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
    body = "{\"conversation_id\":42,\"type\":\"GROUP\",\"member_uids\":[1,2,3]}";
    var c = src.members(42).orElseThrow();
    assertThat(path.get()).isEqualTo("/internal/v1/conversations/42/members");
    assertThat(key.get()).isEqualTo("secret-key-123456");
    assertThat(c.type()).isEqualTo(ConversationType.GROUP);
    assertThat(c.members()).containsExactlyInAnyOrder(1L, 2L, 3L);
    assertThat(c.isMember(2)).isTrue();
    assertThat(c.isMember(9)).isFalse();
  }

  @Test
  void notFoundMeansConversationDoesNotExist() {
    status = 404;
    assertThat(src.members(1)).isEmpty();
  }

  @Test
  void everyOtherFailureFailsClosed() {
    for (int s : new int[] {400, 401, 403, 500, 503}) {
      status = s;
      body = "{}";
      assertThatThrownBy(() -> src.members(1))
          .as("status " + s)
          .isInstanceOf(MembershipUnavailableException.class);
    }
    status = 200;
    for (String bad :
        new String[] {
          "",
          "not json",
          "{}",
          "{\"conversation_id\":2,\"type\":\"GROUP\",\"member_uids\":[1]}", // id 不一致
          "{\"conversation_id\":1,\"type\":\"CHANNEL\",\"member_uids\":[1]}",
          "{\"conversation_id\":1,\"type\":\"GROUP\",\"member_uids\":\"1\"}",
          "{\"conversation_id\":1,\"type\":\"GROUP\",\"member_uids\":[\"1\"]}",
          "{\"conversation_id\":1,\"type\":\"GROUP\",\"member_uids\":[-1]}"
        }) {
      body = bad;
      assertThatThrownBy(() -> src.members(1))
          .as(bad)
          .isInstanceOf(MembershipUnavailableException.class);
    }
  }

  @Test
  void timeoutAndConnectionRefusedFailClosed() {
    body = "{\"conversation_id\":1,\"type\":\"GROUP\",\"member_uids\":[1]}";
    delayMs = 1500;
    assertThatThrownBy(() -> src.members(1)).isInstanceOf(MembershipUnavailableException.class);
    delayMs = 0;
    server.stop(0);
    assertThatThrownBy(() -> src.members(1)).isInstanceOf(MembershipUnavailableException.class);
  }

  @Test
  void redirectsAreNotFollowed() {
    status = 302;
    assertThatThrownBy(() -> src.members(1)).isInstanceOf(MembershipUnavailableException.class);
  }

  @Test
  void constructorRejectsMissingConfig() {
    assertThatThrownBy(() -> new HttpMembershipSource("", "k", Duration.ofSeconds(1)))
        .isInstanceOf(IllegalArgumentException.class);
    assertThatThrownBy(() -> new HttpMembershipSource("http://x", " ", Duration.ofSeconds(1)))
        .isInstanceOf(IllegalArgumentException.class);
  }
}
