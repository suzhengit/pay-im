package com.payim.pay.api;

import com.payim.pay.api.Dtos.ClaimListResponse;
import com.payim.pay.api.Dtos.ClaimResponse;
import com.payim.pay.api.Dtos.CreateRedPacketRequest;
import com.payim.pay.api.Dtos.RedPacketResponse;
import com.payim.pay.auth.AuthFilter;
import com.payim.pay.redpacket.ClaimAuthorizer;
import com.payim.pay.redpacket.MembershipSource;
import com.payim.pay.redpacket.MembershipSource.ConversationMembers;
import com.payim.pay.redpacket.MembershipSource.ConversationType;
import com.payim.pay.redpacket.RedPacketException;
import com.payim.pay.redpacket.RedPacketException.Code;
import com.payim.pay.redpacket.RedPacketRepository.ClaimRecord;
import com.payim.pay.redpacket.RedPacketService;
import com.payim.pay.redpacket.RedPacketView;
import jakarta.validation.Valid;
import java.time.Duration;
import java.util.List;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.PostMapping;
import org.springframework.web.bind.annotation.RequestAttribute;
import org.springframework.web.bind.annotation.RequestBody;
import org.springframework.web.bind.annotation.RequestHeader;
import org.springframework.web.bind.annotation.RequestMapping;
import org.springframework.web.bind.annotation.RestController;

/**
 * 红包接口。身份只来自 JWT({@link AuthFilter#UID_ATTR});所有 POST 必须带 Idempotency-Key。
 *
 * <p>资格校验(SEC-04):发红包要求发送者是目标会话成员(单聊只能发 1 份);领取要求通过 {@link ClaimAuthorizer}(群成员 / 单聊对方),
 * 校验发生在碰库存之前;详情与领取记录只给会话成员(红包不存在与无权查看返回同样的 404)。
 */
@RestController
@RequestMapping("/api/pay/v1/red-packets")
public class RedPacketController {
  private static final Duration DEFAULT_TTL = Duration.ofHours(24);
  private static final int MAX_KEY_LEN = 100;

  private final RedPacketService service;
  private final ClaimAuthorizer authorizer;
  private final MembershipSource membership;

  public RedPacketController(
      RedPacketService service, ClaimAuthorizer authorizer, MembershipSource membership) {
    this.service = service;
    this.authorizer = authorizer;
    this.membership = membership;
  }

  @PostMapping
  public RedPacketResponse create(
      @RequestAttribute(AuthFilter.UID_ATTR) long userId,
      @RequestHeader(ApiHeaders.IDEMPOTENCY_KEY) String key,
      @Valid @RequestBody CreateRedPacketRequest req) {
    String idem = scopedKey(userId, key);
    ConversationMembers conv = conversation(req.conversationId());
    if (!conv.isMember(userId)) {
      throw new RedPacketException(Code.FORBIDDEN, "not a member of this conversation");
    }
    if (conv.type() == ConversationType.DIRECT && req.count() != 1) {
      throw new RedPacketException(Code.INVALID_ARGUMENT, "direct red packet must have 1 share");
    }
    Duration ttl = req.ttlSeconds() == null ? DEFAULT_TTL : Duration.ofSeconds(req.ttlSeconds());
    RedPacketView v =
        service.create(
            idem, userId, req.conversationId(), req.kind(), req.totalAmount(), req.count(), ttl);
    return RedPacketResponse.of(v, null);
  }

  /** 领取。同一用户重复领取返回首次金额(firstTime=false),不重复入账。 */
  @PostMapping("/{id}/claim")
  public ClaimResponse claim(
      @RequestAttribute(AuthFilter.UID_ATTR) long userId,
      @RequestHeader(ApiHeaders.IDEMPOTENCY_KEY) String key,
      @PathVariable long id) {
    scopedKey(userId, key); // 校验格式;领取本身按 (红包, 用户) 天然幂等
    return ClaimResponse.of(id, service.claim(id, userId));
  }

  @GetMapping("/{id}")
  public RedPacketResponse get(
      @RequestAttribute(AuthFilter.UID_ATTR) long userId, @PathVariable long id) {
    RedPacketView v = visible(id, userId);
    Long mine =
        service.claims(id).stream()
            .filter(c -> c.userId() == userId)
            .map(ClaimRecord::amount)
            .findFirst()
            .orElse(null);
    return RedPacketResponse.of(v, mine);
  }

  @GetMapping("/{id}/claims")
  public ClaimListResponse claims(
      @RequestAttribute(AuthFilter.UID_ATTR) long userId, @PathVariable long id) {
    visible(id, userId);
    List<ClaimRecord> rs = service.claims(id);
    return ClaimListResponse.of(id, rs);
  }

  /** 发送者或会话成员可见;其余(含不存在)一律 404,不让外人探测红包 id。 */
  private RedPacketView visible(long id, long userId) {
    RedPacketView v = service.find(id).orElse(null);
    if (v == null || !(v.senderId() == userId || authorizer.mayView(id, userId))) {
      throw new RedPacketException(Code.NOT_FOUND, "red packet not found: " + id);
    }
    return v;
  }

  private ConversationMembers conversation(String conversationId) {
    try {
      return membership
          .members(conversationId)
          .orElseThrow(() -> new RedPacketException(Code.FORBIDDEN, "conversation not available"));
    } catch (MembershipSource.MembershipUnavailableException e) {
      throw new RedPacketException(
          Code.UPSTREAM_UNAVAILABLE, "conversation membership unavailable");
    }
  }

  /** 幂等键按用户隔离(与转账一致),不同用户的相同键互不影响。 */
  private static String scopedKey(long userId, String key) {
    if (key == null || key.isBlank() || key.length() > MAX_KEY_LEN) {
      throw new RedPacketException(Code.INVALID_ARGUMENT, "invalid idempotency key");
    }
    return "u" + userId + ":" + key;
  }
}
