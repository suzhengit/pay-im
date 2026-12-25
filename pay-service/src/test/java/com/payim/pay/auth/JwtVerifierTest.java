package com.payim.pay.auth;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import java.nio.charset.StandardCharsets;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.spec.ECGenParameterSpec;
import java.time.Clock;
import java.time.Instant;
import java.time.ZoneOffset;
import java.util.Base64;
import java.util.Map;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;

/** SEC-01/SEC-05:JWT 验签的正反例。ES256/RS256 与 im-server 同一方案。 */
class JwtVerifierTest {
  static KeyPair ec;
  static KeyPair otherEc;
  static KeyPair rsa;
  static final Clock CLOCK = Clock.system(ZoneOffset.UTC);

  @BeforeAll
  static void keys() throws Exception {
    KeyPairGenerator g = KeyPairGenerator.getInstance("EC");
    g.initialize(new ECGenParameterSpec("secp256r1"));
    ec = g.generateKeyPair();
    otherEc = g.generateKeyPair();
    KeyPairGenerator r = KeyPairGenerator.getInstance("RSA");
    r.initialize(2048);
    rsa = r.generateKeyPair();
  }

  static long now() {
    return Instant.now().getEpochSecond();
  }

  static JwtVerifier es256() {
    return new JwtVerifier(ec.getPublic(), "ES256", "k1", null, "payim-pay", 86_400, CLOCK);
  }

  static Map<String, Object> ok(long uid) {
    return TestTokens.claims(uid, now() + 600, "payim-pay");
  }

  @Test
  void es256ValidTokenYieldsUid() {
    assertThat(es256().verify(TestTokens.es256(ec.getPrivate(), "k1", ok(42)))).isEqualTo(42);
    // 多次(R/S 前导零与高位补零的随机分支)
    for (int i = 0; i < 200; i++) {
      assertThat(es256().verify(TestTokens.es256(ec.getPrivate(), null, ok(7)))).isEqualTo(7);
    }
  }

  @Test
  void rs256ValidTokenYieldsUid() {
    JwtVerifier v =
        new JwtVerifier(rsa.getPublic(), "RS256", null, null, "payim-pay", 86_400, CLOCK);
    assertThat(v.verify(TestTokens.rs256(rsa.getPrivate(), null, ok(9)))).isEqualTo(9);
  }

  @Test
  void pemKeyRoundTrip() {
    String pem =
        "-----BEGIN PUBLIC KEY-----\n"
            + Base64.getMimeEncoder(64, "\n".getBytes()).encodeToString(ec.getPublic().getEncoded())
            + "\n-----END PUBLIC KEY-----\n";
    JwtVerifier v =
        new JwtVerifier(
            JwtVerifier.parsePublicKey(pem, "ES256"),
            "ES256",
            null,
            null,
            "payim-pay",
            86_400,
            CLOCK);
    assertThat(v.verify(TestTokens.es256(ec.getPrivate(), null, ok(5)))).isEqualTo(5);
  }

  @Test
  void audienceMayBeStringOrArrayButMustContainService() {
    JwtVerifier v = es256();
    var both = TestTokens.claims(3, now() + 60, java.util.List.of("payim-im", "payim-pay"));
    assertThat(v.verify(TestTokens.es256(ec.getPrivate(), null, both))).isEqualTo(3);
    var imOnly = TestTokens.claims(3, now() + 60, "payim-im");
    assertThatThrownBy(() -> v.verify(TestTokens.es256(ec.getPrivate(), null, imOnly)))
        .isInstanceOf(AuthException.class);
    var none = TestTokens.claims(3, now() + 60, null);
    assertThatThrownBy(() -> v.verify(TestTokens.es256(ec.getPrivate(), null, none)))
        .isInstanceOf(AuthException.class);
  }

  @Test
  void rejectsForgedSignatureAndWrongKey() {
    JwtVerifier v = es256();
    String other = TestTokens.es256(otherEc.getPrivate(), "k1", ok(1));
    assertThatThrownBy(() -> v.verify(other)).isInstanceOf(AuthException.class);
    String good = TestTokens.es256(ec.getPrivate(), "k1", ok(1));
    // 改 payload 为别的 uid,签名不变。
    String[] p = good.split("\\.");
    String forgedPayload =
        Base64.getUrlEncoder()
            .withoutPadding()
            .encodeToString(
                new String(Base64.getUrlDecoder().decode(p[1]), StandardCharsets.UTF_8)
                    .replace("\"1\"", "\"2\"")
                    .getBytes(StandardCharsets.UTF_8));
    assertThat(forgedPayload).isNotEqualTo(p[1]);
    assertThatThrownBy(() -> v.verify(p[0] + "." + forgedPayload + "." + p[2]))
        .isInstanceOf(AuthException.class);
  }

  @Test
  void algNoneIsRejected() {
    assertThatThrownBy(() -> es256().verify(TestTokens.none(ok(1))))
        .isInstanceOf(AuthException.class);
    // 带空签名段的变体
    assertThatThrownBy(() -> es256().verify(TestTokens.none(ok(1)) + "x"))
        .isInstanceOf(AuthException.class);
  }

  @Test
  void algorithmConfusionHs256SignedWithPublicKeyIsRejected() {
    // 经典攻击:把公钥当 HMAC 密钥签 HS256。只配了公钥时 HS256 一律不接受。
    String forged = TestTokens.hs256(ec.getPublic().getEncoded(), ok(1));
    assertThatThrownBy(() -> es256().verify(forged)).isInstanceOf(AuthException.class);
    String forged2 = TestTokens.hs256("any".getBytes(StandardCharsets.UTF_8), ok(1));
    assertThatThrownBy(() -> es256().verify(forged2)).isInstanceOf(AuthException.class);
  }

  @Test
  void rs256TokenRejectedWhenEs256Configured() {
    String t = TestTokens.rs256(rsa.getPrivate(), null, ok(1));
    assertThatThrownBy(() -> es256().verify(t)).isInstanceOf(AuthException.class);
  }

  @Test
  void expiryTtlAndNotBefore() {
    JwtVerifier v = es256();
    var expired = TestTokens.claims(1, now() - 60, "payim-pay");
    assertThatThrownBy(() -> v.verify(TestTokens.es256(ec.getPrivate(), null, expired)))
        .hasMessageContaining("expired");
    var forever = TestTokens.claims(1, now() + 10L * 365 * 86_400, "payim-pay");
    assertThatThrownBy(() -> v.verify(TestTokens.es256(ec.getPrivate(), null, forever)))
        .hasMessageContaining("ttl");
    var noExp = ok(1);
    noExp.remove("exp");
    assertThatThrownBy(() -> v.verify(TestTokens.es256(ec.getPrivate(), null, noExp)))
        .isInstanceOf(AuthException.class);
    var nbf = ok(1);
    nbf.put("nbf", now() + 300);
    assertThatThrownBy(() -> v.verify(TestTokens.es256(ec.getPrivate(), null, nbf)))
        .hasMessageContaining("not yet");
  }

  @Test
  void subMustBePositiveIntegerString() {
    JwtVerifier v = es256();
    for (Object sub :
        new Object[] {"0", "-1", "abc", "1.5", "01", " 1", "99999999999999999999", 5, true}) {
      var c = ok(1);
      c.put("sub", sub);
      assertThatThrownBy(() -> v.verify(TestTokens.es256(ec.getPrivate(), null, c)))
          .as("sub=%s", sub)
          .isInstanceOf(AuthException.class);
    }
  }

  @Test
  void unknownKidAndMalformedInputs() {
    JwtVerifier v = es256();
    assertThatThrownBy(() -> v.verify(TestTokens.es256(ec.getPrivate(), "other-kid", ok(1))))
        .isInstanceOf(AuthException.class);
    for (String bad : new String[] {"", "a.b", "a.b.c.d", "...", "x".repeat(5000), "a.b.", null}) {
      assertThatThrownBy(() -> v.verify(bad)).as("%s", bad).isInstanceOf(AuthException.class);
    }
  }

  @Test
  void devHs256OnlyWhenConfigured() {
    JwtVerifier dev =
        new JwtVerifier(
            null,
            null,
            null,
            TestTokens.DEV_SECRET.getBytes(StandardCharsets.UTF_8),
            "payim-pay",
            86_400,
            CLOCK);
    assertThat(dev.verify(TestTokens.userToken(11))).isEqualTo(11);
    assertThatThrownBy(() -> dev.verify(TestTokens.es256(ec.getPrivate(), null, ok(1))))
        .isInstanceOf(AuthException.class);
    assertThatThrownBy(
            () ->
                dev.verify(
                    TestTokens.hs256("wrong-secret-wrong-secret-wrong-secret".getBytes(), ok(1))))
        .isInstanceOf(AuthException.class);
  }
}
