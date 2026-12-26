package com.payim.pay.outbox;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;
import static org.junit.jupiter.api.Assumptions.assumeTrue;

import io.nats.client.Connection;
import io.nats.client.JetStreamSubscription;
import io.nats.client.Message;
import io.nats.client.Nats;
import io.nats.client.PullSubscribeOptions;
import io.nats.client.api.AckPolicy;
import io.nats.client.api.ConsumerConfiguration;
import java.io.IOException;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Clock;
import java.time.Duration;
import java.util.List;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.TestInstance;
import org.mockito.Mockito;
import org.springframework.boot.test.context.runner.ApplicationContextRunner;

/**
 * 真实 JetStream 集成测试。需要 nats-server 可执行文件:环境变量 {@code NATS_SERVER_BIN} 或 PATH 中的 {@code
 * nats-server}。 找不到则跳过(CI 请安装);跳过时只剩参数校验与配置切换测试。
 */
@TestInstance(TestInstance.Lifecycle.PER_CLASS)
class NatsEventBusTest {
  private Process server;
  private boolean available;
  private String url;

  @BeforeAll
  void startServer() throws Exception {
    // NATS_TEST_URL=nats://host:port:连已有的真实 NATS(如容器),不再启动本地 nats-server 进程
    String external = System.getenv("NATS_TEST_URL");
    if (external != null && !external.isBlank()) {
      url = external;
      try (Connection c = Nats.connect(url)) {
        // 专用测试服务器:删除全部流(其他流的主题可能与 pay.events.> 重叠,例如 im-server 测试留下的),从干净状态开始
        for (String name : c.jetStreamManagement().getStreamNames()) {
          c.jetStreamManagement().deleteStream(name);
        }
      }
      available = true;
      return;
    }
    String bin = System.getenv("NATS_SERVER_BIN");
    if (bin == null || bin.isBlank()) {
      bin = "nats-server";
    }
    int port = freePort();
    Path dir = Files.createTempDirectory("natsjs");
    ProcessBuilder pb =
        new ProcessBuilder(
            bin, "-js", "-a", "127.0.0.1", "-p", String.valueOf(port), "-sd", dir.toString());
    pb.redirectErrorStream(true).redirectOutput(ProcessBuilder.Redirect.DISCARD);
    try {
      server = pb.start();
    } catch (IOException e) {
      server = null;
      return;
    }
    url = "nats://127.0.0.1:" + port;
    long deadline = System.currentTimeMillis() + 10_000;
    while (System.currentTimeMillis() < deadline) {
      try (Connection c = Nats.connect(url)) {
        available = true;
        return;
      } catch (Exception e) {
        Thread.sleep(100);
      }
    }
    server.destroyForcibly();
    server = null;
  }

  @AfterAll
  void stopServer() {
    if (server != null) {
      server.destroyForcibly();
    }
  }

  private static int freePort() throws IOException {
    try (ServerSocket s = new ServerSocket(0, 0, InetAddress.getLoopbackAddress())) {
      return s.getLocalPort();
    }
  }

  private static NatsEventBus bus(String u) {
    return new NatsEventBus(
        new NatsEventBus.Settings(
            u,
            null,
            null,
            null,
            Duration.ofSeconds(3),
            Duration.ofMinutes(5),
            Duration.ofDays(1),
            1));
  }

  @Test
  void publishIsAckedPersistedAndDedupedByEventId() throws Exception {
    assumeTrue(available, "nats-server not available");
    try (NatsEventBus bus = bus(url);
        Connection c = Nats.connect(url)) {
      bus.publish("pay.events.transfer.completed", "evt-1", "{\"event_id\":\"evt-1\"}");
      bus.publish("pay.events.transfer.completed", "evt-1", "{\"event_id\":\"evt-1\"}"); // 重复
      bus.publish("pay.events.redpacket.claimed", "evt-2", "{\"event_id\":\"evt-2\"}");

      var info = c.jetStreamManagement().getStreamInfo(NatsEventBus.STREAM);
      assertThat(info.getConfiguration().getSubjects()).containsExactly("pay.events.>");
      assertThat(info.getConfiguration().getDuplicateWindow()).isEqualTo(Duration.ofMinutes(5));
      assertThat(info.getStreamState().getMsgCount()).isEqualTo(2);

      JetStreamSubscription sub =
          c.jetStream()
              .subscribe(
                  "pay.events.>",
                  PullSubscribeOptions.builder().stream(NatsEventBus.STREAM)
                      .configuration(
                          ConsumerConfiguration.builder().ackPolicy(AckPolicy.None).build())
                      .build());
      List<Message> got = sub.fetch(10, Duration.ofSeconds(2));
      assertThat(got).hasSize(2);
      assertThat(got.get(0).getSubject()).isEqualTo("pay.events.transfer.completed");
      assertThat(got.get(0).getHeaders().getFirst("Nats-Msg-Id")).isEqualTo("evt-1");
      assertThat(new String(got.get(0).getData(), StandardCharsets.UTF_8)).contains("evt-1");
    }
  }

  @Test
  void secondInstanceReusesExistingStream() throws Exception {
    assumeTrue(available, "nats-server not available");
    try (NatsEventBus bus = bus(url)) {
      bus.publish("pay.events.redpacket.finished", "evt-r1", "{}");
      // 流已存在时(另一个实例创建)新实例直接复用
      try (NatsEventBus other = bus(url)) {
        other.publish("pay.events.redpacket.finished", "evt-r2", "{}");
      }
    }
  }

  @Test
  void unreachableServerFailsPublishSoRelayRetries() throws Exception {
    try (NatsEventBus bus = bus("nats://127.0.0.1:" + freePort())) {
      assertThatThrownBy(() -> bus.publish("pay.events.x", "e1", "{}"))
          .isInstanceOf(NatsEventBus.NatsPublishException.class);
    }
  }

  @Test
  void rejectsSubjectOutsideStreamAndMissingEventId() {
    try (NatsEventBus bus = bus("nats://127.0.0.1:1")) {
      assertThatThrownBy(() -> bus.publish("other.topic", "e1", "{}"))
          .isInstanceOf(IllegalArgumentException.class);
      assertThatThrownBy(() -> bus.publish("pay.events.", "e1", "{}"))
          .isInstanceOf(IllegalArgumentException.class);
      assertThatThrownBy(() -> bus.publish("pay.events.x", " ", "{}"))
          .isInstanceOf(IllegalArgumentException.class);
    }
  }

  @Test
  void propertySwitchesBetweenMemoryAndNats() {
    var runner =
        new ApplicationContextRunner()
            .withUserConfiguration(OutboxConfiguration.class, NatsEventBusConfiguration.class)
            .withBean(Clock.class, Clock::systemUTC)
            .withBean(OutboxRepository.class, () -> Mockito.mock(OutboxRepository.class));
    runner.run(ctx -> assertThat(ctx.getBean(EventBus.class)).isInstanceOf(InMemoryEventBus.class));
    runner
        .withPropertyValues("payim.eventbus=memory")
        .run(ctx -> assertThat(ctx.getBean(EventBus.class)).isInstanceOf(InMemoryEventBus.class));
    runner
        .withPropertyValues("payim.eventbus=nats", "payim.nats.url=nats://127.0.0.1:1")
        .run(ctx -> assertThat(ctx.getBean(EventBus.class)).isInstanceOf(NatsEventBus.class));
  }
}
