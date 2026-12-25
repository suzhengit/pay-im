package com.payim.pay.redpacket;

import java.util.Optional;
import java.util.Set;

/**
 * 会话成员数据源(数据在 im-server)。契约见 docs/internal-api.md。
 *
 * <p>实现必须<b>如实</b>反映当前成员:不能缓存到让"退群后仍能领"成为可能的程度。查询失败抛 {@link
 * MembershipUnavailableException},调用方按拒绝处理(fail closed)。
 */
public interface MembershipSource {
  enum ConversationType {
    /** 单聊:恰好两个成员。 */
    DIRECT,
    GROUP
  }

  record ConversationMembers(String conversationId, ConversationType type, Set<Long> members) {
    public ConversationMembers {
      members = Set.copyOf(members);
    }

    public boolean isMember(long userId) {
      return members.contains(userId);
    }
  }

  /** {@code conversationId} 是 IM 的会话 id 字符串:群 {@code g:<id>},单聊 {@code s:<小uid>:<大uid>}。 */
  Optional<ConversationMembers> members(String conversationId);

  /** 成员数据源不可用(网络、超时、5xx、未授权、响应无法解析)。 */
  class MembershipUnavailableException extends RuntimeException {
    public MembershipUnavailableException(String message, Throwable cause) {
      super(message, cause);
    }

    public MembershipUnavailableException(String message) {
      super(message);
    }
  }
}
