package com.payim.pay.redpacket;

import static org.assertj.core.api.Assertions.assertThat;
import static org.mockito.ArgumentMatchers.any;
import static org.mockito.ArgumentMatchers.anyList;
import static org.mockito.Mockito.mock;
import static org.mockito.Mockito.verify;
import static org.mockito.Mockito.when;

import java.time.Duration;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;
import org.springframework.data.redis.core.StringRedisTemplate;
import org.springframework.data.redis.core.script.RedisScript;

/** 本机无 Redis:只验证键、参数与结果解析;Lua 语义由 InMemoryClaimStock 的同语义测试覆盖(见设计文档未验证项)。 */
class RedisClaimStockTest {
  @Test
  @SuppressWarnings({"unchecked", "rawtypes"})
  void claimMapsScriptResult() {
    StringRedisTemplate t = mock(StringRedisTemplate.class);
    when(t.execute(any(RedisScript.class), anyList(), any(Object[].class)))
        .thenReturn(List.of(0L, 345L));
    RedisClaimStock s = new RedisClaimStock(t, Duration.ofHours(1));
    ClaimStock.Outcome o = s.tryClaim(9, 77);
    assertThat(o.status()).isEqualTo(ClaimStock.Status.OK);
    assertThat(o.amount()).isEqualTo(345);
    verify(t)
        .execute(
            any(RedisScript.class),
            org.mockito.ArgumentMatchers.eq(List.of("rp:{9}:q", "rp:{9}:c")),
            org.mockito.ArgumentMatchers.eq("77"));
  }

  @Test
  @SuppressWarnings({"unchecked", "rawtypes"})
  void missingStatus() {
    StringRedisTemplate t = mock(StringRedisTemplate.class);
    when(t.execute(any(RedisScript.class), anyList(), any(Object[].class)))
        .thenReturn(List.of(3L, 0L));
    assertThat(new RedisClaimStock(t, Duration.ofHours(1)).tryClaim(1, 1).status())
        .isEqualTo(ClaimStock.Status.MISSING);
  }

  @Test
  void loadWithEmptyDoesNothing() {
    StringRedisTemplate t = mock(StringRedisTemplate.class);
    new RedisClaimStock(t, Duration.ofHours(1)).loadIfAbsent(1, List.of(), Map.of());
    org.mockito.Mockito.verifyNoInteractions(t);
  }

  @Test
  void scriptsAreAtomicSingleEvals() {
    assertThat(RedisClaimStock.CLAIM_LUA).contains("LPOP").contains("HSET").contains("HGET");
    assertThat(RedisClaimStock.ROLLBACK_LUA).contains("RPUSH").contains("HDEL");
    assertThat(RedisClaimStock.LOAD_LUA).contains("EXISTS").contains("EXPIRE");
  }
}
