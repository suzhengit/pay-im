package com.payim.pay.redpacket;

/**
 * 领取资格校验:判断 userId 是否有权领取该红包(群红包 = 红包所属群的成员;专属红包 = 指定对象)。
 *
 * <p>红包引擎本身只认 packetId 与 userId,不知道群关系,所以资格必须由接入层提供的实现决定,并且在 <b>扣减库存之前</b> 检查。 生产装配({@link
 * RedPacketConfiguration})要求存在该 Bean,除非显式配置 {@code payim.redpacket.unrestricted-claim=true}。
 */
@FunctionalInterface
public interface ClaimAuthorizer {
  /** 不做限制(仅用于单元测试或显式声明的"任何人可领"场景)。 */
  ClaimAuthorizer ALLOW_ALL = (packetId, userId) -> true;

  boolean mayClaim(long packetId, long userId);

  /** 是否可查看红包详情与领取记录。默认与领取资格相同;实现可放宽(例如单聊红包的发送者能看自己发的)。 */
  default boolean mayView(long packetId, long userId) {
    return mayClaim(packetId, userId);
  }
}
