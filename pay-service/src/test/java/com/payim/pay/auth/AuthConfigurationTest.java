package com.payim.pay.auth;

import static org.assertj.core.api.Assertions.assertThat;

import com.payim.pay.account.SimulatedPaymentChannel;
import java.time.Clock;
import org.junit.jupiter.api.Test;
import org.springframework.boot.test.context.runner.ApplicationContextRunner;

/** SEC-01/SEC-07:鉴权装配默认拒绝;模拟通道默认不装配。 */
class AuthConfigurationTest {
  final ApplicationContextRunner runner =
      new ApplicationContextRunner()
          .withUserConfiguration(AuthConfiguration.class)
          .withBean(Clock.class, Clock::systemUTC);

  @Test
  void refusesToStartWithoutAnyKey() {
    runner.run(
        ctx -> {
          assertThat(ctx).hasFailed();
          assertThat(ctx.getStartupFailure().getMessage() + causes(ctx.getStartupFailure()))
              .contains("no JWT verification key");
        });
  }

  @Test
  void devSecretMustBeLongEnoughAndNotInProd() {
    runner
        .withPropertyValues("payim.auth.dev-hs256-secret=short")
        .run(ctx -> assertThat(ctx).hasFailed());
    runner
        .withPropertyValues(
            "payim.auth.dev-hs256-secret=" + TestTokens.DEV_SECRET, "spring.profiles.active=prod")
        .run(ctx -> assertThat(ctx).hasFailed());
    runner
        .withPropertyValues("payim.auth.dev-hs256-secret=" + TestTokens.DEV_SECRET)
        .run(ctx -> assertThat(ctx).hasNotFailed().hasSingleBean(AuthFilter.class));
  }

  @Test
  void internalKeyMustNotBeWeak() {
    runner
        .withPropertyValues(
            "payim.auth.dev-hs256-secret=" + TestTokens.DEV_SECRET, "payim.internal.api-key=abc")
        .run(ctx -> assertThat(ctx).hasFailed());
  }

  @Test
  void simulatedChannelOnlyWhenExplicitlyEnabled() {
    ApplicationContextRunner r =
        new ApplicationContextRunner().withUserConfiguration(SimulatedPaymentChannel.class);
    r.run(ctx -> assertThat(ctx).doesNotHaveBean(SimulatedPaymentChannel.class));
    r.withPropertyValues("payim.channel.simulated=false")
        .run(ctx -> assertThat(ctx).doesNotHaveBean(SimulatedPaymentChannel.class));
    r.withPropertyValues("payim.channel.simulated=true")
        .run(ctx -> assertThat(ctx).hasSingleBean(SimulatedPaymentChannel.class));
  }

  private static String causes(Throwable t) {
    StringBuilder sb = new StringBuilder();
    for (Throwable c = t; c != null; c = c.getCause()) {
      sb.append(' ').append(c.getMessage());
    }
    return sb.toString();
  }
}
