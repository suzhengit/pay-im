package com.payim.pay.auth;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Clock;
import org.springframework.beans.factory.annotation.Value;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.core.env.Environment;
import org.springframework.core.env.Profiles;

/**
 * 鉴权装配。配置(环境变量见括号):
 *
 * <ul>
 *   <li>{@code payim.auth.public-key-file}(PAY_JWT_PUBLIC_KEY_FILE)或 {@code
 *       payim.auth.public-key-pem}:RS256/ES256 公钥, 与 im-server 的 {@code IM_JWT_PUBLIC_KEY_FILE}
 *       同一把公钥
 *   <li>{@code payim.auth.alg}(PAY_JWT_ALG):ES256(默认)或 RS256
 *   <li>{@code payim.auth.kid}:可选
 *   <li>{@code payim.auth.audience}:默认 payim-pay;令牌 aud 为字符串或数组,包含它即可(同一令牌可同时带 payim-im)
 *   <li>{@code payim.auth.max-ttl-seconds}:令牌最长有效期,默认 24h
 *   <li>{@code payim.auth.dev-hs256-secret}(PAY_JWT_DEV_HS256_SECRET):仅开发,≥32 字节,prod profile 下启动失败
 *   <li>{@code payim.internal.api-key}(PAY_INTERNAL_KEY):/internal/** 的服务间密钥,≥16 字符,未设置则内部接口全部拒绝
 * </ul>
 *
 * 没有配置任何验签密钥时启动失败(默认拒绝,而不是默认放行)。
 */
@Configuration(proxyBeanMethods = false)
public class AuthConfiguration {

  @Bean
  JwtVerifier jwtVerifier(
      Environment env,
      Clock clock,
      @Value("${payim.auth.public-key-file:}") String keyFile,
      @Value("${payim.auth.public-key-pem:}") String keyPem,
      @Value("${payim.auth.alg:ES256}") String alg,
      @Value("${payim.auth.kid:}") String kid,
      @Value("${payim.auth.audience:payim-pay}") String audience,
      @Value("${payim.auth.max-ttl-seconds:86400}") long maxTtl,
      @Value("${payim.auth.dev-hs256-secret:}") String devSecret) {
    java.security.PublicKey key = null;
    String pem = keyPem;
    if (pem.isBlank() && !keyFile.isBlank()) {
      try {
        pem = Files.readString(Path.of(keyFile), StandardCharsets.UTF_8);
      } catch (java.io.IOException e) {
        throw new IllegalStateException("cannot read payim.auth.public-key-file: " + keyFile, e);
      }
    }
    if (!pem.isBlank()) {
      key = JwtVerifier.parsePublicKey(pem, alg);
    }
    if (!devSecret.isBlank()) {
      if (env.acceptsProfiles(Profiles.of("prod"))) {
        throw new IllegalStateException("payim.auth.dev-hs256-secret must not be set in prod");
      }
      if (devSecret.getBytes(StandardCharsets.UTF_8).length < 32) {
        throw new IllegalStateException("payim.auth.dev-hs256-secret must be at least 32 bytes");
      }
    }
    if (key == null && devSecret.isBlank()) {
      throw new IllegalStateException(
          "no JWT verification key: set payim.auth.public-key-file (PAY_JWT_PUBLIC_KEY_FILE) "
              + "or payim.auth.public-key-pem; refusing to start without authentication");
    }
    if (maxTtl <= 0) {
      throw new IllegalStateException("payim.auth.max-ttl-seconds must be positive");
    }
    return new JwtVerifier(
        key,
        alg,
        kid,
        devSecret.isBlank() ? null : devSecret.getBytes(StandardCharsets.UTF_8),
        audience,
        maxTtl,
        clock);
  }

  @Bean
  AuthFilter authFilter(JwtVerifier verifier, @Value("${payim.internal.api-key:}") String key) {
    if (!key.isBlank() && key.length() < 16) {
      throw new IllegalStateException("payim.internal.api-key must be at least 16 characters");
    }
    return new AuthFilter(verifier, key);
  }
}
