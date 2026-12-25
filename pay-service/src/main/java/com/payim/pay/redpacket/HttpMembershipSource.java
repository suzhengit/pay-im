package com.payim.pay.redpacket;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import java.io.IOException;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.time.Duration;
import java.util.HashSet;
import java.util.Optional;
import java.util.Set;
import java.util.regex.Pattern;

/**
 * 调用 im-server 内部接口 {@code GET /internal/v1/conversations/{conv_id}/members} 取会话成员,带 {@code
 * X-Internal-Key}。 契约(请求、响应、错误码)见 docs/internal-api.md。404 表示会话不存在;其他非 200、超时、解析失败都抛 {@link
 * MembershipSource.MembershipUnavailableException},由调用方按拒绝处理。
 */
public class HttpMembershipSource implements MembershipSource {
  public static final String INTERNAL_KEY_HEADER = "X-Internal-Key";
  private static final ObjectMapper JSON = new ObjectMapper();

  /** im-server 的会话 id 格式:群 g:id,单聊 s:小uid:大uid。拼进 URL 路径前必须校验。 */
  private static final Pattern CONV_ID =
      Pattern.compile("g:[1-9][0-9]{0,18}|s:[1-9][0-9]{0,18}:[1-9][0-9]{0,18}");

  /** 响应里成员数上限,防止异常数据撑爆内存。 */
  private static final int MAX_MEMBERS = 100_000;

  private final HttpClient client;
  private final String baseUrl;
  private final String internalKey;
  private final Duration timeout;

  public HttpMembershipSource(String baseUrl, String internalKey, Duration timeout) {
    if (baseUrl == null || baseUrl.isBlank() || internalKey == null || internalKey.isBlank()) {
      throw new IllegalArgumentException("im internal base-url and key are required");
    }
    this.baseUrl = baseUrl.endsWith("/") ? baseUrl.substring(0, baseUrl.length() - 1) : baseUrl;
    this.internalKey = internalKey;
    this.timeout = timeout;
    this.client =
        HttpClient.newBuilder()
            .connectTimeout(timeout)
            .followRedirects(HttpClient.Redirect.NEVER) // 不把内部密钥带去别处
            .build();
  }

  @Override
  public Optional<ConversationMembers> members(String conversationId) {
    if (conversationId == null || !CONV_ID.matcher(conversationId).matches()) {
      throw new MembershipUnavailableException("invalid conversation id");
    }
    HttpRequest req =
        HttpRequest.newBuilder(
                URI.create(baseUrl + "/internal/v1/conversations/" + conversationId + "/members"))
            .timeout(timeout)
            .header(INTERNAL_KEY_HEADER, internalKey)
            .header("Accept", "application/json")
            .GET()
            .build();
    HttpResponse<String> res;
    try {
      res = client.send(req, HttpResponse.BodyHandlers.ofString());
    } catch (IOException e) {
      throw new MembershipUnavailableException("im-server unreachable", e);
    } catch (InterruptedException e) {
      Thread.currentThread().interrupt();
      throw new MembershipUnavailableException("interrupted", e);
    }
    if (res.statusCode() == 404) {
      return Optional.empty();
    }
    if (res.statusCode() != 200) {
      throw new MembershipUnavailableException("im-server returned " + res.statusCode());
    }
    try {
      JsonNode n = JSON.readTree(res.body());
      String id = n.path("conv_id").asText("");
      ConversationType type =
          switch (n.path("type").asText("")) {
            case "group" -> ConversationType.GROUP;
            case "single" -> ConversationType.DIRECT;
            default -> throw new IllegalArgumentException("unknown conversation type");
          };
      JsonNode arr = n.path("members");
      if (!id.equals(conversationId) || !arr.isArray() || arr.size() > MAX_MEMBERS) {
        throw new MembershipUnavailableException("malformed membership response");
      }
      Set<Long> members = new HashSet<>();
      for (JsonNode m : arr) {
        if (!m.isIntegralNumber() || m.asLong() <= 0) {
          throw new MembershipUnavailableException("malformed membership response");
        }
        members.add(m.asLong());
      }
      if (members.size() != arr.size()
          || (type == ConversationType.DIRECT && members.size() != 2)) {
        throw new MembershipUnavailableException("malformed membership response");
      }
      return Optional.of(new ConversationMembers(id, type, members));
    } catch (IOException | IllegalArgumentException e) {
      throw new MembershipUnavailableException("malformed membership response", e);
    }
  }
}
