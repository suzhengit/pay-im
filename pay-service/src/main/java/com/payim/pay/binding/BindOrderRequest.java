package com.payim.pay.binding;

import com.fasterxml.jackson.annotation.JsonProperty;
import jakarta.validation.constraints.NotBlank;
import jakarta.validation.constraints.NotNull;
import jakarta.validation.constraints.Pattern;
import jakarta.validation.constraints.Positive;
import jakarta.validation.constraints.PositiveOrZero;
import jakarta.validation.constraints.Size;

/** im-server 发来的绑定请求体(snake_case,字段与 im-server 的 {@code BindRequest} 一一对应)。 */
public record BindOrderRequest(
    @JsonProperty("sender_uid") @NotNull @Positive Long senderUid,
    @JsonProperty("msg_id") @NotNull @Positive Long msgId,
    @JsonProperty("conv_id")
        @NotBlank
        @Pattern(regexp = "g:[1-9][0-9]{0,18}|s:[1-9][0-9]{0,18}:[1-9][0-9]{0,18}")
        String convId,
    @JsonProperty("msg_type") @NotNull @Pattern(regexp = "RED_PACKET|TRANSFER") String msgType,
    @JsonProperty("biz_id") @NotBlank @Size(max = 64) String bizId,
    @JsonProperty("kind") String kind,
    @JsonProperty("total_count") @NotNull @Positive Integer totalCount,
    @JsonProperty("total_amount_cent") @NotNull @Positive Long totalAmountCent,
    @JsonProperty("currency") String currency,
    @JsonProperty("to_uid") @NotNull @PositiveOrZero Long toUid,
    @JsonProperty("expire_at_ms") Long expireAtMs) {}
