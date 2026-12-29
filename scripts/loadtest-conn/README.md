# loadtest-conn

WebSocket 连接压测:开 N 个连接,鉴权(HS256 开发令牌),按间隔发 Ping,输出成功率、握手延迟分位、掉线数。

```bash
# 1. 服务端(开发模式密钥,生产禁用)
ulimit -n 200000
IM_JWT_DEV_HS256_SECRET=loadtest IM_HTTP_ADDR=127.0.0.1:18080 ../../im-server/target/release/im-server

# 2. 压测
cargo run --release -- --url ws://127.0.0.1:18080/ws --connections 10000 \
  --ramp-per-sec 2000 --hold-secs 30 --ping-secs 25 --secret loadtest
```

参数:`--connections` `--ramp-per-sec` `--hold-secs` `--ping-secs` `--uid-base` `--platform` `--bind-ips`。
退出码:有连接失败/鉴权失败/掉线则为 1。

## 压 10 万连接

- 客户端到同一 `ip:port` 受临时端口限制(macOS ≈ 1.6 万,Linux ≈ 2.8 万),需 `--bind-ips` 多源 IP
  (Linux 整个 127/8 可用;macOS 先 `sudo ifconfig lo0 alias 127.0.0.N`)或多台压测机。
- 两端 `ulimit -n` ≥ 20 万;Linux 调 `net.core.somaxconn`、`net.ipv4.ip_local_port_range`、`fs.file-max`。
- 观察:`curl :18080/metrics | grep im_online_connections`,并用 `ps`/`top` 看服务端 RSS,
  对照 `im-server/src/gateway/registry.rs` 头部的容量估算(≈ 6~8 KiB/连接;实测约 17 KB/连接,见下)。

## 已验证

2026-12-25 在开发机(macOS,release 构建,单一源 IP)10000 连接、2000/s 爬升:全部鉴权成功,
0 失败/0 掉线,握手+鉴权 p50 0.4ms / p99 5.6ms,约 4.2 万次 Pong。10 万连接与 RSS 未实测。

2026-12-29 在 Colima 虚拟机(4 vCPU / 6 GB)里用 2 个客户端容器实测 10 万连接:100% 鉴权成功、保持 30 s 0 掉线,
im-server RSS 1.63 GiB(约 17 KB/连接);15 万连接时虚拟机内存不足,im-server 被 OOM 杀掉。
逐级数据与方法见 [docs/performance-report.md §2](../../docs/performance-report.md),一键脚本 `bench/scripts/conn-ramp.sh`。
