package com.payim.pay.outbox;

import io.nats.client.Connection;
import io.nats.client.JetStream;
import io.nats.client.JetStreamApiException;
import io.nats.client.JetStreamManagement;
import io.nats.client.JetStreamOptions;
import io.nats.client.Nats;
import io.nats.client.Options;
import io.nats.client.PublishOptions;
import io.nats.client.api.PublishAck;
import io.nats.client.api.RetentionPolicy;
import io.nats.client.api.StorageType;
import io.nats.client.api.StreamConfiguration;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/**
 * NATS JetStream 实现的 {@link EventBus}。主题、流名、载荷是与 im-server 的契约,见 docs/consistency.md "NATS 主题与流"。
 *
 * <ul>
 *   <li>主题 {@code pay.events.<event_type>},必须落在流 {@value #STREAM} 的 {@value #SUBJECT_FILTER} 内。
 *   <li>{@code Nats-Msg-Id = eventId},由流的去重窗口丢弃重复。
 *   <li>只有收到 JetStream 的 PubAck(消息已落盘)才算成功,否则抛 {@link NatsPublishException},由中继器重试。
 * </ul>
 *
 * <p>连接是惰性建立的:启动时 NATS 不可用不会拖垮 pay-service(outbox 本来就是为此存在),首次发布时再连并确保流存在。
 */
public class NatsEventBus implements EventBus, AutoCloseable {
  private static final Logger LOG = LoggerFactory.getLogger(NatsEventBus.class);

  public static final String STREAM = "PAY_EVENTS";
  public static final String SUBJECT_PREFIX = "pay.events.";
  public static final String SUBJECT_FILTER = SUBJECT_PREFIX + ">";

  /** 发布失败。调用方(中继器)按"结果未知"重试。 */
  public static class NatsPublishException extends RuntimeException {
    public NatsPublishException(String message, Throwable cause) {
      super(message, cause);
    }

    public NatsPublishException(String message) {
      super(message);
    }
  }

  /** 连接与流的配置。 */
  public record Settings(
      String url,
      String user,
      String password,
      String token,
      Duration publishTimeout,
      Duration duplicateWindow,
      Duration maxAge,
      int replicas) {
    public Settings {
      if (url == null || url.isBlank()) {
        throw new IllegalArgumentException("payim.nats.url is required");
      }
    }
  }

  private final Settings settings;
  private Connection connection;
  private JetStream js;

  public NatsEventBus(Settings settings) {
    this.settings = settings;
  }

  @Override
  public void publish(String subject, String eventId, String payload) {
    if (subject == null
        || !subject.startsWith(SUBJECT_PREFIX)
        || subject.length() == SUBJECT_PREFIX.length()) {
      throw new IllegalArgumentException(
          "subject must be under " + SUBJECT_FILTER + ": " + subject);
    }
    if (eventId == null || eventId.isBlank()) {
      throw new IllegalArgumentException("eventId is required (Nats-Msg-Id)");
    }
    try {
      PublishOptions opts = PublishOptions.builder().stream(STREAM).messageId(eventId).build();
      PublishAck ack = jetStream().publish(subject, payload.getBytes(StandardCharsets.UTF_8), opts);
      if (ack == null || ack.getSeqno() <= 0) {
        throw new NatsPublishException("no valid PubAck for " + eventId);
      }
      // ack.isDuplicate() 为真说明窗口内已有同 id 消息,等价成功
    } catch (IOException | JetStreamApiException e) {
      throw new NatsPublishException("jetstream publish failed: " + e.getMessage(), e);
    }
  }

  private synchronized JetStream jetStream() throws IOException, JetStreamApiException {
    if (connection != null && connection.getStatus() == Connection.Status.CLOSED) {
      connection = null;
      js = null;
    }
    if (js != null) {
      return js;
    }
    Options.Builder b =
        new Options.Builder()
            .server(settings.url())
            .connectionTimeout(settings.publishTimeout())
            .maxReconnects(-1)
            .connectionName("pay-service");
    if (settings.token() != null && !settings.token().isBlank()) {
      b.token(settings.token().toCharArray());
    } else if (settings.user() != null && !settings.user().isBlank()) {
      b.userInfo(settings.user(), settings.password() == null ? "" : settings.password());
    }
    Connection c;
    try {
      c = Nats.connect(b.build());
    } catch (InterruptedException e) {
      Thread.currentThread().interrupt();
      throw new IOException("interrupted while connecting to nats", e);
    }
    try {
      JetStreamOptions jso =
          JetStreamOptions.builder().requestTimeout(settings.publishTimeout()).build();
      ensureStream(c.jetStreamManagement(jso));
      js = c.jetStream(jso);
      connection = c;
      return js;
    } catch (IOException | JetStreamApiException | RuntimeException e) {
      closeQuietly(c);
      throw e;
    }
  }

  /** 流不存在则创建;已存在则不改动(运维可能调过参数),只校验主题覆盖。 */
  private void ensureStream(JetStreamManagement jsm) throws IOException, JetStreamApiException {
    try {
      var info = jsm.getStreamInfo(STREAM);
      if (!info.getConfiguration().getSubjects().contains(SUBJECT_FILTER)) {
        throw new NatsPublishException(
            "stream " + STREAM + " exists but does not cover " + SUBJECT_FILTER);
      }
      return;
    } catch (JetStreamApiException e) {
      if (e.getApiErrorCode() != 10059) { // stream not found
        throw e;
      }
    }
    StreamConfiguration cfg =
        StreamConfiguration.builder()
            .name(STREAM)
            .subjects(SUBJECT_FILTER)
            .storageType(StorageType.File)
            .retentionPolicy(RetentionPolicy.Limits)
            .duplicateWindow(settings.duplicateWindow())
            .maxAge(settings.maxAge())
            .replicas(settings.replicas())
            .build();
    jsm.addStream(cfg);
    LOG.info("created JetStream stream {} subjects={}", STREAM, SUBJECT_FILTER);
  }

  @Override
  public synchronized void close() {
    closeQuietly(connection);
    connection = null;
    js = null;
  }

  private static void closeQuietly(Connection c) {
    if (c == null) {
      return;
    }
    try {
      c.close();
    } catch (InterruptedException e) {
      Thread.currentThread().interrupt();
    } catch (Exception e) {
      LOG.debug("nats close failed", e);
    }
  }
}
