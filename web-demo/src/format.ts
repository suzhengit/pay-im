export const yuan = (cent: number) => (cent / 100).toFixed(2);

export const convIdOf = (a: number, b: number) => `s:${Math.min(a, b)}:${Math.max(a, b)}`;

export const hhmm = (ms: number) =>
  new Date(ms).toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false });

export const avatarColor = (uid: number) => `hsl(${(uid * 47) % 360} 45% 48%)`;
