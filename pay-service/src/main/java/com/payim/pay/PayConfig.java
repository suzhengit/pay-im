package com.payim.pay;

import java.time.Clock;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;

/** 公共配置。 */
@Configuration
public class PayConfig {

  @Bean
  public Clock clock() {
    return Clock.systemUTC();
  }
}
