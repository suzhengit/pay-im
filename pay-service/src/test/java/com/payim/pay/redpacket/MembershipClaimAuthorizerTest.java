package com.payim.pay.redpacket;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import java.time.Duration;
import java.util.Random;
import org.junit.jupiter.api.Test;

/** SEC-04:基于会话成员的领取资格(引擎层,不经 HTTP)。 */
class MembershipClaimAuthorizerTest {
  FakeMembershipSource members = new FakeMembershipSource();
  InMemoryLedgerPort ledger = new InMemoryLedgerPort();
  InMemoryRedPacketRepository repo = new InMemoryRedPacketRepository();
  MutableClock clock = new MutableClock();
  MembershipClaimAuthorizer auth = new MembershipClaimAuthorizer(repo, members);
  RedPacketService svc =
      new RedPacketService(repo, ledger, new InMemoryClaimStock(), clock, new Random(5))
          .withClaimAuthorizer(auth);

  RedPacketView packet(String conv, int count) {
    ledger.deposit(1, 10_000);
    return svc.create(
        "k" + System.nanoTime(),
        1,
        conv,
        RedPacketKind.FIXED,
        100L * count,
        count,
        Duration.ofHours(1));
  }

  @Test
  void groupPacketIsClaimableByCurrentMembersOnly() {
    String conv = members.group(1L, 2L, 3L);
    RedPacketView p = packet(conv, 2);
    assertThat(auth.mayClaim(p.id(), 2)).isTrue();
    assertThat(auth.mayClaim(p.id(), 1)).isTrue(); // 发送者本人是群成员
    assertThat(auth.mayClaim(p.id(), 9)).isFalse();
    members.remove(conv, 2);
    assertThat(auth.mayClaim(p.id(), 2)).isFalse();
    assertThatThrownBy(() -> svc.claim(p.id(), 2))
        .isInstanceOfSatisfying(
            RedPacketException.class,
            e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.FORBIDDEN));
  }

  @Test
  void directPacketIsClaimableByTheOtherSideOnly() {
    String conv = members.direct(1, 2);
    RedPacketView p = packet(conv, 1);
    assertThat(auth.mayClaim(p.id(), 2)).isTrue();
    assertThat(auth.mayClaim(p.id(), 1)).isFalse();
    assertThat(auth.mayClaim(p.id(), 3)).isFalse();
    assertThat(auth.mayView(p.id(), 1)).isTrue();
    assertThat(auth.mayView(p.id(), 3)).isFalse();
  }

  @Test
  void packetWithoutConversationOrUnknownConversationOrUnknownPacketIsDenied() {
    RedPacketView noConv = packet(null, 1);
    assertThat(auth.mayClaim(noConv.id(), 2)).isFalse();
    RedPacketView ghost = packet("g:123456789", 1);
    assertThat(auth.mayClaim(ghost.id(), 2)).isFalse();
    assertThat(auth.mayClaim(987_654L, 2)).isFalse();
  }

  @Test
  void outageFailsClosedWithUpstreamUnavailable() {
    String conv = members.group(1L, 2L);
    RedPacketView p = packet(conv, 1);
    members.down = true;
    assertThatThrownBy(() -> svc.claim(p.id(), 2))
        .isInstanceOfSatisfying(
            RedPacketException.class,
            e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.UPSTREAM_UNAVAILABLE));
    members.down = false;
    assertThat(svc.claim(p.id(), 2).amount()).isEqualTo(100); // 失败没有消耗份额
  }
}
