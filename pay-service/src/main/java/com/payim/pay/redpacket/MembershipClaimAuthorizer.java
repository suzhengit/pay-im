package com.payim.pay.redpacket;

import com.payim.pay.redpacket.MembershipSource.ConversationMembers;
import com.payim.pay.redpacket.MembershipSource.ConversationType;
import java.util.Optional;

/**
 * 基于会话成员的领取资格(修复 SEC-04):
 *
 * <ul>
 *   <li>群红包:领取者必须是红包所在群的当前成员(发送者本人也是成员,可以领自己发的群红包)。
 *   <li>单聊红包:只有会话里的另一方能领,发送者不能领自己的。
 *   <li>红包不存在、没有绑定会话、会话不存在、成员查询失败:一律拒绝。红包不存在与非成员返回同样的结果,不让外人探测红包 id。
 * </ul>
 */
public class MembershipClaimAuthorizer implements ClaimAuthorizer {
  private final RedPacketRepository repo;
  private final MembershipSource membership;

  public MembershipClaimAuthorizer(RedPacketRepository repo, MembershipSource membership) {
    this.repo = repo;
    this.membership = membership;
  }

  @Override
  public boolean mayClaim(long packetId, long userId) {
    Optional<Ctx> c = context(packetId, userId);
    if (c.isEmpty()) {
      return false;
    }
    Ctx x = c.get();
    return x.conv().type() == ConversationType.DIRECT
        ? x.packet().senderId() != userId
        : x.conv().isMember(userId);
  }

  /** 查看详情与领取记录:会话成员(含单聊发送者)即可。 */
  @Override
  public boolean mayView(long packetId, long userId) {
    return context(packetId, userId).isPresent();
  }

  private record Ctx(RedPacketView packet, ConversationMembers conv) {}

  /** 红包存在、有会话、用户是该会话成员时返回上下文。 */
  private Optional<Ctx> context(long packetId, long userId) {
    Optional<RedPacketView> p = repo.find(packetId);
    if (p.isEmpty() || p.get().conversationId() == null) {
      return Optional.empty();
    }
    Optional<ConversationMembers> conv;
    try {
      conv = membership.members(p.get().conversationId());
    } catch (MembershipSource.MembershipUnavailableException e) {
      throw new RedPacketException(
          RedPacketException.Code.UPSTREAM_UNAVAILABLE, "conversation membership unavailable");
    }
    if (conv.isEmpty() || !conv.get().isMember(userId)) {
      return Optional.empty();
    }
    return Optional.of(new Ctx(p.get(), conv.get()));
  }
}
