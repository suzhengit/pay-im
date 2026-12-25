package com.payim.pay.redpacket;

import static com.payim.pay.redpacket.RedPacketStatus.*;
import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import org.junit.jupiter.api.Test;

class RedPacketStatusTest {
  @Test
  void legalTransitions() {
    assertThat(CREATED.canTransitTo(OPEN)).isTrue();
    assertThat(OPEN.canTransitTo(FINISHED)).isTrue();
    assertThat(OPEN.canTransitTo(EXPIRED)).isTrue();
    assertThat(EXPIRED.canTransitTo(REFUNDED_FAILED)).isTrue();
  }

  @Test
  void illegalTransitions() {
    assertThat(FINISHED.canTransitTo(OPEN)).isFalse();
    assertThat(EXPIRED.canTransitTo(OPEN)).isFalse();
    assertThat(OPEN.canTransitTo(CREATED)).isFalse();
    assertThat(CREATED.canTransitTo(FINISHED)).isFalse();
    assertThatThrownBy(() -> FINISHED.transitTo(EXPIRED)).isInstanceOf(RedPacketException.class);
  }
}
