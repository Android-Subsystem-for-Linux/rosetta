import "./polyfill";
import type { MessageType } from "@protobuf-ts/runtime";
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

const CAMEL = /_([a-z])/g;

function camelKey(key: string): string {
  return key.replace(CAMEL, (_, ch: string) => ch.toUpperCase());
}

function snakeKey(key: string): string {
  return key.replace(/[A-Z]/g, (ch) => "_" + ch.toLowerCase());
}

function isBytes(value: unknown): value is Uint8Array {
  return value instanceof Uint8Array;
}

function toWire(value: unknown): unknown {
  if (Array.isArray(value)) {
    return value.map(toWire);
  }
  if (value === null || typeof value !== "object" || isBytes(value)) {
    return value;
  }
  const out: Record<string, unknown> = {};
  for (const [key, item] of Object.entries(value as Record<string, unknown>)) {
    out[camelKey(key)] = toWire(item);
  }
  return out;
}

function fromWire(value: unknown): unknown {
  if (Array.isArray(value)) {
    return value.map(fromWire);
  }
  if (value === null || typeof value !== "object" || isBytes(value)) {
    return value;
  }
  const out: Record<string, unknown> = {};
  for (const [key, item] of Object.entries(value as Record<string, unknown>)) {
    out[snakeKey(key)] = fromWire(item);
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
  const wire = toWire(value) as Record<string, unknown>;
  // 生成的类把 oneof 收进以组名为键的对象里；调用方只给出被选中的成员。
  for (const field of type.fields) {
    const group = field.oneof;
    if (group === undefined || wire[field.localName] === undefined) {
      continue;
    }
    wire[group] = { oneofKind: field.localName, [field.localName]: wire[field.localName] };
    delete wire[field.localName];
  }
  return type.toBinary(type.create(wire));
}

export function decode(name: string, bytes: Uint8Array): Message {
  const type = lookup(name);
  const message = type.fromBinary(bytes);
  const object = fromWire(message) as Message;
  // 判别字段放回 .proto 的 oneof 名下，成员本身按字段名摊平，和调用方约定一致。
  for (const field of type.fields) {
    const group = field.oneof;
    if (group === undefined) {
      continue;
    }
    const selected = (message as Record<string, { oneofKind?: string }>)[group]?.oneofKind;
    if (selected !== field.localName) {
      continue;
    }
    object[snakeKey(group)] = field.name;
    const nested = (message as Record<string, Record<string, unknown>>)[group];
    object[snakeKey(field.localName)] = fromWire(nested?.[field.localName]);
  }
  return object;
}

/** 解析二进制 proto；字段不合法时返回 null，由调用方决定回退策略。 */
export function tryDecode(name: string, bytes: Uint8Array): Message | null {
  try {
    return decode(name, bytes);
  } catch {
    return null;
  }
}
