package com.payim.pay.outbox;

import static org.assertj.core.api.Assertions.assertThat;

import com.payim.pay.redpacket.InMemoryClaimStock;
import com.payim.pay.redpacket.InMemoryLedgerPort;
import com.payim.pay.redpacket.InMemoryRedPacketRepository;
import com.payim.pay.redpacket.RedPacketKind;
import com.payim.pay.redpacket.RedPacketService;
import com.payim.pay.redpacket.RedPacketView;
import java.time.Clock;
import java.time.Duration;
import java.time.Instant;
import java.time.ZoneId;
import java.time.ZoneOffset;
import java.util.ArrayList;
import java.util.List;
import java.util.Random;
import org.junit.jupiter.api.Test;

class RedPacketEventsTest {
  static class TestClock extends Clock {
    Instant now = Instant.parse("2026-12-25T00:00:00Z");

    void advance(Duration d) {
      now = now.plus(d);
    }

    public ZoneId getZone() {
      return ZoneOffset.UTC;
    }

    public Clock withZone(ZoneId z) {
      return this;
    }

    public Instant instant() {
      return now;
    }
  }

  TestClock clock = new TestClock();
  InMemoryLedgerPort ledger = new InMemoryLedgerPort();
  List<PayEvent> events = new ArrayList<>();
  RedPacketService svc =
      new RedPacketService(
              new InMemoryRedPacketRepository(),
              ledger,
              new InMemoryClaimStock(),
              clock,
              new Random(1))
          .withEventPublisher(events::add);

  @Test
  void claimPublishesClaimedAndFinishedAndDuplicateClaimReplaysSameKeys() {
    ledger.deposit(1, 1000);
    RedPacketView p = svc.create("k", 1, RedPacketKind.FIXED, 200, 2, Duration.ofHours(1));
    svc.claim(p.id(), 10);
    svc.claim(p.id(), 10); // 重试:相同 dedupKey,outbox 层会被去重
    svc.claim(p.id(), 11);
    assertThat(events.stream().map(PayEvent::dedupKey).distinct())
        .containsExactly(
            "redpacket.claimed:" + p.id() + ":10",
            "redpacket.claimed:" + p.id() + ":11",
            "redpacket.finished:" + p.id());
    assertThat(OutboxRepository.eventIdOf("a")).isEqualTo(OutboxRepository.eventIdOf("a"));
  }

  @Test
  void expiryPublishesRefundEvent() {
    ledger.deposit(1, 1000);
    RedPacketView p = svc.create("k", 1, RedPacketKind.FIXED, 200, 2, Duration.ofHours(1));
    svc.claim(p.id(), 10);
    events.clear();
    clock.advance(Duration.ofHours(2));
    assertThat(svc.expire(p.id())).isEqualTo(100);
    assertThat(events).hasSize(1);
    assertThat(events.get(0).payload())
        .containsEntry("event", "EXPIRED")
        .containsEntry("amount_cent", 100L);
  }
}
