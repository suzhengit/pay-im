## 改动说明

<!-- 做了什么,为什么。关联 Issue 请写 Closes #编号 -->

## 改动类型

- [ ] Bug 修复
- [ ] 新功能
- [ ] 文档
- [ ] 重构 / 构建 / CI(无行为变化)

## 涉及组件

- [ ] im-server
- [ ] pay-service
- [ ] proto
- [ ] deploy
- [ ] web-demo
- [ ] docs

## 检查清单

- [ ] 提交信息遵循 Conventional Commits(见 CONTRIBUTING.md)
- [ ] 已补充或更新测试
- [ ] im-server:`cargo fmt --all -- --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test --all-features` 通过(未涉及可忽略)
- [ ] pay-service:`mvn -B -ntp verify` 通过(未涉及可忽略)
- [ ] 改动了协议、接口或行为,已同步更新 `docs/`,并运行 `scripts/check-links.sh`
- [ ] 涉及资金逻辑:写接口保持幂等,并已在本地运行 `e2e/run.sh`(或说明原因)
- [ ] 用户可见的变化已写入 CHANGELOG.md 的 Unreleased
- [ ] 没有提交密钥、令牌或真实用户数据

## 测试情况

<!-- 你实际运行了什么命令,结果如何;没跑的请说明 -->
