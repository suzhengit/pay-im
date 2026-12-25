package com.payim.pay.account;

/** 借贷方向。 */
public enum Direction {
  D,
  C;

  public char code() {
    return this == D ? 'D' : 'C';
  }

  public Direction opposite() {
    return this == D ? C : D;
  }
}
