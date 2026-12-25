import { useState, type FormEvent } from 'react';
import { yuan } from '../format';

interface Props {
  peerName: string;
  balance: number | null;
  onClose: () => void;
  onSubmit: (amountCent: number, greeting: string) => Promise<void>;
}

export default function RedPacketDialog({ peerName, balance, onClose, onSubmit }: Props) {
  const [amount, setAmount] = useState('8.88');
  const [greeting, setGreeting] = useState('恭喜发财,大吉大利');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  const cent = Math.round(Number(amount) * 100);
  const valid = Number.isFinite(cent) && cent >= 1 && cent <= 20000_00;

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (!valid) return setError('金额需在 0.01 ~ 20000 元之间');
    setBusy(true);
    setError('');
    try {
      await onSubmit(cent, greeting);
      onClose();
    } catch (err) {
      setError((err as Error).message);
      setBusy(false);
    }
  };

  return (
    <div className="modal-mask" onClick={onClose}>
      <form className="modal" onClick={(e) => e.stopPropagation()} onSubmit={submit}>
        <h2>发红包给 {peerName}</h2>
        <label>
          金额(元)
          <input value={amount} onChange={(e) => setAmount(e.target.value)} inputMode="decimal" autoFocus />
        </label>
        <label>
          祝福语
          <input value={greeting} maxLength={40} onChange={(e) => setGreeting(e.target.value)} />
        </label>
        <div className="amount-big">¥{valid ? yuan(cent) : '0.00'}</div>
        <div className="muted">钱包余额 {balance === null ? '--' : `¥${yuan(balance)}`}</div>
        {error && <div className="error">{error}</div>}
        <div className="modal-actions">
          <button type="button" className="ghost" onClick={onClose}>
            取消
          </button>
          <button className="red" disabled={busy || !valid}>
            塞钱进红包
          </button>
        </div>
      </form>
    </div>
  );
}
