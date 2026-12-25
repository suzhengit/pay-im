package com.payim.pay.redpacket;

import java.util.Random;

/**
 * 红包金额拆分,单位均为分。
 *
 * <h2>拼手气:二倍均值法</h2>
 *
 * 设剩余金额 R、剩余份数 m。本次可领金额在 [1, max] 上均匀取值,其中 max = min(⌊2R/m⌋, R-(m-1))。
 *
 * <ul>
 *   <li><b>每份至少 1 分</b>:max ≤ R-(m-1) 保证取走后剩余 R' ≥ m-1,后面每人至少还能分到 1 分。
 *   <li><b>总和精确相等</b>:前 n-1 份依次从 R 中扣除,最后一份直接取剩余 R,整数运算无误差。
 *   <li><b>期望公平</b>:忽略取整与 R-(m-1) 的截断时,本次期望 E = (1+2R/m)/2 ≈ R/m,即剩余均值。 设第 k 份之前剩余 R_k、份数 m_k,且
 *       E[R_k] = m_k·T/n(T 总额,n 份数,k=1 时成立)。 则 E[R_{k+1}] = E[R_k] - E[a_k] = E[R_k] - E[R_k]/m_k =
 *       E[R_k](m_k-1)/m_k = (m_k-1)·T/n, 归纳得每个位置的期望均为 T/n,与先后顺序无关,因此先抢后抢的期望一致。 取整引入的偏差不超过半分且不累积(见测试
 *       {@code AmountSplitterTest#positionMeansAreFair})。
 *   <li><b>单份上界</b>:约为 2 倍当前均值,避免出现"一人领走几乎全部"的极端值。
 * </ul>
 */
public final class AmountSplitter {
  public static final int MAX_COUNT = 200;

  /** 单个红包总额上限(分)。同时保证下面 2 * remaining 不会 long 溢出。 */
  public static final long MAX_TOTAL = 1_000_000_000_000L;

  private AmountSplitter() {}

  public static long[] splitRandom(long total, int count, Random random) {
    validate(total, count);
    long[] result = new long[count];
    long remaining = total;
    for (int i = 0; i < count - 1; i++) {
      int left = count - i;
      long max = Math.min(2 * remaining / left, remaining - (left - 1));
      long amount = 1 + (long) (random.nextDouble() * max); // 均匀分布于 [1, max]
      if (amount > max) {
        amount = max;
      }
      result[i] = amount;
      remaining -= amount;
    }
    result[count - 1] = remaining;
    return result;
  }

  /** 普通红包:每份等额,total 必须能被 count 整除。 */
  public static long[] splitFixed(long total, int count) {
    validate(total, count);
    if (total % count != 0) {
      throw new RedPacketException(
          RedPacketException.Code.INVALID_ARGUMENT,
          "fixed packet total must be divisible by count");
    }
    long[] result = new long[count];
    java.util.Arrays.fill(result, total / count);
    return result;
  }

  private static void validate(long total, int count) {
    if (count < 1 || count > MAX_COUNT) {
      throw new RedPacketException(
          RedPacketException.Code.INVALID_ARGUMENT, "count must be in [1," + MAX_COUNT + "]");
    }
    if (total > MAX_TOTAL) {
      throw new RedPacketException(
          RedPacketException.Code.INVALID_ARGUMENT, "total must be <= " + MAX_TOTAL);
    }
    if (total < count) {
      throw new RedPacketException(
          RedPacketException.Code.INVALID_ARGUMENT, "total must be >= count (1 cent per share)");
    }
  }
}
