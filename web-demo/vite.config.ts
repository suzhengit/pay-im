import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

// 默认把 /api 和 /ws 代理到本地 mock-server;要直连真实 im-server,设置 VITE_WS_URL。
const mock = process.env.MOCK_URL ?? 'http://127.0.0.1:8787';

export default defineConfig({
  plugins: [react()],
  server: {
    host: '127.0.0.1',
    port: 5173,
    // 共用仓库根目录的 proto/im.proto
    fs: { allow: ['..'] },
    proxy: {
      '/api': mock,
      '/ws': { target: mock, ws: true },
    },
  },
});
