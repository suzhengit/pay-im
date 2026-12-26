# 故障与恢复(混沌)验证

`./run.sh` 用 `deploy/docker-compose.yml` + `docker-compose.chaos.yml` 起全套(项目名 `payim-chaos`,宿主机端口 35432/36379/34222/38222/38080/38081,与 `e2e/` 的 2xxxx 不冲突),
再运行 Rust 编写的注入/校验程序 `src/main.rs`,结束后 `down -v`(只清理本项目)。报告见 `docs/chaos-report.md`。

```bash
export PATH=/opt/homebrew/bin:$PATH DOCKER_HOST=unix:///Users/suzheng/.colima/default/docker.sock
e2e-chaos/run.sh          # 全部 7 个场景
e2e-chaos/run.sh 2 4      # 只跑场景 2 和 4
KEEP=1 e2e-chaos/run.sh   # 结束后保留环境
SKIP_UP=1 e2e-chaos/run.sh 4   # 复用已起的环境(注意:同一环境重复跑会累积数据)
BUILD=1 e2e-chaos/run.sh  # 改了服务代码后重建镜像
```

场景:1 重启后数据保留;2 NATS 宕机恢复;3 Redis 丢失;4 PG 短暂不可用;5 创建红包中途 kill -9;6 JWT ES256/RS256 公钥模式;7 优雅关闭(SIGTERM)。

覆盖层文件:`docker-compose.jwt.yml`(场景 6,需要 `CHAOS_DIR`,由 run.sh 设置)、`docker-compose.nonats.yml`(场景 7 对照组)。
密钥对由 run.sh 用 openssl 生成到 `.keys/`(已被 `.gitignore` 忽略,不提交)。
镜像:`docker-compose.chaos.yml` 固定镜像名 `payim-chaos-*`,不加 `BUILD=1` 时复用本机已有镜像(首次可 `docker tag payim-e2e-im-server payim-chaos-im-server` 省去冷构建)。
