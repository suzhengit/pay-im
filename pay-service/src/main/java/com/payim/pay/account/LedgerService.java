package com.payim.pay.account;

import java.util.Optional;

/**
 * 复式账本公共服务。所有资金变动只能经由本接口,业务代码不得直接改 account.balance。
 *
 * <p>约定:
 *
 * <ul>
 *   <li>金额一律为最小货币单位(分)的 long,必须为正;溢出抛 {@link InvalidAmountException}。
 *   <li>每个写方法都带幂等键。同键同内容重放返回首次的凭证 id,不重复记账;同键不同内容抛 {@link IdempotencyConflictException}。
 *   <li>方法加入调用方已有事务(REQUIRED),无事务时自建。调用方应把业务单据写入与记账放在同一事务里。
 *   <li>余额不足抛 {@link InsufficientBalanceException},整个事务应回滚。
 * </ul>
 */
public interface LedgerService {

  /** 取或建用户账户(幂等),返回账户 id。 */
  long ensureUserAccount(long userId);

  /** 取或建某类账户(如红包中间户 RP_ESCROW、转账中间户 TRF_ESCROW),返回账户 id。 */
  long ensureAccount(AccountType type, long ownerId);

  /** 手续费户 id(固定 2)。 */
  long feeAccountId();

  /** 外部清算户 id(固定 1,模拟通道)。 */
  long clearingAccountId();

  /** 通用记账。 */
  long post(PostingRequest request);

  /** 转移:从 {@code fromAccount} 扣 amount,入 {@code toAccount}。两个账户均为负债类(如用户/中间户)时的常用形态。 */
  long transfer(
      String idemKey, String bizType, long bizId, long fromAccount, long toAccount, long amount);

  /**
   * 冻结/转移到中间户:用户余额 -> 中间户,等价于 {@link #transfer}。发红包、发起转账时使用,中间户余额即冻结额。 余额不足抛 {@link
   * InsufficientBalanceException}。
   */
  default long freezeToEscrow(
      String idemKey,
      String bizType,
      long bizId,
      long userAccount,
      long escrowAccount,
      long amount) {
    return transfer(idemKey, bizType, bizId, userAccount, escrowAccount, amount);
  }

  /** 从中间户释放给用户(领取/退回),等价于 {@link #transfer}。 */
  default long releaseFromEscrow(
      String idemKey,
      String bizType,
      long bizId,
      long escrowAccount,
      long userAccount,
      long amount) {
    return transfer(idemKey, bizType, bizId, escrowAccount, userAccount, amount);
  }

  /** 冲正:生成借贷对调的新凭证,一笔凭证只能被冲正一次。 */
  long reverse(long journalId, String memo);

  /** 查询账户余额(分)。账户不存在返回 empty。 */
  Optional<Long> balanceOf(long accountId);

  /** 查询用户余额;无账户视为 0。 */
  long userBalance(long userId);
}
