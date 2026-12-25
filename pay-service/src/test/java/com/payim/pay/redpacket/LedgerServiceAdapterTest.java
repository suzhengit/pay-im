package com.payim.pay.redpacket;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;
import static org.mockito.ArgumentMatchers.anyLong;
import static org.mockito.ArgumentMatchers.eq;
import static org.mockito.Mockito.mock;
import static org.mockito.Mockito.verify;
import static org.mockito.Mockito.when;

import com.payim.pay.account.AccountType;
import com.payim.pay.account.InsufficientBalanceException;
import com.payim.pay.account.LedgerService;
import org.junit.jupiter.api.Test;

class LedgerServiceAdapterTest {
  LedgerService ls = mock(LedgerService.class);
  LedgerServiceAdapter adapter = new LedgerServiceAdapter(ls);

  LedgerServiceAdapterTest() {
    when(ls.ensureUserAccount(1)).thenReturn(11L);
    when(ls.ensureUserAccount(2)).thenReturn(22L);
    when(ls.ensureAccount(AccountType.RP_ESCROW, 7)).thenReturn(77L);
  }

  @Test
  void idempotencyKeysFollowLedgerDesign() {
    adapter.freezeToEscrow(7, 1, 500);
    verify(ls).freezeToEscrow("rp:create:7", "RP_CREATE", 7, 11, 77, 500);
    adapter.payFromEscrow(7, 2, 100);
    verify(ls).releaseFromEscrow("rp:claim:7:2", "RP_CLAIM", 7, 77, 22, 100);
    adapter.refundFromEscrow(7, 1, 400);
    verify(ls).releaseFromEscrow("rp:refund:7", "RP_REFUND", 7, 77, 11, 400);
  }

  @Test
  void insufficientBalanceMapsToDomainException() {
    when(ls.freezeToEscrow(
            org.mockito.ArgumentMatchers.anyString(),
            org.mockito.ArgumentMatchers.anyString(),
            anyLong(),
            eq(11L),
            eq(77L),
            anyLong()))
        .thenThrow(mock(InsufficientBalanceException.class));
    assertThatThrownBy(() -> adapter.freezeToEscrow(7, 1, 500))
        .isInstanceOfSatisfying(
            RedPacketException.class,
            e -> assertThat(e.code()).isEqualTo(RedPacketException.Code.INSUFFICIENT_FUNDS));
  }
}
