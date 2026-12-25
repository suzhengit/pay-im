# cross-verify

真实跨服务验证:真实 im-server(`IM_STORE=memory`)+ 真实 pay-service(H2)+ 真实 WebSocket 客户端。
创建真实红包/转账 -> 经 WS 发带真实 `pay_order_no` 的消息 -> 验证被接受、重复绑定、他人订单、内容不符被正确拒绝。

```bash
./run.sh            # 构建并启动两个服务,跑验证,最后关闭
```

用到的环境变量:`CARGO_TARGET_DIR`(独立构建目录,默认 `$KIROCREW_SCRATCH/xverify-target`)、`PAY_JAR`(默认 `../../pay-service/target/pay-service-0.1.0-SNAPSHOT.jar`,先 `mvn package`)。
退出码:任一断言失败为 1。
