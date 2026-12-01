import "./polyfill";
import { RepeatType, type FieldInfo, type MessageType } from "@protobuf-ts/runtime";
import { AttachResult, DownFrame, Start, UpFrame } from "../build/generated/proto/rosetta/runsc/runsc";
import { TraceSessionConfig } from "../build/generated/proto/rosetta/hosted/trace";
import { SandboxOptions } from "../build/generated/proto/sandboxexec/proto/sandbox_options";

export type Message = Record<string, unknown>;

// 协议代码按 .proto 的字段名书写；生成的类用 camelCase，边界上转换一次。
const registry: Record<string, MessageType<object>> = {
  "rosetta.runsc.Start": Start as unknown as MessageType<object>,
  "rosetta.runsc.UpFrame": UpFrame as unknown as MessageType<object>,
  "rosetta.runsc.DownFrame": DownFrame as unknown as MessageType<object>,
  "rosetta.runsc.AttachResult": AttachResult as unknown as MessageType<object>,
  "rosetta.hosted.TraceSessionConfig": TraceSessionConfig as unknown as MessageType<object>,
  "cloud_gvisor_sandboxexec.SandboxOptions": SandboxOptions as unknown as MessageType<object>,
};

function snakeKey(key: string): string {
  return key.replace(/[A-Z]/g, (ch) => "_" + ch.toLowerCase());
}

function isMessageType(value: unknown): value is MessageType<object> {
  return typeof value === "object" && value !== null && "fields" in value;
}

// 标量字段的 T 是 ScalarType 数值，只有 message 字段的 T 才是返回 MessageType 的函数。
function nestedType(field: FieldInfo): MessageType<object> | null {
  if (field.kind !== "message") {
    return null;
  }
  const resolved = (field.T as () => unknown)();
  return isMessageType(resolved) ? resolved : null;
}

function encodeSingle(field: FieldInfo, value: unknown): unknown {
  const nested = nestedType(field);
  return nested === null ? value : encodeMessage(nested, value as Message);
}

function encodeField(field: FieldInfo, value: unknown): unknown {
  if (field.repeat !== RepeatType.NO) {
    return (value as unknown[]).map((item) => encodeSingle(field, item));
  }
  return encodeSingle(field, value);
}

// 按 MessageType 逐层生成 protobuf-ts 期望的形状：字段名用 camelCase，
// oneof 收进以组名为键的对象；嵌套消息同样处理，否则内层字段会被丢掉。
function encodeMessage(type: MessageType<object>, value: Message): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const field of type.fields) {
    const raw = value[field.name] ?? value[field.localName];
    if (raw === undefined || raw === null) {
      continue;
    }
    out[field.localName] = encodeField(field, raw);
  }
  for (const field of type.fields) {
    const group = field.oneof;
    if (group === undefined || out[field.localName] === undefined) {
      continue;
    }
    out[group] = { oneofKind: field.localName, [field.localName]: out[field.localName] };
    delete out[field.localName];
  }
  return out;
}

function decodeSingle(field: FieldInfo, value: unknown): unknown {
  const nested = nestedType(field);
  return nested === null ? value : decodeMessage(nested, value as Record<string, unknown>);
}

function decodeField(field: FieldInfo, value: unknown): unknown {
  if (field.repeat !== RepeatType.NO) {
    return (value as unknown[]).map((item) => decodeSingle(field, item));
  }
  return decodeSingle(field, value);
}

function decodeMessage(type: MessageType<object>, message: Record<string, unknown>): Message {
  const out: Message = {};
  for (const field of type.fields) {
    const group = field.oneof;
    if (group !== undefined) {
      const selected = (message[group] as { oneofKind?: string } | undefined)?.oneofKind;
      if (selected !== field.localName) {
        continue;
      }
      // 判别字段放回 .proto 的 oneof 名下，成员摊平，和调用方约定一致。
      out[snakeKey(group)] = field.name;
      const nested = (message[group] as Record<string, unknown>)[field.localName];
      out[field.name] = decodeField(field, nested);
      continue;
    }
    const raw = message[field.localName];
    if (raw === undefined) {
      continue;
    }
    out[field.name] = decodeField(field, raw);
  }
  return out;
}

export function lookup(name: string): MessageType<object> {
  const type = registry[name];
  if (type === undefined) {
    throw new Error(`unknown message ${name}`);
  }
  return type;
}

export function encode(name: string, value: Message): Uint8Array {
  const type = lookup(name);
  return type.toBinary(type.create(encodeMessage(type, value)));
}

export function decode(name: string, bytes: Uint8Array): Message {
  const type = lookup(name);
  const message = type.fromBinary(bytes) as unknown as Record<string, unknown>;
  return decodeMessage(type, message);
}

/** 解析二进制 proto；字段不合法时返回 null，由调用方决定回退策略。 */
export function tryDecode(name: string, bytes: Uint8Array): Message | null {
  try {
    return decode(name, bytes);
  } catch {
    return null;
  }
}
