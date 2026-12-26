package com.payim.pay;

import java.time.Clock;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.scheduling.annotation.EnableScheduling;

/** 公共配置。 */
@Configuration
@EnableScheduling
public class PayConfig {

  @Bean
  public Clock clock() {
    return Clock.systemUTC();
  }
}
