-- 支付单与 IM 消息的唯一绑定(docs/internal-api.md §2.1,docs/im-protocol.md §8.1)。
-- 支付单号 order_no 由红包/转账 id 派生("RP"+红包 id / "TF"+转账 id),本表只记录绑定关系:
--   * order_no 主键:一个支付单只能绑定一条消息;
--   * msg_id 唯一:一条消息只能对应一个支付单。
-- 版本号 21 大于现有最大版本 V20_1,不会产生乱序迁移。
CREATE TABLE pay_order_binding (
    order_no   varchar(64) PRIMARY KEY,
    msg_type   varchar(16) NOT NULL CHECK (msg_type IN ('RED_PACKET', 'TRANSFER')),
    biz_id     bigint      NOT NULL,
    msg_id     bigint      NOT NULL CHECK (msg_id > 0),
    sender_id  bigint      NOT NULL,
    conv_id    varchar(64) NOT NULL,
    bound_at   timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT pay_order_binding_msg_uk UNIQUE (msg_id)
);
