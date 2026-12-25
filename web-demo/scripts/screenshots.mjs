// 起一个独立的 mock-server + Vite,用本机 Chrome(playwright-core)走一遍演示流程并截图。
import { spawn } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';

const dir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const out = path.join(dir, 'screenshots');
const MOCK = 8797;
const WEB = 5199;

const procs = [
  spawn('node', ['mock-server/server.mjs'], { cwd: dir, env: { ...process.env, MOCK_PORT: String(MOCK) }, stdio: 'ignore' }),
  spawn('npx', ['vite', '--port', String(WEB), '--strictPort'], { cwd: dir, env: { ...process.env, MOCK_URL: `http://127.0.0.1:${MOCK}` }, stdio: 'ignore' }),
];
const cleanup = () => procs.forEach((p) => p.kill('SIGTERM'));

async function waitFor(url) {
  for (let i = 0; i < 60; i++) {
    try {
      if ((await fetch(url)).ok) return;
    } catch { /* 还没起来 */ }
    await new Promise((r) => setTimeout(r, 500));
  }
  throw new Error(`timeout waiting for ${url}`);
}

try {
  await waitFor(`http://127.0.0.1:${MOCK}/health`);
  await waitFor(`http://127.0.0.1:${WEB}/`);
  const browser = await chromium.launch({ channel: 'chrome', headless: true });
  const page = await browser.newPage({ viewport: { width: 1100, height: 720 }, deviceScaleFactor: 2 });
  await page.goto(`http://127.0.0.1:${WEB}/`);
  await page.screenshot({ path: path.join(out, '01-login.png') });

  await page.getByRole('button', { name: '登录' }).click();
  await page.getByText('已连接').waitFor();
  await page.getByText('Carol(演示机器人)').first().click();
  const msgs = page.getByTestId('messages');
  const input = page.getByPlaceholder('输入消息,回车发送');
  await input.fill('你好 Carol');
  await input.press('Enter');
  await msgs.getByText('收到:你好 Carol').waitFor();
  await input.fill('给我发个红包吧');
  await input.press('Enter');
  await msgs.getByText('来自 Carol 的见面红包').waitFor();
  await page.screenshot({ path: path.join(out, '02-chat.png') });

  // 抢红包
  await page.getByTestId('packet').last().click();
  await msgs.getByText(/领取了/).first().waitFor();
  await page.waitForTimeout(300);

  await page.waitForTimeout(2800); // 等 toast 消失
  // 发红包
  await page.getByRole('button', { name: '红包', exact: true }).click();
  await page.getByLabel('金额(元)').fill('66.66');
  await page.getByLabel('祝福语').fill('谢谢你的红包!');
  await page.screenshot({ path: path.join(out, '03-send-redpacket.png') });
  await page.getByRole('button', { name: '塞钱进红包' }).click();
  await msgs.getByText('谢谢老板!红包已收下').waitFor();
  await page.waitForTimeout(400);
  await page.getByText(/领取了你的红包/).waitFor();
  await page.screenshot({ path: path.join(out, '04-redpacket-claimed.png') });
  await browser.close();
  console.log('screenshots saved to', out);
} finally {
  cleanup();
}
