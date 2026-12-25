package com.payim.pay.redpacket;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import java.util.Arrays;
import java.util.Random;
import org.junit.jupiter.api.Test;

class AmountSplitterTest {
  @Test
  void sumExactAndAtLeastOneCent() {
    Random r = new Random(42);
    for (int i = 0; i < 20000; i++) {
      int count = 1 + r.nextInt(200);
      long total = count + r.nextInt(100000);
      long[] a = AmountSplitter.splitRandom(total, count, r);
      assertThat(a).hasSize(count);
      assertThat(Arrays.stream(a).sum()).isEqualTo(total);
      assertThat(Arrays.stream(a).min().getAsLong()).isGreaterThanOrEqualTo(1);
    }
  }

  @Test
  void tightTotalGivesOneCentEach() {
    long[] a = AmountSplitter.splitRandom(200, 200, new Random(1));
    assertThat(a).containsOnly(1L);
  }

  @Test
  void singleShareGetsAll() {
    assertThat(AmountSplitter.splitRandom(888, 1, new Random(1))).containsExactly(888L);
  }

  /** 每个位置的期望都应接近 total/count,验证先后顺序公平。 */
  @Test
  void positionMeansAreFair() {
    int count = 10;
    long total = 10000; // 均值 1000
    int rounds = 100000;
    double[] sum = new double[count];
    Random r = new Random(7);
    for (int i = 0; i < rounds; i++) {
      long[] a = AmountSplitter.splitRandom(total, count, r);
      for (int k = 0; k < count; k++) {
        sum[k] += a[k];
      }
    }
    for (int k = 0; k < count; k++) {
      assertThat(sum[k] / rounds).as("position %d", k).isBetween(985.0, 1015.0);
    }
  }

  @Test
  void singleShareNeverExceedsTwiceAverage() {
    Random r = new Random(3);
    for (int i = 0; i < 5000; i++) {
      long[] a = AmountSplitter.splitRandom(10000, 10, r);
      // 前 n-1 份 ≤ 2*当前均值;首份 ≤ 2000
      assertThat(a[0]).isLessThanOrEqualTo(2000);
    }
  }

  @Test
  void fixedSplit() {
    assertThat(AmountSplitter.splitFixed(1000, 4)).containsExactly(250, 250, 250, 250);
    assertThatThrownBy(() -> AmountSplitter.splitFixed(1001, 4))
        .isInstanceOf(RedPacketException.class);
  }

  @Test
  void invalidArguments() {
    assertThatThrownBy(() -> AmountSplitter.splitRandom(5, 6, new Random()))
        .isInstanceOf(RedPacketException.class);
    assertThatThrownBy(() -> AmountSplitter.splitRandom(100, 0, new Random()))
        .isInstanceOf(RedPacketException.class);
    assertThatThrownBy(() -> AmountSplitter.splitRandom(100000, 201, new Random()))
        .isInstanceOf(RedPacketException.class);
  }
}
