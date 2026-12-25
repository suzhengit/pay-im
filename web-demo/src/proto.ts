import protobuf from 'protobufjs';
// 与服务端共用仓库根目录的同一份协议定义
import protoSource from '../../proto/im.proto?raw';

const root = protobuf.parse(protoSource).root;
export const Frame = root.lookupType('payim.v1.Frame');

export const MsgType = { TEXT: 1, RED_PACKET: 20, RED_PACKET_EVENT: 22 } as const;
export const ChatType = { SINGLE: 1 } as const;
export const PayEvent = { CLAIMED: 1, FINISHED: 2 } as const;

const toObj = { longs: Number, enums: Number, defaults: true, oneofs: true };

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type AnyFrame = Record<string, any>;

export function encodeFrame(obj: AnyFrame): Uint8Array {
  return Frame.encode(Frame.fromObject(obj)).finish();
}

export function decodeFrame(buf: ArrayBuffer): AnyFrame {
  return Frame.toObject(Frame.decode(new Uint8Array(buf)), toObj);
}
