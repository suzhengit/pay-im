package com.payim.pay.account;

import static org.assertj.core.api.Assertions.assertThat;

import java.lang.reflect.Method;
import java.util.List;
import org.junit.jupiter.api.Test;
import org.springframework.transaction.annotation.Transactional;

/**
 * 回归(真实 PostgreSQL 上发现):接口默认方法 freezeToEscrow/releaseFromEscrow 必须在实现类里覆盖并带 {@code @Transactional}。
 * 否则经代理调用时没有事务,借贷平衡的 DEFERRED 约束触发器会在第一条分录处报 unbalanced。H2 没有触发器,不看注解就测不出来。
 */
class LedgerTransactionalContractTest {
  @Test
  void everyPublicWriteMethodOfLedgerServiceImplRunsInTransaction() throws Exception {
    for (String name : List.of("freezeToEscrow", "releaseFromEscrow")) {
      Method m =
          LedgerServiceImpl.class.getMethod(
              name, String.class, String.class, long.class, long.class, long.class, long.class);
      assertThat(m.getDeclaringClass())
          .as(name + " must be overridden")
          .isEqualTo(LedgerServiceImpl.class);
      assertThat(m.isAnnotationPresent(Transactional.class)).as(name).isTrue();
    }
    for (String name :
        List.of("post", "transfer", "reverse", "ensureAccount", "ensureUserAccount")) {
      boolean found = false;
      for (Method m : LedgerServiceImpl.class.getDeclaredMethods()) {
        if (m.getName().equals(name) && java.lang.reflect.Modifier.isPublic(m.getModifiers())) {
          found = true;
          assertThat(m.isAnnotationPresent(Transactional.class)).as(name).isTrue();
        }
      }
      assertThat(found).as(name).isTrue();
    }
  }
}
