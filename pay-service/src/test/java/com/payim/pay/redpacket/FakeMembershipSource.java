package com.payim.pay.redpacket;

import java.util.Map;
import java.util.Optional;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

/** 测试用会话成员数据源:内存 Map,可模拟 im-server 故障。 */
public class FakeMembershipSource implements MembershipSource {
  private static final AtomicLong CONV_SEQ = new AtomicLong(5_000_000);
  private final Map<String, ConversationMembers> convs = new ConcurrentHashMap<>();
  public volatile boolean down;
  public final AtomicInteger calls = new AtomicInteger();

  public String group(Long... members) {
    return put(ConversationType.GROUP, members);
  }

  public String direct(long a, long b) {
    long lo = Math.min(a, b);
    long hi = Math.max(a, b);
    String id = "s:" + lo + ":" + hi;
    convs.put(id, new ConversationMembers(id, ConversationType.DIRECT, Set.of(lo, hi)));
    return id;
  }

  private String put(ConversationType type, Long... members) {
    String id = "g:" + CONV_SEQ.incrementAndGet();
    convs.put(id, new ConversationMembers(id, type, Set.of(members)));
    return id;
  }

  /** 按指定 id 登记会话(模拟进程重启后 im-server 里仍存在的同一会话)。 */
  public void register(String id, ConversationType type, Long... members) {
    convs.put(id, new ConversationMembers(id, type, Set.of(members)));
  }

  /** 把用户移出会话(退群)。 */
  public void remove(String convId, long userId) {
    ConversationMembers c = convs.get(convId);
    java.util.HashSet<Long> m = new java.util.HashSet<>(c.members());
    m.remove(userId);
    convs.put(convId, new ConversationMembers(convId, c.type(), m));
  }

  @Override
  public Optional<ConversationMembers> members(String conversationId) {
    calls.incrementAndGet();
    if (down) {
      throw new MembershipUnavailableException("im-server down (fake)");
    }
    return Optional.ofNullable(convs.get(conversationId));
  }
}
