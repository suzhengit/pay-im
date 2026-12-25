package com.payim.pay.redpacket;

import java.time.Duration;
import java.util.ArrayList;
import java.util.Collection;
import java.util.List;
import java.util.Map;
import org.springframework.data.redis.core.StringRedisTemplate;
import org.springframework.data.redis.core.script.DefaultRedisScript;
import org.springframework.data.redis.core.script.RedisScript;

/**
 * {@link ClaimStock} 的 Redis 实现。键:
 *
 * <ul>
 *   <li>{@code rp:{id}:q} list,未领份额
 *   <li>{@code rp:{id}:c} hash,userId -> 已领金额
 * </ul>
 *
 * 三个 Lua 脚本各自在 Redis 内原子执行(两个键用同一 hash tag {@code {id}},集群下落在同一槽)。
 */
public class RedisClaimStock implements ClaimStock {
  /**
   * KEYS[1]=queue KEYS[2]=claimed ARGV[1]=userId。返回 {状态码, 金额}:0 OK, 1 ALREADY, 2 EMPTY, 3 MISSING。
   */
  static final String CLAIM_LUA =
      """
      if redis.call('EXISTS', KEYS[2]) == 0 and redis.call('EXISTS', KEYS[1]) == 0 then
        return {3, 0}
      end
      local got = redis.call('HGET', KEYS[2], ARGV[1])
      if got then return {1, tonumber(got)} end
      local a = redis.call('LPOP', KEYS[1])
      if not a then return {2, 0} end
      redis.call('HSET', KEYS[2], ARGV[1], a)
      return {0, tonumber(a)}
      """;

  /** KEYS[1]=queue KEYS[2]=claimed ARGV[1]=userId ARGV[2]=amount。 */
  static final String ROLLBACK_LUA =
      """
      local got = redis.call('HGET', KEYS[2], ARGV[1])
      if got and got == ARGV[2] then
        redis.call('HDEL', KEYS[2], ARGV[1])
        redis.call('RPUSH', KEYS[1], ARGV[2])
        return 1
      end
      return 0
      """;

  /**
   * KEYS[1]=queue KEYS[2]=claimed ARGV[1]=ttl秒 ARGV[2]=份额数 n,随后 n 个份额,再随后 userId/amount
   * 成对出现。仅当两键都不存在时写入。
   */
  static final String LOAD_LUA =
      """
      if redis.call('EXISTS', KEYS[1]) == 1 or redis.call('EXISTS', KEYS[2]) == 1 then
        return 0
      end
      local n = tonumber(ARGV[2])
      for i = 1, n do redis.call('RPUSH', KEYS[1], ARGV[2 + i]) end
      local i = 3 + n
      while i < #ARGV do
        redis.call('HSET', KEYS[2], ARGV[i], ARGV[i + 1])
        i = i + 2
      end
      redis.call('EXPIRE', KEYS[1], ARGV[1])
      redis.call('EXPIRE', KEYS[2], ARGV[1])
      return 1
      """;

  private final StringRedisTemplate redis;
  private final Duration ttl;
  private final RedisScript<List> claimScript = script(CLAIM_LUA, List.class);
  private final RedisScript<Long> rollbackScript = script(ROLLBACK_LUA, Long.class);
  private final RedisScript<Long> loadScript = script(LOAD_LUA, Long.class);

  public RedisClaimStock(StringRedisTemplate redis, Duration ttl) {
    this.redis = redis;
    this.ttl = ttl;
  }

  private static <T> RedisScript<T> script(String lua, Class<T> type) {
    DefaultRedisScript<T> s = new DefaultRedisScript<>(lua, type);
    return s;
  }

  static String queueKey(long id) {
    return "rp:{" + id + "}:q";
  }

  static String claimedKey(long id) {
    return "rp:{" + id + "}:c";
  }

  private List<String> keys(long id) {
    return List.of(queueKey(id), claimedKey(id));
  }

  @Override
  public void loadIfAbsent(long packetId, Collection<Long> unclaimed, Map<Long, Long> claimed) {
    if (unclaimed.isEmpty() && claimed.isEmpty()) {
      return;
    }
    List<String> args = new ArrayList<>();
    args.add(String.valueOf(Math.max(1, ttl.toSeconds())));
    args.add(String.valueOf(unclaimed.size()));
    unclaimed.forEach(a -> args.add(String.valueOf(a)));
    claimed.forEach(
        (u, a) -> {
          args.add(String.valueOf(u));
          args.add(String.valueOf(a));
        });
    redis.execute(loadScript, keys(packetId), args.toArray());
  }

  @Override
  public Outcome tryClaim(long packetId, long userId) {
    List<?> r = redis.execute(claimScript, keys(packetId), String.valueOf(userId));
    if (r == null || r.size() != 2) {
      throw new IllegalStateException("unexpected redis script result: " + r);
    }
    int code = ((Number) r.get(0)).intValue();
    long amount = ((Number) r.get(1)).longValue();
    return new Outcome(Status.values()[code], amount);
  }

  @Override
  public void rollback(long packetId, long userId, long amount) {
    redis.execute(rollbackScript, keys(packetId), String.valueOf(userId), String.valueOf(amount));
  }

  @Override
  public void remove(long packetId) {
    redis.delete(keys(packetId));
  }
}
