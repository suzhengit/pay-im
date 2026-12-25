import { useState, type FormEvent } from 'react';
import { authenticate } from '../api';
import type { Session } from '../types';

export default function Login({ onDone }: { onDone: (s: Session) => void }) {
  const [mode, setMode] = useState<'login' | 'register'>('login');
  const [username, setUsername] = useState('alice');
  const [password, setPassword] = useState('123456');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError('');
    try {
      onDone(await authenticate(mode, username.trim(), password));
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="login-wrap">
      <form className="login-card" onSubmit={submit}>
        <div className="brand">
          <span className="brand-mark">¥</span>
          <div>
            <h1>PayIM</h1>
            <p>即时通讯 + 红包支付 演示客户端</p>
          </div>
        </div>
        <label>
          用户名
          <input value={username} onChange={(e) => setUsername(e.target.value)} autoComplete="username" />
        </label>
        <label>
          密码
          <input type="password" value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="current-password" />
        </label>
        {error && <div className="error">{error}</div>}
        <button className="primary" disabled={busy}>
          {mode === 'login' ? '登录' : '注册并登录'}
        </button>
        <div className="login-foot">
          <button type="button" className="link" onClick={() => setMode(mode === 'login' ? 'register' : 'login')}>
            {mode === 'login' ? '没有账号?注册' : '已有账号?登录'}
          </button>
          <span className="hint">演示账号 alice / bob,密码 123456</span>
        </div>
        <div className="mock-tag">演示模式:账号、好友、红包接口为 mock</div>
      </form>
    </div>
  );
}
