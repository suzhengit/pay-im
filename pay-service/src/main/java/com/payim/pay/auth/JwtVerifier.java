package com.payim.pay.auth;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.KeyFactory;
import java.security.MessageDigest;
import java.security.PublicKey;
import java.security.Signature;
import java.security.spec.X509EncodedKeySpec;
import java.time.Clock;
import java.util.Base64;
import javax.crypto.Mac;
import javax.crypto.spec.SecretKeySpec;

/**
 * JWT 本地验签,与 im-server({@code gateway/auth.rs})同一方案:RS256 / ES256 公钥验签,只持公钥; HS256 仅作开发共享密钥(生产
 * profile 下装配阶段拒绝)。
 *
 * <p>校验项:算法白名单(绝不接受 none,算法由配置的密钥决定而不是由令牌头决定)、签名、{@code exp} 必填且未过期、 {@code nbf}、{@code aud}
 * 包含本服务受众、{@code sub} 为正整数 uid、令牌有效期不超过 {@code maxTtlSeconds}。
 */
public final class JwtVerifier {
  private static final ObjectMapper JSON = new ObjectMapper();
  private static final long LEEWAY_S = 5;

  private final PublicKey publicKey;
  private final String publicAlg; // "ES256" 或 "RS256";publicKey 为空时无意义
  private final String kid;
  private final byte[] devSecret;
  private final String audience;
  private final long maxTtlSeconds;
  private final Clock clock;

  public JwtVerifier(
      PublicKey publicKey,
      String publicAlg,
      String kid,
      byte[] devHs256Secret,
      String audience,
      long maxTtlSeconds,
      Clock clock) {
    if (publicKey == null && (devHs256Secret == null || devHs256Secret.length == 0)) {
      throw new IllegalArgumentException("no JWT key configured");
    }
    if (publicKey != null && !"ES256".equals(publicAlg) && !"RS256".equals(publicAlg)) {
      throw new IllegalArgumentException("unsupported alg: " + publicAlg);
    }
    this.publicKey = publicKey;
    this.publicAlg = publicAlg;
    this.kid = kid == null || kid.isBlank() ? null : kid;
    this.devSecret = devHs256Secret == null || devHs256Secret.length == 0 ? null : devHs256Secret;
    this.audience = audience;
    this.maxTtlSeconds = maxTtlSeconds;
    this.clock = clock;
  }

  /** 解析 PEM(X.509 SubjectPublicKeyInfo)公钥。 */
  public static PublicKey parsePublicKey(String pem, String alg) {
    try {
      String b64 =
          pem.replace("-----BEGIN PUBLIC KEY-----", "")
              .replace("-----END PUBLIC KEY-----", "")
              .replaceAll("\\s", "");
      byte[] der = Base64.getDecoder().decode(b64);
      return KeyFactory.getInstance("ES256".equals(alg) ? "EC" : "RSA")
          .generatePublic(new X509EncodedKeySpec(der));
    } catch (GeneralSecurityException | IllegalArgumentException e) {
      throw new IllegalArgumentException("invalid " + alg + " public key PEM", e);
    }
  }

  /** 校验并返回 uid。任何问题都抛 {@link AuthException}。 */
  public long verify(String token) {
    if (token == null || token.length() > 4096) {
      throw new AuthException("malformed");
    }
    String[] parts = token.split("\\.", -1);
    if (parts.length != 3 || parts[2].isEmpty()) {
      throw new AuthException("malformed");
    }
    JsonNode header = decodeJson(parts[0]);
    JsonNode claims = decodeJson(parts[1]);
    byte[] sig = decode(parts[2]);
    byte[] signed = (parts[0] + "." + parts[1]).getBytes(StandardCharsets.US_ASCII);

    String alg = text(header, "alg");
    boolean ok;
    switch (alg == null ? "" : alg) {
      case "ES256", "RS256" -> {
        if (publicKey == null || !alg.equals(publicAlg)) {
          throw new AuthException("alg not allowed");
        }
        String tokenKid = text(header, "kid");
        if (kid != null && tokenKid != null && !kid.equals(tokenKid)) {
          throw new AuthException("unknown kid");
        }
        ok = verifyAsymmetric(signed, sig);
      }
      case "HS256" -> {
        if (devSecret == null) {
          throw new AuthException("alg not allowed");
        }
        ok = verifyHmac(signed, sig);
      }
      default -> throw new AuthException("alg not allowed");
    }
    if (!ok) {
      throw new AuthException("bad signature");
    }
    return checkClaims(claims);
  }

  private long checkClaims(JsonNode c) {
    long now = clock.instant().getEpochSecond();
    JsonNode exp = c.get("exp");
    if (exp == null || !exp.isIntegralNumber()) {
      throw new AuthException("exp required");
    }
    long expS = exp.asLong();
    if (expS + LEEWAY_S <= now) {
      throw new AuthException("expired");
    }
    if (expS - now > maxTtlSeconds + LEEWAY_S) {
      throw new AuthException("ttl too long");
    }
    JsonNode nbf = c.get("nbf");
    if (nbf != null && (!nbf.isIntegralNumber() || nbf.asLong() - LEEWAY_S > now)) {
      throw new AuthException("not yet valid");
    }
    if (!audienceMatches(c.get("aud"))) {
      throw new AuthException("bad audience");
    }
    JsonNode sub = c.get("sub");
    if (sub == null || !sub.isTextual() || !sub.asText().matches("[1-9][0-9]{0,17}")) {
      throw new AuthException("bad sub");
    }
    return Long.parseLong(sub.asText());
  }

  private boolean audienceMatches(JsonNode aud) {
    if (aud == null) {
      return false;
    }
    if (aud.isTextual()) {
      return audience.equals(aud.asText());
    }
    if (aud.isArray()) {
      for (JsonNode a : aud) {
        if (a.isTextual() && audience.equals(a.asText())) {
          return true;
        }
      }
    }
    return false;
  }

  private boolean verifyAsymmetric(byte[] signed, byte[] sig) {
    try {
      if ("ES256".equals(publicAlg)) {
        Signature s = Signature.getInstance("SHA256withECDSA");
        s.initVerify(publicKey);
        s.update(signed);
        return s.verify(joseToDer(sig));
      }
      Signature s = Signature.getInstance("SHA256withRSA");
      s.initVerify(publicKey);
      s.update(signed);
      return s.verify(sig);
    } catch (GeneralSecurityException | IllegalArgumentException e) {
      return false;
    }
  }

  private boolean verifyHmac(byte[] signed, byte[] sig) {
    try {
      Mac mac = Mac.getInstance("HmacSHA256");
      mac.init(new SecretKeySpec(devSecret, "HmacSHA256"));
      return MessageDigest.isEqual(mac.doFinal(signed), sig);
    } catch (GeneralSecurityException e) {
      return false;
    }
  }

  /** JOSE 的 ES256 签名是 R||S 各 32 字节,JCA 需要 DER。 */
  static byte[] joseToDer(byte[] jose) {
    if (jose.length != 64) {
      throw new IllegalArgumentException("bad ES256 signature length");
    }
    byte[] r = derInt(jose, 0);
    byte[] s = derInt(jose, 32);
    int len = r.length + s.length;
    byte[] seq = new byte[2 + len];
    seq[0] = 0x30;
    seq[1] = (byte) len; // len ≤ 70,单字节长度足够
    System.arraycopy(r, 0, seq, 2, r.length);
    System.arraycopy(s, 0, seq, 2 + r.length, s.length);
    return seq;
  }

  private static byte[] derInt(byte[] src, int off) {
    int start = off;
    int end = off + 32;
    while (start < end - 1 && src[start] == 0) {
      start++;
    }
    boolean pad = (src[start] & 0x80) != 0;
    int n = end - start;
    byte[] out = new byte[2 + (pad ? 1 : 0) + n];
    out[0] = 0x02;
    out[1] = (byte) (n + (pad ? 1 : 0));
    System.arraycopy(src, start, out, 2 + (pad ? 1 : 0), n);
    return out;
  }

  private static JsonNode decodeJson(String b64) {
    try {
      JsonNode n = JSON.readTree(decode(b64));
      if (n == null || !n.isObject()) {
        throw new AuthException("malformed");
      }
      return n;
    } catch (java.io.IOException e) {
      throw new AuthException("malformed");
    }
  }

  private static byte[] decode(String b64) {
    try {
      return Base64.getUrlDecoder().decode(b64);
    } catch (IllegalArgumentException e) {
      throw new AuthException("malformed");
    }
  }

  private static String text(JsonNode n, String f) {
    JsonNode v = n.get(f);
    return v != null && v.isTextual() ? v.asText() : null;
  }
}
