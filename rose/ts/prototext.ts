import type protobuf from "protobufjs";
import type { Message } from "./proto";

type Type = protobuf.Type;

// protobufjs 的描述符来自 .proto 原文，字段名保持 snake_case。
function fieldOf(type: Type, name: string): protobuf.Field | undefined {
  return (type.fields as Record<string, protobuf.Field>)[name];
}

function snakeCase(name: string): string {
  return name.replace(/[A-Z]/g, (ch) => "_" + ch.toLowerCase());
}

function setField(target: Message, field: protobuf.Field, value: unknown, repeated: boolean): void {
  if (repeated) {
    const list = (target[field.name] as unknown[] | undefined) ?? [];
    list.push(value);
    target[field.name] = list;
    return;
  }
  target[field.name] = value;
}

function scalarOf(field: protobuf.Field, raw: string | number | boolean): unknown {
  if (field.resolvedType instanceof Object && "values" in field.resolvedType) {
    const enums = (field.resolvedType as protobuf.Enum).values as Record<string, number>;
    if (typeof raw === "string") {
      if (enums[raw] === undefined) {
        throw new Error(`unknown enum value ${raw}`);
      }
      return enums[raw];
    }
    return raw;
  }
  switch (field.type) {
    case "string":
      return String(raw);
    case "bool":
      return raw === true || raw === "true";
    case "bytes":
      return typeof raw === "string" ? new Uint8Array(0) : raw;
    default:
      return typeof raw === "number" ? raw : Number(raw);
  }
}

/** textproto（protobuf 文本格式）解析：服务于 sandboxexec --options。 */
export function parseTextProto(type: Type, text: string): Message {
  const tokens = tokenize(text);
  let index = 0;

  const peek = (): string | undefined => tokens[index];
  const take = (): string => {
    const token = tokens[index];
    index += 1;
    return token!;
  };
  const expect = (value: string): void => {
    const token = take();
    if (token !== value) {
      throw new Error(`expected "${value}", got "${token}"`);
    }
  };

  const parseMessage = (current: Type): Message => {
    const out: Message = {};
    for (;;) {
      const token = peek();
      if (token === undefined || token === "}") {
        return out;
      }
      const name = take();
      const field = fieldOf(current, name);
      if (field === undefined) {
        throw new Error(`unknown field "${name}" in ${current.name}`);
      }
      if (peek() === ":") {
        take();
      }
      const nested = field.resolvedType;
      if (nested instanceof Object && "fields" in nested) {
        const open = take();
        if (open !== "{" && open !== "<") {
          throw new Error(`expected message for field "${name}"`);
        }
        const child = parseMessage(nested as Type);
        expect(open === "{" ? "}" : ">");
        setField(out, field, child, field.repeated);
        continue;
      }
      const raw = take();
      let value: string | number | boolean = raw;
      if ((raw.startsWith('"') && raw.endsWith('"')) || (raw.startsWith("'") && raw.endsWith("'"))) {
        value = unescape(raw.slice(1, -1));
      }
      setField(out, field, scalarOf(field, value), field.repeated);
    }
  };

  return parseMessage(type);
}

/** proto3 JSON → 消息：trace 会话配置走这条路径。 */
export function fromJson(type: Type, value: unknown): Message {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    throw new Error(`${type.name}: expected a JSON object`);
  }
  const out: Message = {};
  for (const [key, raw] of Object.entries(value as Record<string, unknown>)) {
    const field = fieldOf(type, key) ?? fieldOf(type, snakeCase(key));
    if (field === undefined) {
      throw new Error(`${type.name}: unknown field "${key}"`);
    }
    const nested = field.resolvedType;
    if (nested instanceof Object && "fields" in nested) {
      if (field.map) {
        const map = new Map<string, unknown>();
        for (const [mapKey, mapValue] of Object.entries(raw as Record<string, unknown>)) {
          map.set(mapKey, fromJson(nested as Type, mapValue));
        }
        out[field.name] = map;
        continue;
      }
      if (field.repeated) {
        out[field.name] = (raw as unknown[]).map((item) => fromJson(nested as Type, item));
      } else {
        out[field.name] = fromJson(nested as Type, raw);
      }
      continue;
    }
    if (field.repeated) {
      out[field.name] = (raw as unknown[]).map((item) => scalarOf(field, item as string | number));
      continue;
    }
    out[field.name] = scalarOf(field, raw as string | number | boolean);
  }
  return out;
}

function unescape(text: string): string {
  return text.replace(/\\(.)/g, (_, ch: string) => {
    switch (ch) {
      case "n":
        return "\n";
      case "t":
        return "\t";
      case "r":
        return "\r";
      case "\\":
        return "\\";
      default:
        return ch;
    }
  });
}

function tokenize(text: string): string[] {
  const tokens: string[] = [];
  let index = 0;
  while (index < text.length) {
    const ch = text[index]!;
    if (ch === "#") {
      while (index < text.length && text[index] !== "\n") {
        index += 1;
      }
      continue;
    }
    if (/\s/.test(ch)) {
      index += 1;
      continue;
    }
    if (ch === '"' || ch === "'") {
      let end = index + 1;
      while (end < text.length && text[end] !== ch) {
        end += text[end] === "\\" ? 2 : 1;
      }
      tokens.push(text.slice(index, end + 1));
      index = end + 1;
      continue;
    }
    if ("{}<>:;,[]".includes(ch)) {
      tokens.push(ch);
      index += 1;
      continue;
    }
    let end = index;
    while (end < text.length && !/[\s{}<>:;,=[\]"']/.test(text[end]!)) {
      end += 1;
    }
    tokens.push(text.slice(index, end));
    index = end;
  }
  return tokens;
}
