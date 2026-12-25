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
  private final Map<Long, ConversationMembers> convs = new ConcurrentHashMap<>();
  public volatile boolean down;
  public final AtomicInteger calls = new AtomicInteger();

  public long group(Long... members) {
    return put(ConversationType.GROUP, members);
  }

  public long direct(long a, long b) {
    return put(ConversationType.DIRECT, a, b);
  }

  private long put(ConversationType type, Long... members) {
    long id = CONV_SEQ.incrementAndGet();
    convs.put(id, new ConversationMembers(id, type, Set.of(members)));
    return id;
  }

  /** 按指定 id 登记会话(模拟进程重启后 im-server 里仍存在的同一会话)。 */
  public void register(long id, ConversationType type, Long... members) {
    convs.put(id, new ConversationMembers(id, type, Set.of(members)));
  }

  /** 把用户移出会话(退群)。 */
  public void remove(long convId, long userId) {
    ConversationMembers c = convs.get(convId);
    java.util.HashSet<Long> m = new java.util.HashSet<>(c.members());
    m.remove(userId);
    convs.put(convId, new ConversationMembers(convId, c.type(), m));
  }

  @Override
  public Optional<ConversationMembers> members(long conversationId) {
    calls.incrementAndGet();
    if (down) {
      throw new MembershipUnavailableException("im-server down (fake)");
    }
    return Optional.ofNullable(convs.get(conversationId));
  }
}
