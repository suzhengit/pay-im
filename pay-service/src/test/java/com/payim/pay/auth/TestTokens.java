package com.payim.pay.auth;

import com.fasterxml.jackson.databind.ObjectMapper;
import java.nio.charset.StandardCharsets;
import java.security.PrivateKey;
import java.security.Signature;
import java.time.Instant;
import java.util.Base64;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import javax.crypto.Mac;
import javax.crypto.spec.SecretKeySpec;

/** 测试用令牌签发工具。 */
public final class TestTokens {
  public static final String DEV_SECRET = "test-only-hs256-secret-0123456789abcdef";
  public static final String INTERNAL_KEY = "test-internal-key-1234567890";
  private static final ObjectMapper JSON = new ObjectMapper();

  private TestTokens() {}

  /** 合法的用户令牌(HS256 开发密钥,aud=payim-pay,10 分钟)。 */
  public static String userToken(long uid) {
    return hs256(uid, Instant.now().getEpochSecond() + 600, "payim-pay");
  }

  public static String hs256(long uid, long expEpochS, Object aud) {
    return hs256(DEV_SECRET.getBytes(StandardCharsets.UTF_8), claims(uid, expEpochS, aud));
  }

  public static Map<String, Object> claims(long uid, long expEpochS, Object aud) {
    Map<String, Object> c = new LinkedHashMap<>();
    c.put("sub", String.valueOf(uid));
    c.put("exp", expEpochS);
    if (aud != null) {
      c.put("aud", aud);
    }
    c.put("jti", "t-" + uid);
    return c;
  }

  public static String hs256(byte[] secret, Map<String, Object> claims) {
    String h = b64(json(Map.of("alg", "HS256", "typ", "JWT")));
    String p = b64(json(claims));
    try {
      Mac mac = Mac.getInstance("HmacSHA256");
      mac.init(new SecretKeySpec(secret, "HmacSHA256"));
      return h
          + "."
          + p
          + "."
          + b64(mac.doFinal((h + "." + p).getBytes(StandardCharsets.US_ASCII)));
    } catch (Exception e) {
      throw new IllegalStateException(e);
    }
  }

  /** ES256:JCA 产出 DER,转换为 JOSE 的 R||S。 */
  public static String es256(PrivateKey key, String kid, Map<String, Object> claims) {
    return asym("ES256", "SHA256withECDSA", key, kid, claims, true);
  }

  public static String rs256(PrivateKey key, String kid, Map<String, Object> claims) {
    return asym("RS256", "SHA256withRSA", key, kid, claims, false);
  }

  private static String asym(
      String alg, String jca, PrivateKey key, String kid, Map<String, Object> claims, boolean ec) {
    Map<String, Object> hdr = new LinkedHashMap<>();
    hdr.put("alg", alg);
    hdr.put("typ", "JWT");
    if (kid != null) {
      hdr.put("kid", kid);
    }
    String h = b64(json(hdr));
    String p = b64(json(claims));
    try {
      Signature s = Signature.getInstance(jca);
      s.initSign(key);
      s.update((h + "." + p).getBytes(StandardCharsets.US_ASCII));
      byte[] sig = s.sign();
      return h + "." + p + "." + b64(ec ? derToJose(sig) : sig);
    } catch (Exception e) {
      throw new IllegalStateException(e);
    }
  }

  /** 构造 alg=none 令牌(无签名)。 */
  public static String none(Map<String, Object> claims) {
    return b64(json(Map.of("alg", "none", "typ", "JWT"))) + "." + b64(json(claims)) + ".";
  }

  public static String withAudArray(long uid) {
    return hs256(uid, Instant.now().getEpochSecond() + 600, List.of("payim-im", "payim-pay"));
  }

  static byte[] derToJose(byte[] der) {
    int off = 3; // 0x30 len 0x02
    int rLen = der[off] & 0xff;
    byte[] out = new byte[64];
    copyInt(der, off + 1, rLen, out, 0);
    int sOff = off + 1 + rLen + 1;
    int sLen = der[sOff] & 0xff;
    copyInt(der, sOff + 1, sLen, out, 32);
    return out;
  }

  private static void copyInt(byte[] src, int from, int len, byte[] dst, int dstOff) {
    int start = from;
    int l = len;
    while (l > 32) { // 去掉前导 0x00
      start++;
      l--;
    }
    System.arraycopy(src, start, dst, dstOff + 32 - l, l);
  }

  private static byte[] json(Object o) {
    try {
      return JSON.writeValueAsBytes(o);
    } catch (Exception e) {
      throw new IllegalStateException(e);
    }
  }

  private static String b64(byte[] b) {
    return Base64.getUrlEncoder().withoutPadding().encodeToString(b);
  }
}
