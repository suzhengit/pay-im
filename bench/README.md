# bench/:PayIM 压测

测量对象:im-server(WebSocket 连接、单聊/群聊消息)与 pay-service(转账、红包),环境是 docker-compose
(`deploy/docker-compose.yml` + `bench/docker-compose.perf.yml`),**compose 项目名 `payim-perf`**。
结果、方法与结论见 [docs/performance-report.md](../docs/performance-report.md)。

## 目录

| 路径 | 作用 |
|---|---|
| `payim-bench/` | Rust 压测客户端:`msg`(单聊)、`group`(群聊)、`transfer`、`redpacket` 四个子命令,输出一行 JSON |
| `../scripts/loadtest-conn/` | 连接数压测客户端(只建连/鉴权/心跳) |
| `docker-compose.perf.yml` | 覆盖文件:nofile/somaxconn、`BENCH_*` 可配置项(默认值与 deploy 一致) |
| `Dockerfile.client` / `Dockerfile.pay-local` | 压测客户端镜像 / pay-service 薄镜像(见 build-images.sh) |
| `scripts/*.sh` | `build-images.sh`、`conn-ramp.sh`、`msg-bench.sh`、`pay-bench.sh`;`*.py` 为汇总脚本 |
| `experiments/` | 单项对比实验用的 compose 覆盖文件 |
| `results/` | 原始结果(JSONL / 日志 / 采样) |
| `run-all.sh` | 一键运行全部(`QUICK=1` 冒烟) |

## 前提

- Docker + docker-compose(macOS 上用 Colima;本报告:4 CPU / 6 GB / 40 GB 磁盘)。
- 磁盘:构建镜像需要数 GB 空间(Rust/Maven 构建层)。构建失败先 `docker image prune -f`(只清悬空镜像)。
- 压测流量全部走 docker 网络内部,宿主机端口只是映射。**压测客户端与被测服务共用同一台 4 核虚拟机**,
  数字偏保守且不能直接当作服务器的结果,详见报告「局限」。
- 性能测量必须串行:不要同时跑两个脚本。

## 常用命令

```bash
export DOCKER_HOST=unix://$HOME/.colima/default/docker.sock   # 按你的环境
bench/scripts/build-images.sh                                  # 构建 im-server / pay-service / 客户端镜像
LEVELS="1000 10000 100000" bench/scripts/conn-ramp.sh          # 连接爬升(每级重建 im-server,内存存储)
STORE=postgres FRESH=1 PAIRS=5000 RATES="2000 4000 8000" bench/scripts/msg-bench.sh   # 单聊,PG 存储
STORE=memory PAIRS=5000 RATES="10000 20000 40000" bench/scripts/msg-bench.sh          # 单聊,内存存储
MODE=group GROUPS_N=10 MEMBERS=200 GRATES="20 50 100 200" bench/scripts/msg-bench.sh  # 200 人群扇出
MODES="spread hot-sender hot-receiver" CONCS="8 32 64 128" bench/scripts/pay-bench.sh # 转账 + 红包
bench/run-all.sh                                               # 全部
```

可调环境变量:`BENCH_PAY_POOL`(pay-service 连接池,默认 10)、`BENCH_IM_DB_POOL`(默认 20)、
`BENCH_IM_STORE`、`BENCH_IM_RUST_LOG`、`BENCH_EXTRA_COMPOSE`(追加一个覆盖文件做实验)。

## 汇总结果

```bash
python3 bench/scripts/show-msg.py bench/results/msg/*/results.jsonl
python3 bench/scripts/show-pay.py bench/results/pay/*/results.jsonl
cat bench/results/conn/*/all.jsonl
```

## 注意

- `payim-bench msg` 每次运行生成唯一的 client_msg_id;否则复用同一批 uid 重跑会命中服务端去重,测到的是去重路径。
- 脚本不碰 Colima/代理配置;清理只执行 `docker-compose -p payim-perf down -v`。
