import { avatarColor } from '../format';

export default function Avatar({ uid, name, size = 40 }: { uid: number; name: string; size?: number }) {
  return (
    <div className="avatar" style={{ background: avatarColor(uid), width: size, height: size, fontSize: size * 0.42 }}>
      {name.slice(0, 1).toUpperCase()}
    </div>
  );
}
