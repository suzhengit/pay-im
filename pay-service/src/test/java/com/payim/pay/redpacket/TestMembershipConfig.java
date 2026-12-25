package com.payim.pay.redpacket;

import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;

/** 所有 SpringBootTest 共用的假会话成员源(生产用 HttpMembershipSource,见 payim.im.base-url)。 */
@Configuration(proxyBeanMethods = false)
public class TestMembershipConfig {
  @Bean
  FakeMembershipSource fakeMembershipSource() {
    return new FakeMembershipSource();
  }
}
