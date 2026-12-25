// 同时启动 mock-server 与 Vite 开发服务器,Ctrl+C 一起退出。
import { spawn } from 'node:child_process';

const run = (cmd, args) => spawn(cmd, args, { stdio: 'inherit', shell: false });
const procs = [run('node', ['mock-server/server.mjs']), run('npx', ['vite'])];
const stop = () => procs.forEach((p) => p.kill('SIGTERM'));
process.on('SIGINT', stop);
process.on('SIGTERM', stop);
procs.forEach((p) => p.on('exit', stop));
