package com.payim.pay.binding;

import java.util.Optional;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** 支付单号:由业务 id 派生,红包 {@code RP<id>},转账 {@code TF<id>}。不另存订单表。 */
public final class OrderNos {
  private static final Pattern FORMAT = Pattern.compile("(RP|TF)([1-9][0-9]{0,17})");

  private OrderNos() {}

  public static String redPacket(long id) {
    return "RP" + id;
  }

  public static String transfer(long id) {
    return "TF" + id;
  }

  /** 解析后的订单号。msgType 为 RED_PACKET 或 TRANSFER。 */
  public record Parsed(String msgType, long id) {}

  public static Optional<Parsed> parse(String orderNo) {
    if (orderNo == null) {
      return Optional.empty();
    }
    Matcher m = FORMAT.matcher(orderNo);
    if (!m.matches()) {
      return Optional.empty();
    }
    String type = m.group(1).equals("RP") ? "RED_PACKET" : "TRANSFER";
    return Optional.of(new Parsed(type, Long.parseLong(m.group(2))));
  }
}
