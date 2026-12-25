package com.payim.pay.redpacket;

import com.payim.pay.account.InsertIgnore;
import com.payim.pay.account.LedgerService;
import com.payim.pay.api.RedPacketController;
import com.payim.pay.outbox.PayEventPublisher;
import java.time.Clock;
import java.time.Duration;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.beans.factory.annotation.Value;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.data.redis.core.StringRedisTemplate;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.scheduling.annotation.EnableScheduling;
import org.springframework.transaction.PlatformTransactionManager;
import org.springframework.transaction.support.TransactionTemplate;

/**
 * 红包模块装配,默认关闭。配置:
 *
 * <ul>
 *   <li>{@code payim.redpacket.enabled=true}:开启(红包 HTTP 接口、过期退回定时任务)。
 *   <li>{@code payim.redpacket.stock}:{@code redis}(多实例必须,需应用提供 {@link StringRedisTemplate})或
 *       {@code memory}(单进程内存库存,仅开发/测试;多实例下各实例库存互不可见,数据库兜底仍保证不超发但会有大量无效请求落库)。<b>必须显式设置</b>。
 *   <li>{@code payim.im.base-url} / {@code payim.im.internal-key} / {@code
 *       payim.im.timeout-ms}:im-server 会话成员接口(docs/internal-api.md),用于领取资格(SEC-04)。
 *   <li>{@code payim.redpacket.unrestricted-claim=true}:显式声明"任何人可领",不装配成员校验(不要在生产使用)。
 * </ul>
 *
 * 持久化是 {@link JdbcRedPacketRepository};领取/创建/过期退回的数据库操作与账本、outbox 在同一事务内。
 */
@Configuration(proxyBeanMethods = false)
@ConditionalOnProperty(name = "payim.redpacket.enabled", havingValue = "true")
@EnableScheduling
public class RedPacketConfiguration {

  @Bean
  @ConditionalOnProperty("payim.im.base-url")
  MembershipSource membershipSource(
      @Value("${payim.im.base-url}") String baseUrl,
      @Value("${payim.im.internal-key:}") String key,
      @Value("${payim.im.timeout-ms:2000}") long timeoutMs) {
    return new HttpMembershipSource(baseUrl, key, Duration.ofMillis(timeoutMs));
  }

  @Bean
  RedPacketRepository redPacketRepository(
      JdbcTemplate jdbc, PlatformTransactionManager tm, InsertIgnore insertIgnore) {
    return new JdbcRedPacketRepository(jdbc, tm, insertIgnore);
  }

  @Bean
  LedgerPort redPacketLedgerPort(LedgerService ledger) {
    return new LedgerServiceAdapter(ledger);
  }

  @Bean
  ClaimStock claimStock(
      ObjectProvider<StringRedisTemplate> redis, @Value("${payim.redpacket.stock:}") String mode) {
    return switch (mode) {
      case "redis" ->
          new RedisClaimStock(
              redis.getIfAvailable(
                  () -> {
                    throw new IllegalStateException(
                        "payim.redpacket.stock=redis requires a StringRedisTemplate bean");
                  }),
              Duration.ofDays(2));
      case "memory" -> new InMemoryClaimStock();
      default ->
          throw new IllegalStateException(
              "set payim.redpacket.stock to 'redis' (production) or 'memory' (single process only)");
    };
  }

  @Bean
  ClaimAuthorizer claimAuthorizer(
      RedPacketRepository repo,
      ObjectProvider<MembershipSource> membership,
      @Value("${payim.redpacket.unrestricted-claim:false}") boolean unrestricted) {
    if (unrestricted) {
      return ClaimAuthorizer.ALLOW_ALL;
    }
    // 默认安全:没有成员数据源就不装配红包引擎,避免非群成员也能领。
    MembershipSource src =
        membership.getIfAvailable(
            () -> {
              throw new IllegalStateException(
                  "red packets require a MembershipSource: set payim.im.base-url and "
                      + "payim.im.internal-key, or payim.redpacket.unrestricted-claim=true "
                      + "only if anyone may claim");
            });
    return new MembershipClaimAuthorizer(repo, src);
  }

  @Bean
  RedPacketService redPacketService(
      RedPacketRepository repo,
      LedgerPort ledger,
      ClaimStock stock,
      ClaimAuthorizer authorizer,
      PlatformTransactionManager tm,
      Clock clock,
      ObjectProvider<PayEventPublisher> events) {
    TransactionTemplate tt = new TransactionTemplate(tm);
    return new RedPacketService(repo, ledger, stock, clock)
        .withClaimAuthorizer(authorizer)
        .withTransactions(
            new RedPacketService.TxRunner() {
              @Override
              public <T> T run(java.util.function.Supplier<T> work) {
                return tt.execute(st -> work.get());
              }
            })
        .withEventPublisher(events.getIfAvailable(() -> PayEventPublisher.NOOP));
  }

  @Bean
  RedPacketController redPacketController(
      RedPacketService service, ClaimAuthorizer authorizer, ObjectProvider<MembershipSource> m) {
    // unrestricted-claim 且没有成员数据源时,发红包无法校验会话,用拒绝一切的实现(接口仍可领/查)
    MembershipSource src =
        m.getIfAvailable(
            () ->
                id -> {
                  throw new MembershipSource.MembershipUnavailableException(
                      "no membership source configured");
                });
    return new RedPacketController(service, authorizer, src);
  }

  @Bean
  RedPacketExpiryJob redPacketExpiryJob(RedPacketService service) {
    return new RedPacketExpiryJob(service, 100);
  }
}
